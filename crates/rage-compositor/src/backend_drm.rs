//! Native hardware TTY backend using libseat, udev, DRM/KMS, GBM, and libinput.

use std::{
    collections::HashMap,
    os::unix::io::AsFd,
    path::Path,
    time::{Duration, Instant},
};

use calloop::{
    generic::Generic, EventLoop, Interest, LoopHandle, Mode as CalloopMode, PostAction,
};
use drm::control::{connector, crtc, Device as ControlDevice};
use drm_fourcc::DrmFourcc;
use input::Libinput;
use rustix::fs::OFlags;
use smithay::{
    backend::{
        allocator::{
            format::FormatSet,
            gbm::{GbmAllocator, GbmBufferFlags, GbmDevice},
            Format,
        },
        drm::{
            compositor::{DrmCompositor, FrameFlags},
            exporter::gbm::GbmFramebufferExporter,
            DrmDevice, DrmDeviceFd, DrmEvent, DrmEventTime, DrmNode, NodeType, PlaneInfo, VrrSupport,
        },
        egl::{EGLContext, EGLDevice, EGLDisplay},
        input::{
            AbsolutePositionEvent, Event, GestureBeginEvent, GestureEndEvent,
            GesturePinchUpdateEvent, GestureSwipeUpdateEvent, InputEvent, KeyboardKeyEvent,
            PointerButtonEvent, PointerMotionEvent, ProximityState, TabletToolEvent,
            TabletToolProximityEvent, TouchEvent,
        },
        libinput::{LibinputInputBackend, LibinputSessionInterface},
        renderer::{
            element::{
                surface::{render_elements_from_surface_tree, WaylandSurfaceRenderElement},
                AsRenderElements, Kind,
            },
            gles::GlesRenderer,
            ImportDma,
        },
        session::{libseat::LibSeatSession, Event as SessionEvent, Session},
        udev::{primary_gpu, UdevBackend, UdevEvent},
    },
    desktop::{
        space::space_render_elements,
        utils::OutputPresentationFeedback,
    },
    input::keyboard::FilterResult,
    output::{Mode, Output, PhysicalProperties, Scale, Subpixel},
    reexports::{
        wayland_protocols::wp::{
            linux_dmabuf::zv1::server::zwp_linux_dmabuf_feedback_v1::TrancheFlags,
            presentation_time::server::wp_presentation_feedback,
        },
        wayland_server::{backend::GlobalId, Display, ListeningSocket, Resource},
    },
    render_elements,
    utils::{DeviceFd, Monotonic, Size, Time, Transform, SERIAL_COUNTER},
    wayland::{
        compositor::CompositorHandler,
        dmabuf::DmabufFeedbackBuilder,
        drm_syncobj::{supports_syncobj_eventfd, DrmSyncobjState},
        presentation::Refresh,
    },
};
use tracing::{info, warn};

use crate::{
    shaders::ShellShaders,
    shell::{ActiveOverlay, ShellRenderElement},
    state::RageState,
};

type RageDrmCompositor = DrmCompositor<
    GbmAllocator<DrmDeviceFd>,
    GbmFramebufferExporter<DrmDeviceFd>,
    Option<OutputPresentationFeedback>,
    DrmDeviceFd,
>;

struct OutputSurface {
    conn: connector::Handle,
    output: Output,
    global_id: GlobalId,
    compositor: RageDrmCompositor,
    is_primary: bool,
    vblank_pending: bool,
    vrr_supported: bool,
    last_vblank: Option<Instant>,
    last_vblank_seq: u64,
    render_time_ewma_us: u64,
    safety_margin_us: u64,
    next_render_at: Option<Instant>,
    traced_queue_at: Option<Instant>,
    traced_present_at: Option<Duration>,
}

/// Updates exponential weighted moving average of GPU frame render+queue time in microseconds.
fn update_render_time_ewma(prev_us: u64, sample_us: u64, max_us: u64) -> u64 {
    let clamped = sample_us.clamp(200, max_us.max(500));
    if clamped > prev_us {
        (prev_us * 3 + clamped) / 4
    } else {
        (prev_us * 7 + clamped) / 8
    }
}

/// Adapts the VBlank safety margin (`+500µs` up to `4000µs` on missed VBlank; `-50µs` decay down to `1000µs`).
fn update_safety_margin(prev_us: u64, missed_vblank: bool) -> u64 {
    if missed_vblank {
        (prev_us + 500).min(4_000)
    } else {
        prev_us.saturating_sub(50).max(1_000)
    }
}

/// Computes the ideal start instant for rendering the next frame just before the next VBlank deadline.
fn compute_next_render_deadline(
    last_vblank: Instant,
    frame_interval: Duration,
    render_time_ewma_us: u64,
    safety_margin_us: u64,
) -> Instant {
    let lead = Duration::from_micros(render_time_ewma_us.saturating_add(safety_margin_us));
    last_vblank + frame_interval.saturating_sub(lead)
}

/// Collects hardware overlay plane formats supported by the GLES renderer for DMA-BUF scanout feedback.
fn collect_overlay_scanout_formats(
    overlay_planes: &[PlaneInfo],
    renderer_formats: &FormatSet,
) -> Vec<Format> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for plane in overlay_planes {
        for &fmt in plane.formats.intersection(renderer_formats) {
            if seen.insert(fmt) {
                out.push(fmt);
            }
        }
    }
    out
}

fn should_enable_vrr(vrr_supported: bool, fullscreen_direct: bool) -> bool {
    vrr_supported && fullscreen_direct
}

struct GpuDevice {
    dev_id: u64,
    drm: DrmDevice,
    gbm: GbmDevice<DrmDeviceFd>,
    renderer: GlesRenderer,
    shaders: ShellShaders,
    surfaces: HashMap<crtc::Handle, OutputSurface>,
}

fn space_right_edge(rt: &DrmRuntime) -> i32 {
    rt.state
        .space
        .outputs()
        .filter_map(|o| rt.state.space.output_geometry(o))
        .map(|g| g.loc.x + g.size.w)
        .max()
        .unwrap_or(0)
}

fn any_primary_output_exists(rt: &DrmRuntime) -> bool {
    rt.gpus
        .values()
        .any(|g| g.surfaces.values().any(|s| s.is_primary))
}

#[allow(clippy::too_many_arguments)]
fn attach_connector_surface(
    rt: &mut DrmRuntime,
    dev_id: u64,
    drm: &mut DrmDevice,
    gbm: &GbmDevice<DrmDeviceFd>,
    shaders: &ShellShaders,
    renderer_formats: &FormatSet,
    res_handles: &drm::control::ResourceHandles,
    conn_handle: connector::Handle,
    existing_surfaces: &HashMap<crtc::Handle, OutputSurface>,
) -> Result<Option<(crtc::Handle, OutputSurface)>, Box<dyn std::error::Error>> {
    let conn = drm.get_connector(conn_handle, true)?;
    if conn.state() != connector::State::Connected {
        return Ok(None);
    }
    let Some(mode) = select_best_drm_mode(conn.modes()) else {
        return Ok(None);
    };
    let Some(enc_handle) = conn
        .current_encoder()
        .or_else(|| conn.encoders().first().copied())
    else {
        return Ok(None);
    };
    let enc = drm.get_encoder(enc_handle)?;
    let Some(crtc_handle) = enc.crtc().or_else(|| {
        res_handles
            .crtcs()
            .iter()
            .find(|c| !existing_surfaces.contains_key(*c))
            .copied()
    }) else {
        return Ok(None);
    };
    if existing_surfaces.contains_key(&crtc_handle) {
        return Ok(None);
    }

    let surface = drm.create_surface(crtc_handle, mode, &[conn_handle])?;
    let name = format!("{:?}-{}", conn.interface(), conn.interface_id());
    let phys = conn.size().unwrap_or((0, 0));
    let output = Output::new(
        name,
        PhysicalProperties {
            size: (phys.0 as i32, phys.1 as i32).into(),
            subpixel: Subpixel::Unknown,
            make: "RageOS".into(),
            model: "DRM Output".into(),
        },
    );
    let global_id = output.create_global::<RageState>(&rt.display.handle());
    let sm_mode = Mode::from(mode);
    let scale = rt.state.display_scale();
    let logical = crate::state::scaled_logical_size(sm_mode.size.w, sm_mode.size.h, scale);
    let out_loc = (space_right_edge(rt), 0);
    output.change_current_state(
        Some(sm_mode),
        Some(Transform::Normal),
        Some(Scale::Fractional(scale)),
        Some(out_loc.into()),
    );
    output.set_preferred(sm_mode);
    rt.state.space.map_output(&output, out_loc);

    let allocator = GbmAllocator::new(
        gbm.clone(),
        GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT,
    );
    let exporter = GbmFramebufferExporter::new(gbm.clone(), None);
    let drm_comp = DrmCompositor::new(
        &output,
        surface,
        None,
        allocator,
        exporter,
        [DrmFourcc::Argb8888, DrmFourcc::Xrgb8888],
        renderer_formats.clone(),
        drm.cursor_size(),
        Some(gbm.clone()),
    )?;

    let vrr_supported = matches!(drm_comp.vrr_supported(conn_handle), Ok(VrrSupport::Supported));
    let is_primary =
        !any_primary_output_exists(rt) && !existing_surfaces.values().any(|s| s.is_primary);
    rt.state.shell.sync_output(
        &output.name(),
        logical,
        scale,
        is_primary,
        dev_id,
        Some(shaders),
        &rt.state.theme,
    );
    if is_primary {
        rt.state.sync_fullscreen_windows();
    }

    Ok(Some((
        crtc_handle,
        OutputSurface {
            conn: conn_handle,
            output,
            global_id,
            compositor: drm_comp,
            is_primary,
            vblank_pending: false,
            vrr_supported,
            last_vblank: None,
            last_vblank_seq: 0,
            render_time_ewma_us: 2_000,
            safety_margin_us: 1_500,
            next_render_at: None,
            traced_queue_at: None,
            traced_present_at: None,
        },
    )))
}

fn reflow_outputs_and_relocate_windows(rt: &mut DrmRuntime) {
    let mut has_primary = any_primary_output_exists(rt);
    if !has_primary {
        if let Some(first_gpu) = rt.gpus.values_mut().find(|g| !g.surfaces.is_empty()) {
            if let Some(first_surf) = first_gpu.surfaces.values_mut().next() {
                first_surf.is_primary = true;
                has_primary = true;
            }
        }
    }
    if !has_primary {
        return;
    }

    let mut ordered: Vec<(u64, crtc::Handle, bool, i32)> = Vec::new();
    for (&dev_id, gpu) in &rt.gpus {
        for (&crtc, surf) in &gpu.surfaces {
            let x = rt
                .state
                .space
                .output_geometry(&surf.output)
                .map(|g| g.loc.x)
                .unwrap_or(i32::MAX);
            ordered.push((dev_id, crtc, surf.is_primary, x));
        }
    }
    ordered.sort_by_key(|&(_, _, is_primary, x)| (!is_primary, x));

    let mut next_x = 0_i32;
    let mut primary_work_area = None;
    let mut out_rects = Vec::with_capacity(ordered.len());
    for (dev_id, crtc, _, _) in ordered {
        let Some(gpu) = rt.gpus.get_mut(&dev_id) else {
            continue;
        };
        let Some(surf) = gpu.surfaces.get(&crtc) else {
            continue;
        };
        let scale = surf.output.current_scale().fractional_scale();
        let phys = surf
            .output
            .current_mode()
            .map(|m| m.size)
            .unwrap_or_else(|| (1280, 800).into());
        let logical = crate::state::scaled_logical_size(phys.w, phys.h, scale);
        surf.output
            .change_current_state(None, None, None, Some((next_x, 0).into()));
        rt.state.space.map_output(&surf.output, (next_x, 0));
        rt.state.shell.sync_output(
            &surf.output.name(),
            logical,
            scale,
            surf.is_primary,
            gpu.dev_id,
            Some(&gpu.shaders),
            &rt.state.theme,
        );
        let rect = smithay::utils::Rectangle::new((next_x, 0).into(), logical);
        if surf.is_primary || primary_work_area.is_none() {
            primary_work_area = Some(rt.state.work_area_for_output(&surf.output));
        }
        out_rects.push(rect);
        next_x += logical.w;
    }

    if let Some(target_work) = primary_work_area {
        let windows: Vec<_> = rt.state.space.elements().cloned().collect();
        for win in windows {
            let Some(geo) = rt.state.space.element_geometry(&win) else {
                continue;
            };
            let cx = geo.loc.x + geo.size.w / 2;
            let cy = geo.loc.y + geo.size.h / 2;
            let on_any = out_rects
                .iter()
                .any(|r| cx >= r.loc.x && cx < r.loc.x + r.size.w && cy >= r.loc.y && cy < r.loc.y + r.size.h);
            if !on_any {
                let max_x = (target_work.loc.x + target_work.size.w - geo.size.w).max(target_work.loc.x);
                let max_y = (target_work.loc.y + target_work.size.h - geo.size.h).max(target_work.loc.y);
                let nx = geo.loc.x.clamp(target_work.loc.x, max_x);
                let ny = geo.loc.y.clamp(target_work.loc.y, max_y);
                rt.state.space.map_element(win, (nx, ny), false);
            }
        }
    }
    rt.state.sync_fullscreen_windows();
    rt.state.sync_fractional_scales();
    rt.state.broadcast_wlr_output_state();
    rt.state.shell.mark_backdrop_dirty();
}

fn handle_drm_changed(rt: &mut DrmRuntime, device_id: u64) {
    let Some(mut gpu) = rt.gpus.remove(&device_id) else {
        return;
    };
    let Ok(res_handles) = gpu.drm.resource_handles() else {
        rt.gpus.insert(device_id, gpu);
        return;
    };

    let mut connected_conns = Vec::new();
    for &conn_h in res_handles.connectors() {
        if let Ok(conn) = gpu.drm.get_connector(conn_h, true) {
            if conn.state() == connector::State::Connected {
                connected_conns.push(conn_h);
            }
        }
    }

    let dh = rt.display.handle();
    let stale_crtcs: Vec<_> = gpu
        .surfaces
        .iter()
        .filter(|(_, s)| !connected_conns.contains(&s.conn))
        .map(|(&c, _)| c)
        .collect();
    let mut topology_changed = !stale_crtcs.is_empty();
    for crtc in stale_crtcs {
        if let Some(surf) = gpu.surfaces.remove(&crtc) {
            let out_name = surf.output.name();
            rt.state.fullscreen_windows.remove(&out_name);
            rt.state.space.unmap_output(&surf.output);
            dh.remove_global::<RageState>(surf.global_id);
            rt.state.shell.remove_output(&out_name, &rt.state.theme);
        }
    }

    let renderer_formats = gpu.renderer.dmabuf_formats();
    for conn_h in connected_conns {
        if gpu.surfaces.values().any(|s| s.conn == conn_h) {
            continue;
        }
        match attach_connector_surface(
            rt,
            device_id,
            &mut gpu.drm,
            &gpu.gbm,
            &gpu.shaders,
            &renderer_formats,
            &res_handles,
            conn_h,
            &gpu.surfaces,
        ) {
            Ok(Some((crtc, surf))) => {
                gpu.surfaces.insert(crtc, surf);
                topology_changed = true;
            }
            Ok(None) => {}
            Err(err) => warn!(?err, "Failed to initialize hotplugged connector"),
        }
    }

    rt.gpus.insert(device_id, gpu);
    if topology_changed {
        reflow_outputs_and_relocate_windows(rt);
    }
}

struct DrmRuntime {
    state: RageState,
    display: Display<RageState>,
    session: LibSeatSession,
    socket_name: String,
    gpus: HashMap<u64, GpuDevice>,
    libinput_devices: Vec<input::Device>,
    xwayland: Option<crate::xwayland::XWaylandRuntime>,
    start_time: Instant,
    dmabuf_initialized: bool,
}

render_elements! {
    DrmElements<=GlesRenderer>;
    Shell=ShellRenderElement,
    Window=WaylandSurfaceRenderElement<GlesRenderer>,
    Scene=crate::state::WindowSceneElement,
}

/// Selects the highest refresh rate at the connector's preferred resolution `(w, h, refresh_mhz, preferred)`.
fn select_best_mode_index(modes: &[(u16, u16, i32, bool)]) -> Option<usize> {
    if modes.is_empty() {
        return None;
    }
    let target_size = modes
        .iter()
        .find(|m| m.3)
        .map(|m| (m.0, m.1))
        .unwrap_or((modes[0].0, modes[0].1));
    modes
        .iter()
        .enumerate()
        .filter(|(_, m)| (m.0, m.1) == target_size)
        .max_by_key(|(_, m)| (m.2, m.3))
        .map(|(idx, _)| idx)
}

/// Selects the highest-refresh DRM mode at the connector's preferred native resolution.
fn select_best_drm_mode(modes: &[drm::control::Mode]) -> Option<drm::control::Mode> {
    let entries: Vec<(u16, u16, i32, bool)> = modes
        .iter()
        .map(|m| {
            let (w, h) = m.size();
            let refresh_mhz = Mode::from(*m).refresh;
            let preferred = m.mode_type().contains(drm::control::ModeTypeFlags::PREFERRED);
            (w, h, refresh_mhz, preferred)
        })
        .collect();
    select_best_mode_index(&entries).map(|idx| modes[idx])
}

/// Computes the exact frame period for a display refresh rate given in millihertz (e.g. `144_000`).
fn output_frame_interval(refresh_mhz: i32) -> Duration {
    let mhz = if refresh_mhz <= 0 {
        60_000
    } else {
        refresh_mhz.clamp(30_000, 1_000_000)
    } as u64;
    Duration::from_nanos(1_000_000_000_000 / mhz)
}

/// Computes the adaptive DRM event loop wait duration based on pending work and VBlank state.
fn drm_dispatch_timeout(
    force_render: bool,
    prev_animated: bool,
    any_ready: bool,
    any_vblank_pending: bool,
    frame_interval: Duration,
    idle_timeout: Duration,
) -> Duration {
    if force_render && any_ready {
        Duration::ZERO
    } else if prev_animated && any_ready {
        frame_interval
    } else if any_vblank_pending {
        (frame_interval * 2).max(Duration::from_millis(16))
    } else {
        idle_timeout
    }
}

pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut event_loop: EventLoop<'static, DrmRuntime> = EventLoop::try_new()?;
    let loop_handle = event_loop.handle();

    let display: Display<RageState> = Display::new()?;
    let dh = display.handle();

    let (session, notifier) = LibSeatSession::new()?;
    let seat_name = session.seat();

    let listener = ListeningSocket::bind_auto("wayland-rage", 0..32)?;
    let socket_name = listener
        .socket_name()
        .and_then(|s| s.to_str())
        .unwrap_or("wayland-rage-0")
        .to_string();
    info!(%socket_name, %seat_name, "DRM compositor listening on Wayland socket");
    // Export WAYLAND_DISPLAY before RageState::new spawns background threads.
    std::env::set_var("WAYLAND_DISPLAY", &socket_name);

    let mut state = RageState::new(dh.clone(), &seat_name);
    let xkb_cfg = smithay::input::keyboard::XkbConfig {
        layout: "us,ru",
        options: Some(String::new()),
        ..Default::default()
    };
    let keyboard = state
        .seat
        .add_keyboard(xkb_cfg, 200, 25)
        .or_else(|_| state.seat.add_keyboard(Default::default(), 200, 25))?;
    let pointer = state.seat.add_pointer();
    let touch = state.seat.add_touch();

    let xwayland = if state.greeter_mode {
        None
    } else {
        crate::xwayland::XWaylandRuntime::spawn(&mut state)
    };

    let mut libinput_ctx = Libinput::new_with_udev(LibinputSessionInterface::from(session.clone()));
    libinput_ctx
        .udev_assign_seat(&seat_name)
        .map_err(|()| "failed to assign libinput seat")?;
    let libinput_backend = LibinputInputBackend::new(libinput_ctx.clone());

    let udev = UdevBackend::new(&seat_name)?;
    let primary = primary_gpu(&seat_name).ok().flatten();
    let initial_devices: Vec<_> = udev
        .device_list()
        .map(|(id, p)| (id, p.to_path_buf()))
        .collect();

    let mut runtime = DrmRuntime {
        state,
        display,
        session,
        socket_name,
        gpus: HashMap::new(),
        libinput_devices: Vec::new(),
        xwayland,
        start_time: Instant::now(),
        dmabuf_initialized: false,
    };

    for (dev_id, path) in initial_devices {
        if let Some(primary_path) = &primary {
            if &path != primary_path {
                continue;
            }
        }
        if let Err(err) = init_gpu(&mut runtime, &loop_handle, dev_id, &path) {
            warn!(?path, ?err, "Skipping DRM device");
        }
    }
    if runtime.state.greeter_mode {
        let out_sz = runtime.state.shell.output_size;
        runtime.state.pointer_location =
            smithay::utils::Point::from((out_sz.w as f64 * 0.5, out_sz.h as f64 * 0.5));
        runtime.state.launch_greeter(&runtime.socket_name);
    }

    // Wake immediately on background D-Bus/watcher/clipboard notifications
    let (wake_ping, wake_source) = calloop::ping::make_ping()?;
    runtime.state.attach_wake_ping(wake_ping);
    loop_handle.insert_source(wake_source, |_, _, _| {})?;

    // Wake immediately when existing Wayland clients send requests
    if let Ok(wayland_fd) = runtime.display.backend().poll_fd().try_clone_to_owned() {
        loop_handle.insert_source(
            Generic::new(wayland_fd, Interest::READ, CalloopMode::Level),
            |_, _, rt| {
                let _ = rt.display.dispatch_clients(&mut rt.state);
                Ok(PostAction::Continue)
            },
        )?;
    }

    // Wayland client socket source
    loop_handle.insert_source(
        Generic::new(listener, Interest::READ, CalloopMode::Level),
        |_readiness, listener, rt| {
            while let Ok(Some(stream)) = listener.accept() {
                let _ = rt
                    .display
                    .handle()
                    .insert_client(stream, RageState::client_state_default());
            }
            Ok(PostAction::Continue)
        },
    )?;

    // Session pause / resume (VT switch)
    loop_handle.insert_source(notifier, move |event, _, rt| match event {
        SessionEvent::PauseSession => {
            libinput_ctx.suspend();
            for gpu in rt.gpus.values_mut() {
                gpu.drm.pause();
            }
        }
        SessionEvent::ActivateSession => {
            let _ = libinput_ctx.resume();
            let elapsed_ms = rt.start_time.elapsed().as_millis() as u32;
            for gpu in rt.gpus.values_mut() {
                let _ = gpu.drm.activate(true);
                for surf in gpu.surfaces.values_mut() {
                    let _ = surf.compositor.reset_state();
                    surf.vblank_pending = false;
                    surf.next_render_at = None;
                    surf.traced_queue_at = None;
                    surf.traced_present_at = None;
                    rt.state.send_frame_callbacks(&surf.output, elapsed_ms);
                }
            }
            rt.state.shell.mark_backdrop_dirty();
        }
    })?;

    // Wake immediately when XWayland / X11Wm events arrive on the nested epoll fd
    if let Some(fd) = runtime.xwayland.as_ref().and_then(|x| x.try_clone_fd()) {
        loop_handle.insert_source(
            Generic::new(fd, Interest::READ, CalloopMode::Level),
            |_, _, rt| {
                if let Some(xw) = &mut rt.xwayland {
                    xw.dispatch(&mut rt.state);
                }
                Ok(PostAction::Continue)
            },
        )?;
    }

    // Libinput events
    loop_handle.insert_source(libinput_backend, move |event, _, rt| {
        handle_input(
            &mut rt.state,
            &mut rt.session,
            &mut rt.libinput_devices,
            &rt.socket_name,
            &keyboard,
            &pointer,
            &touch,
            event,
        );
    })?;

    // Hotplug DRM monitor
    let lh_udev = loop_handle.clone();
    loop_handle.insert_source(udev, move |event, _, rt| match event {
        UdevEvent::Added { device_id, path } => {
            if let Err(err) = init_gpu(rt, &lh_udev, device_id, &path) {
                warn!(?path, ?err, "Failed to initialize hotplugged GPU");
            }
        }
        UdevEvent::Removed { device_id } => {
            if let Some(gpu) = rt.gpus.remove(&device_id) {
                let dh = rt.display.handle();
                for surf in gpu.surfaces.into_values() {
                    let out_name = surf.output.name();
                    rt.state.fullscreen_windows.remove(&out_name);
                    rt.state.space.unmap_output(&surf.output);
                    dh.remove_global::<RageState>(surf.global_id);
                    rt.state.shell.remove_output(&out_name, &rt.state.theme);
                }
                reflow_outputs_and_relocate_windows(rt);
            }
        }
        UdevEvent::Changed { device_id } => {
            handle_drm_changed(rt, device_id);
        }
    })?;

    let mut force_render = true;
    let mut prev_animated = false;
    let mut last_pointer_location = runtime.state.pointer_location;
    let sched_mode = rage_sys::scheduler::elevate_compositor_thread();
    info!(sched_mode, "Configured compositor main thread scheduling");

    loop {
        let mut any_vblank_pending = false;
        let mut any_surface_ready = false;
        let mut fastest_refresh_mhz = 0_i32;
        let mut earliest_deadline: Option<Instant> = None;
        for gpu in runtime.gpus.values() {
            for surf in gpu.surfaces.values() {
                if surf.vblank_pending {
                    any_vblank_pending = true;
                } else {
                    any_surface_ready = true;
                    if let Some(dl) = surf.next_render_at {
                        earliest_deadline = Some(match earliest_deadline {
                            Some(cur) => cur.min(dl),
                            None => dl,
                        });
                    }
                }
                if let Some(mode) = surf.output.current_mode() {
                    fastest_refresh_mhz = fastest_refresh_mhz.max(mode.refresh);
                }
            }
        }
        let frame_interval = output_frame_interval(fastest_refresh_mhz);
        let mut dispatch_timeout = drm_dispatch_timeout(
            force_render,
            prev_animated,
            any_surface_ready,
            any_vblank_pending,
            frame_interval,
            runtime.state.shell.next_idle_timeout(),
        );
        if !force_render && prev_animated && any_surface_ready {
            if let Some(dl) = earliest_deadline {
                dispatch_timeout = dispatch_timeout.min(dl.saturating_duration_since(Instant::now()));
            }
        }
        if event_loop
            .dispatch(Some(dispatch_timeout), &mut runtime)
            .is_err()
        {
            break;
        }
        let _ = runtime.display.dispatch_clients(&mut runtime.state);
        if let Some(gpu) = runtime.gpus.values_mut().next() {
            runtime.state.flush_pending_dmabuf_imports(&mut gpu.renderer);
        }
        for (sync_surface, sync_source) in runtime.state.pending_syncobj_sources.drain(..) {
            let _ = loop_handle.insert_source(sync_source, move |(), _, rt| -> Result<(), std::io::Error> {
                if let Some(client) = sync_surface.client() {
                    rt.state
                        .client_compositor_state(&client)
                        .blocker_cleared(&mut rt.state, &rt.display.handle());
                }
                rt.state.surface_committed = true;
                Ok(())
            });
        }
        if let Some(xw) = &mut runtime.xwayland {
            xw.dispatch(&mut runtime.state);
        }
        // Flush keyboard/pointer/frame events to clients immediately before compositor rendering work.
        let _ = runtime.display.flush_clients();

        runtime.state.poll_theme_sync();
        if runtime.state.take_input_prefs_dirty() {
            let prefs = runtime.state.theme.prefs;
            for dev in &mut runtime.libinput_devices {
                apply_libinput_prefs(dev, &prefs);
            }
        }
        let disp_dirty = runtime.state.take_display_prefs_dirty();
        let mode_req = runtime.state.take_display_mode_request();
        if disp_dirty || mode_req.is_some() {
            apply_drm_display_prefs(&mut runtime, mode_req);
            force_render = true;
        }

        let animated =
            runtime.state.shell.tick_animations() | runtime.state.tick_window_animations();
        if runtime.state.session_locked
            && !runtime.state.ext_lock_active
            && runtime.state.shell.overlay != ActiveOverlay::LockScreen
        {
            runtime.state.set_session_locked(false);
        }
        runtime
            .state
            .poll_wm_watchdog(smithay::utils::SERIAL_COUNTER.next_serial());
        prev_animated = animated;
        runtime.state.space.refresh();
        runtime.state.popups.cleanup();

        let pointer_moved = runtime.state.pointer_location != last_pointer_location;
        let cursor_dirty = runtime.state.take_cursor_dirty();
        let want_shot = runtime.state.has_pending_screenshot();
        let urgent_render = force_render
            || want_shot
            || runtime.state.surface_committed
            || runtime.state.shell.needs_redraw()
            || pointer_moved
            || cursor_dirty;
        let now = Instant::now();
        let any_ready_deadline = runtime.gpus.values().any(|g| {
            g.surfaces
                .values()
                .any(|s| !s.vblank_pending && s.next_render_at.is_none_or(|d| now >= d))
        });
        let any_ready = runtime
            .gpus
            .values()
            .any(|g| g.surfaces.values().any(|s| !s.vblank_pending));
        let should_render = (urgent_render && (any_ready || want_shot))
            || (animated && any_ready_deadline);

        if should_render {
            render_all_outputs(&mut runtime);
            force_render = false;
            runtime.state.surface_committed = false;
            last_pointer_location = runtime.state.pointer_location;
        } else if urgent_render {
            force_render = true;
        }

        let _ = runtime.display.flush_clients();
        if runtime.state.should_exit {
            break;
        }
    }

    Ok(())
}

fn init_gpu(
    rt: &mut DrmRuntime,
    loop_handle: &LoopHandle<'static, DrmRuntime>,
    dev_id: u64,
    path: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let fd = rt
        .session
        .open(path, OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOCTTY | OFlags::NONBLOCK)?;
    let drm_fd = DrmDeviceFd::new(DeviceFd::from(fd));
    let (mut drm, notifier) = DrmDevice::new(drm_fd.clone(), true)?;
    let gbm = GbmDevice::new(drm_fd)?;
    let egl_display = unsafe { EGLDisplay::new(gbm.clone())? };
    let egl_ctx = EGLContext::new(&egl_display)?;
    let mut renderer = unsafe { GlesRenderer::new(egl_ctx)? };

    let shaders = ShellShaders::compile(&mut renderer)?;

    let renderer_formats = renderer.dmabuf_formats();
    let egl_render_node = EGLDevice::device_for_display(&egl_display)
        .ok()
        .and_then(|d| d.try_get_render_node().ok().flatten());
    let drm_dev_id = drm.device_fd().dev_id().ok();
    let res_handles = drm.resource_handles()?;
    let mut surfaces = HashMap::new();

    for conn_handle in res_handles.connectors() {
        match attach_connector_surface(
            rt,
            dev_id,
            &mut drm,
            &gbm,
            &shaders,
            &renderer_formats,
            &res_handles,
            *conn_handle,
            &surfaces,
        ) {
            Ok(Some((crtc_handle, surf))) => {
                surfaces.insert(crtc_handle, surf);
            }
            Ok(None) => {}
            Err(err) => {
                warn!(?err, "Skipping DRM connector initialization");
            }
        }
    }

    if rt.state.drm_syncobj_state.is_none() && supports_syncobj_eventfd(drm.device_fd()) {
        rt.state.drm_syncobj_state = Some(DrmSyncobjState::new::<RageState>(
            &rt.display.handle(),
            drm.device_fd().clone(),
        ));
        info!("Enabled linux-drm-syncobj-v1 explicit sync");
    }

    if !rt.dmabuf_initialized {
        let render_dev_id = egl_render_node
            .map(|n| n.dev_id())
            .or_else(|| {
                DrmNode::from_file(drm.device_fd().as_fd())
                    .ok()
                    .and_then(|n| {
                        n.node_with_type(NodeType::Render)
                            .and_then(Result::ok)
                            .map(|r| r.dev_id())
                            .or_else(|| Some(n.dev_id()))
                    })
            })
            .or(drm_dev_id);
        let feedback = render_dev_id.and_then(|main_dev| {
            let mut builder = DmabufFeedbackBuilder::new(main_dev, renderer_formats.clone());
            if let (Some(scanout_dev), Some(primary_surf)) = (
                drm_dev_id,
                surfaces
                    .values()
                    .find(|s| s.is_primary)
                    .or_else(|| surfaces.values().next()),
            ) {
                let planes = primary_surf.compositor.surface().planes();
                let overlay_formats = collect_overlay_scanout_formats(&planes.overlay, &renderer_formats);
                if !overlay_formats.is_empty() {
                    builder = builder.add_preference_tranche(
                        scanout_dev,
                        Some(TrancheFlags::Scanout),
                        overlay_formats,
                    );
                }
                let plane_formats = &primary_surf.compositor.surface().plane_info().formats;
                let scanout_formats = renderer_formats.intersection(plane_formats).copied();
                builder = builder.add_preference_tranche(
                    scanout_dev,
                    Some(TrancheFlags::Scanout),
                    scanout_formats,
                );
            }
            builder.build().ok()
        });
        if let Some(fb) = feedback {
            rt.state
                .dmabuf_state
                .create_global_with_default_feedback::<RageState>(&rt.display.handle(), &fb);
        } else {
            rt.state
                .dmabuf_state
                .create_global::<RageState>(&rt.display.handle(), renderer_formats.clone());
        }
        rt.dmabuf_initialized = true;
    }

    let key = dev_id;
    loop_handle.insert_source(notifier, move |event, metadata, rt| match event {
        DrmEvent::VBlank(crtc) => {
            let now = Instant::now();
            let elapsed_ms = rt.start_time.elapsed().as_millis() as u32;
            if let Some(gpu) = rt.gpus.get_mut(&key) {
                if let Some(surf) = gpu.surfaces.get_mut(&crtc) {
                    let submitted = surf.compositor.frame_submitted().ok().flatten().flatten();
                    surf.vblank_pending = false;
                    let interval = surf
                        .output
                        .current_mode()
                        .map(|m| output_frame_interval(m.refresh))
                        .unwrap_or_else(|| Duration::from_nanos(16_666_666));
                    let seq_meta = metadata.as_ref().map(|m| m.sequence as u64).unwrap_or(0);
                    if let Some(queued_at) = surf.traced_queue_at.take() {
                        let presented_at = metadata.as_ref().and_then(|meta| match meta.time {
                            DrmEventTime::Monotonic(time) => Some(time),
                            DrmEventTime::Realtime(_) => None,
                        });
                        let presentation_interval_us = presented_at
                            .zip(surf.traced_present_at)
                            .and_then(|(current, previous)| current.checked_sub(previous))
                            .map(|duration| duration.as_micros() as u64);
                        surf.traced_present_at = presented_at;
                        let vblank_steps = (seq_meta > 0 && surf.last_vblank_seq > 0)
                            .then(|| (seq_meta as u32).wrapping_sub(surf.last_vblank_seq as u32));
                        tracing::trace!(
                            target: "rage_frame",
                            output = %surf.output.name(),
                            sequence = seq_meta,
                            ?presentation_interval_us,
                            ?vblank_steps,
                            queue_to_event_us = now.saturating_duration_since(queued_at).as_micros() as u64,
                            nominal_interval_us = interval.as_micros() as u64,
                            vrr = surf.compositor.vrr_enabled(),
                            "presented frame"
                        );
                    }
                    let missed = seq_meta > 0
                        && surf.last_vblank_seq > 0
                        && seq_meta > surf.last_vblank_seq + 1
                        && surf.last_vblank.is_some_and(|lv| {
                            now.duration_since(lv) < interval.saturating_mul(4)
                        });
                    if seq_meta > 0 {
                        surf.last_vblank_seq = seq_meta;
                    }
                    surf.safety_margin_us = update_safety_margin(surf.safety_margin_us, missed);
                    surf.last_vblank = Some(now);
                    surf.next_render_at = Some(compute_next_render_deadline(
                        now,
                        interval,
                        surf.render_time_ewma_us,
                        surf.safety_margin_us,
                    ));
                    if let Some(mut feedback) = submitted {
                        let (time, seq, hw_clock) = match metadata {
                            Some(meta) => {
                                let seq = meta.sequence as u64;
                                match meta.time {
                                    DrmEventTime::Monotonic(tp) => {
                                        (Time::<Monotonic>::from(tp), seq, true)
                                    }
                                    DrmEventTime::Realtime(_) => (rt.state.clock.now(), seq, false),
                                }
                            }
                            None => (rt.state.clock.now(), 0, false),
                        };
                        let refresh = if surf.compositor.vrr_enabled() {
                            Refresh::Unknown
                        } else {
                            surf.output
                                .current_mode()
                                .map(|m| Refresh::fixed(output_frame_interval(m.refresh)))
                                .unwrap_or(Refresh::Unknown)
                        };
                        let mut flags = wp_presentation_feedback::Kind::Vsync
                            | wp_presentation_feedback::Kind::HwCompletion;
                        if hw_clock {
                            flags |= wp_presentation_feedback::Kind::HwClock;
                        }
                        feedback.presented(time, refresh, seq, flags);
                    }
                    rt.state.send_frame_callbacks(&surf.output, elapsed_ms);
                }
            }
        }
        DrmEvent::Error(err) => warn!(?err, "DRM device error"),
    })?;

    rt.gpus.insert(
        key,
        GpuDevice {
            dev_id,
            drm,
            gbm,
            renderer,
            shaders,
            surfaces,
        },
    );
    Ok(())
}

fn render_all_outputs(rt: &mut DrmRuntime) {
    let trace_frames = tracing::enabled!(target: "rage_frame", tracing::Level::TRACE);
    let clear = rt.state.theme.palette().desktop_fallback_bg.to_array();
    let elapsed_ms = rt.start_time.elapsed().as_millis() as u32;
    let mut pending_shot = rt.state.take_screenshot_request();
    let is_locked = rt.state.session_locked || rt.state.shell.overlay == ActiveOverlay::LockScreen;

    for gpu in rt.gpus.values_mut() {
        let primary_output = gpu
            .surfaces
            .values()
            .find(|s| s.is_primary)
            .or_else(|| gpu.surfaces.values().next())
            .map(|s| s.output.clone());
        let any_gpu_ready = gpu.surfaces.values().any(|s| {
            !s.vblank_pending
                || (primary_output.as_ref() == Some(&s.output) && pending_shot.is_some())
        });
        if !any_gpu_ready {
            continue;
        }

        let backdrop_started = trace_frames.then(Instant::now);
        if !rt.state.ext_lock_active {
            let prep_targets: Vec<(Output, Size<i32, smithay::utils::Physical>, f64)> = gpu
                .surfaces
                .values()
                .filter(|s| {
                    let out_name = s.output.name();
                    !(!is_locked && rt.state.has_fullscreen_window_on(&out_name))
                })
                .map(|s| {
                    let phys = s
                        .output
                        .current_mode()
                        .map(|m| m.size)
                        .unwrap_or_else(|| (1280, 800).into());
                    let scale = s.output.current_scale().fractional_scale();
                    (s.output.clone(), phys, scale)
                })
                .collect();
            for (out, out_sz, out_scale) in prep_targets {
                let out_name = out.name();
                let direct = !is_locked && rt.state.active_fullscreen_window_on(&out_name).is_some();
                if !direct && rt.state.shell.will_update_backdrop_for_output(&out_name) {
                    if let Ok(preview_wins) =
                        space_render_elements(&mut gpu.renderer, [&rt.state.space], &out, 1.0_f32)
                    {
                        rt.state.shell.prepare_backdrop_for_output(
                            &out_name,
                            &mut gpu.renderer,
                            out_sz,
                            out_scale,
                            &preview_wins,
                        );
                    } else {
                        rt.state.shell.sync_backdrop_tracking_flags_for_output(&out_name);
                    }
                } else {
                    rt.state.shell.sync_backdrop_tracking_flags_for_output(&out_name);
                }
            }
        }
        let backdrop_us = backdrop_started.map(|start| start.elapsed().as_micros() as u64);
        for surf in gpu.surfaces.values_mut() {
            let out_name = surf.output.name();
            let is_active_shell = out_name == rt.state.shell.active_output
                || (rt.state.shell.active_output.is_empty() && surf.is_primary);
            let want_shot = is_active_shell && pending_shot.is_some();
            if surf.vblank_pending && !want_shot {
                continue;
            }
            let scene_started = trace_frames.then(Instant::now);
            let out_scale = surf.output.current_scale().fractional_scale();
            let out_geo = rt
                .state
                .space
                .output_geometry(&surf.output)
                .unwrap_or_default();
            let hide_shell = !is_locked && rt.state.has_fullscreen_window_on(&out_name);
            let direct_scanout_win = if !is_locked && hide_shell {
                rt.state.active_fullscreen_window_on(&out_name)
            } else {
                None
            };
            let fs_elems = direct_scanout_win.as_ref().map(|fs_win| {
                let win_loc = rt
                    .state
                    .space
                    .element_location(fs_win)
                    .unwrap_or(out_geo.loc);
                let rel_render_loc = win_loc - fs_win.geometry().loc - out_geo.loc;
                AsRenderElements::<GlesRenderer>::render_elements::<
                    WaylandSurfaceRenderElement<GlesRenderer>,
                >(
                    fs_win,
                    &mut gpu.renderer,
                    rel_render_loc.to_physical_precise_round(out_scale),
                    smithay::utils::Scale::from(out_scale),
                    1.0,
                )
            });
            let fullscreen_direct = fs_elems.as_ref().is_some_and(|e| !e.is_empty());

            let (mut elems, frame_clear, frame_flags) = if fullscreen_direct {
                let fs = fs_elems.unwrap_or_default();
                let mut v: Vec<DrmElements> = Vec::with_capacity(fs.len() + 2);
                v.extend(fs.into_iter().map(DrmElements::Window));
                (
                    v,
                    [0.0, 0.0, 0.0, 1.0],
                    FrameFlags::DEFAULT | FrameFlags::ALLOW_PRIMARY_PLANE_SCANOUT_ANY,
                )
            } else if rt.state.ext_lock_active {
                let mut v: Vec<DrmElements> = Vec::new();
                if let Some(ls) = rt.state.lock_surfaces.get(&out_name) {
                    let ls_elems = render_elements_from_surface_tree::<
                        _,
                        WaylandSurfaceRenderElement<GlesRenderer>,
                    >(
                        &mut gpu.renderer,
                        ls.wl_surface(),
                        (0, 0),
                        smithay::utils::Scale::from(out_scale),
                        1.0,
                        Kind::Unspecified,
                    );
                    v.extend(ls_elems.into_iter().map(DrmElements::Window));
                }
                (v, [0.0, 0.0, 0.0, 1.0], FrameFlags::DEFAULT)
            } else if is_locked {
                if is_active_shell {
                    let shell_elems = rt.state.shell.render_elements_for_output(
                        &out_name,
                        &mut gpu.renderer,
                        &rt.state.theme,
                        out_scale,
                        false,
                    );
                    let mut v: Vec<DrmElements> = Vec::with_capacity(shell_elems.len() + 2);
                    v.extend(shell_elems.into_iter().map(DrmElements::Shell));
                    if let Some(wp) = rt
                        .state
                        .shell
                        .wallpaper_element_for_output(&out_name, &mut gpu.renderer)
                    {
                        v.push(DrmElements::Shell(wp));
                    }
                    (v, clear, FrameFlags::DEFAULT)
                } else {
                    // Isolate secondary displays when locked: no user windows or desktop chrome.
                    let mut v = Vec::new();
                    if let Some(lock_el) = rt.state.shell.lock_backdrop_element_for_output(&out_name) {
                        v.push(DrmElements::Shell(lock_el));
                    }
                    (v, [0.04, 0.05, 0.07, 1.0], FrameFlags::DEFAULT)
                }
            } else {
                let shell_elems = rt.state.shell.render_elements_for_output(
                    &out_name,
                    &mut gpu.renderer,
                    &rt.state.theme,
                    out_scale,
                    hide_shell,
                );
                let top_layers = rt.state.build_layer_elements(
                    &mut gpu.renderer,
                    &surf.output,
                    out_scale,
                    &[
                        smithay::wayland::shell::wlr_layer::Layer::Overlay,
                        smithay::wayland::shell::wlr_layer::Layer::Top,
                    ],
                );
                let win_scene = rt.state.build_window_scene_elements(
                    &mut gpu.renderer,
                    &surf.output,
                    out_scale,
                    hide_shell,
                );
                let bottom_layers = rt.state.build_layer_elements(
                    &mut gpu.renderer,
                    &surf.output,
                    out_scale,
                    &[
                        smithay::wayland::shell::wlr_layer::Layer::Bottom,
                        smithay::wayland::shell::wlr_layer::Layer::Background,
                    ],
                );
                let mut v: Vec<DrmElements> = Vec::with_capacity(
                    shell_elems.len() + top_layers.len() + win_scene.len() + bottom_layers.len() + 3,
                );
                v.extend(shell_elems.into_iter().map(DrmElements::Shell));
                v.extend(top_layers.into_iter().map(DrmElements::Window));
                v.extend(win_scene.into_iter().map(DrmElements::Scene));
                v.extend(bottom_layers.into_iter().map(DrmElements::Window));
                if let Some(wp) = rt
                    .state
                    .shell
                    .wallpaper_element_for_output(&out_name, &mut gpu.renderer)
                {
                    v.push(DrmElements::Shell(wp));
                }
                (v, clear, FrameFlags::DEFAULT)
            };

            let mut cursor_insert_idx = 0;
            if !is_locked {
                if let Some(nc) = rt.state.shell.night_color_element_for_output(&out_name) {
                    elems.insert(0, DrmElements::Shell(nc));
                    cursor_insert_idx = 1;
                }
            }
            let out_pos = out_geo.loc;
            let rel_cursor = smithay::utils::Point::from((
                rt.state.pointer_location.x - out_pos.x as f64,
                rt.state.pointer_location.y - out_pos.y as f64,
            ));
            let mut cursor_elem = if rt.state.ext_lock_active {
                None
            } else {
                rt.state
                    .shell
                    .cursor_element(
                        &mut gpu.renderer,
                        rel_cursor,
                        &rt.state.theme,
                        &rt.state.cursor_status,
                        hide_shell,
                        out_scale,
                    )
                    .map(DrmElements::Shell)
            };

            if is_active_shell {
                if let Some(pending) = pending_shot.take() {
                    let phys = surf
                        .output
                        .current_mode()
                        .map(|m| m.size)
                        .unwrap_or_else(|| (1280, 800).into());
                    let captured = if let Some(wkey) = pending.req.target_window_key {
                        rt.state
                            .capture_isolated_window_screenshot_rgba(
                                &mut gpu.renderer,
                                &surf.output,
                                phys,
                                out_scale,
                                wkey,
                                &pending,
                            )
                            .or_else(|| {
                                crate::state::capture_offscreen_elements_rgba(
                                    &mut gpu.renderer,
                                    phys,
                                    out_scale,
                                    frame_clear,
                                    &elems,
                                    pending.req.crop,
                                    false,
                                )
                            })
                    } else {
                        if pending.req.include_pointer {
                            if let Some(cur) = cursor_elem.take() {
                                elems.insert(cursor_insert_idx, cur);
                            }
                        }
                        crate::state::capture_offscreen_elements_rgba(
                            &mut gpu.renderer,
                            phys,
                            out_scale,
                            frame_clear,
                            &elems,
                            pending.req.crop,
                            false,
                        )
                    };
                    rt.state.dispatch_screenshot_save(captured, pending);
                }
            }
            if let Some(cur) = cursor_elem.take() {
                elems.insert(cursor_insert_idx, cur);
            }

            let out_phys = surf
                .output
                .current_mode()
                .map(|m| m.size)
                .unwrap_or_else(|| out_geo.size.to_physical_precise_round(out_scale));
            rt.state.flush_capture_requests(
                &mut gpu.renderer,
                &surf.output,
                out_phys,
                out_scale,
                frame_clear,
                &elems,
                is_locked,
            );

            if !surf.vblank_pending {
                let async_tearing = direct_scanout_win
                    .as_ref()
                    .is_some_and(|w| rt.state.window_requests_async_tearing(w));
                let want_vrr =
                    should_enable_vrr(surf.vrr_supported && !async_tearing, fullscreen_direct);
                if surf.compositor.vrr_enabled() != want_vrr {
                    if let Err(err) = surf.compositor.use_vrr(want_vrr) {
                        warn!(?err, want_vrr, "Failed to toggle DRM VRR state");
                    }
                }
                let t0 = Instant::now();
                let queued = match surf.compositor.render_frame::<_, _>(
                    &mut gpu.renderer,
                    &elems,
                    frame_clear,
                    frame_flags,
                ) {
                    Ok(res) if !res.is_empty => {
                        let feedback =
                            rt.state.take_presentation_feedback(&surf.output, &res.states);
                        if surf.compositor.queue_frame(Some(feedback)).is_ok() {
                            surf.vblank_pending = true;
                            true
                        } else {
                            false
                        }
                    }
                    _ => false,
                };
                if queued {
                    if is_locked {
                        rt.state.ack_sleep_lock_if_pending();
                    }
                    if let Some(scene_started) = scene_started {
                        let queued_at = Instant::now();
                        surf.traced_queue_at = Some(queued_at);
                        tracing::trace!(
                            target: "rage_frame",
                            output = %surf.output.name(),
                            ?backdrop_us,
                            scene_us = t0.duration_since(scene_started).as_micros() as u64,
                            render_queue_us = queued_at.duration_since(t0).as_micros() as u64,
                            "queued frame"
                        );
                    }
                    let render_us = t0.elapsed().as_micros() as u64;
                    let max_us = surf
                        .output
                        .current_mode()
                        .map(|m| output_frame_interval(m.refresh).as_micros() as u64)
                        .unwrap_or(16_666);
                    surf.render_time_ewma_us =
                        update_render_time_ewma(surf.render_time_ewma_us, render_us, max_us);
                } else {
                    rt.state.send_frame_callbacks(&surf.output, elapsed_ms);
                }
            }
        }
        let _ = gpu.gbm.as_fd();
    }

    if let Some(pending) = pending_shot.take() {
        rt.state.finish_screenshot(pending, false);
    }
}

fn transform_abs_to_space(
    state: &RageState,
    event: &impl AbsolutePositionEvent<LibinputInputBackend>,
) -> smithay::utils::Point<f64, smithay::utils::Logical> {
    let (min_x, min_y, max_x, max_y) = state.space_pointer_bounds();
    let union_w = ((max_x - min_x).ceil() as i32 + 1).max(1);
    let union_h = ((max_y - min_y).ceil() as i32 + 1).max(1);
    let rel = event.position_transformed(Size::from((union_w, union_h)));
    smithay::utils::Point::from((
        (rel.x + min_x).clamp(min_x, max_x),
        (rel.y + min_y).clamp(min_y, max_y),
    ))
}

#[allow(clippy::too_many_arguments)]
fn handle_input(
    state: &mut RageState,
    session: &mut LibSeatSession,
    devices: &mut Vec<input::Device>,
    socket_name: &str,
    keyboard: &smithay::input::keyboard::KeyboardHandle<RageState>,
    pointer: &smithay::input::pointer::PointerHandle<RageState>,
    touch: &smithay::input::touch::TouchHandle<RageState>,
    event: InputEvent<LibinputInputBackend>,
) {
    use smithay::wayland::tablet_manager::{TabletDescriptor, TabletSeatTrait};

    match event {
        InputEvent::DeviceAdded { mut device } => {
            apply_libinput_prefs(&mut device, &state.theme.prefs);
            if device.has_capability(input::DeviceCapability::TabletTool) {
                state
                    .seat
                    .tablet_seat()
                    .add_tablet::<RageState>(&state.display_handle, &TabletDescriptor::from(&device));
            }
            if !devices.contains(&device) {
                devices.push(device);
            }
        }
        InputEvent::DeviceRemoved { device } => {
            devices.retain(|d| d != &device);
        }
        InputEvent::Keyboard { event } => {
            state.note_user_activity();
            let serial = SERIAL_COUNTER.next_serial();
            let pressed = event.state() == smithay::backend::input::KeyState::Pressed;
            enum DrmKeyOutcome {
                Shortcut(crate::handlers::CompositorShortcut),
                OverlayHandled,
                CommitSwitcher,
            }
            let mut chord_cycle_layout = false;
            let act = keyboard.input::<DrmKeyOutcome, _>(
                state,
                event.key_code(),
                event.state(),
                serial,
                event.time_msec(),
                |state, mods, handle| {
                    let (is_repeat, trigger_layout) = state.layout_switch.process_key(
                        event.key_code().raw(),
                        pressed,
                        mods,
                        handle.modified_sym(),
                        &handle.raw_syms(),
                    );
                    if trigger_layout {
                        chord_cycle_layout = true;
                    }
                    if !pressed
                        && state.shell.overlay == ActiveOverlay::WindowSwitcher
                        && !mods.alt
                    {
                        return FilterResult::Intercept(DrmKeyOutcome::CommitSwitcher);
                    }
                    if pressed {
                        if let Some(shortcut) = crate::handlers::classify_shortcut(
                            mods,
                            handle.modified_sym(),
                            &handle.raw_syms(),
                        ) {
                            if is_repeat && !crate::handlers::allows_repeat(shortcut) {
                                return FilterResult::Intercept(DrmKeyOutcome::OverlayHandled);
                            }
                            if matches!(
                                shortcut,
                                crate::handlers::CompositorShortcut::SwitchVt(_)
                                    | crate::handlers::CompositorShortcut::CycleLayout
                            ) || !state.session_locked
                            {
                                return FilterResult::Intercept(DrmKeyOutcome::Shortcut(shortcut));
                            }
                        }
                    }
                    if pressed
                        && state
                            .shell
                            .handle_overlay_key(handle.modified_sym(), handle.modified_sym().key_char())
                    {
                        return FilterResult::Intercept(DrmKeyOutcome::OverlayHandled);
                    }
                    FilterResult::Forward
                },
            );
            match act {
                Some(DrmKeyOutcome::Shortcut(crate::handlers::CompositorShortcut::SwitchVt(vt))) => {
                    let _ = session.change_vt(vt);
                }
                Some(DrmKeyOutcome::Shortcut(sc)) => state.execute_shortcut(sc, serial, socket_name),
                Some(DrmKeyOutcome::OverlayHandled) => {
                    let locked = state.shell.overlay == ActiveOverlay::LockScreen;
                    if state.session_locked != locked {
                        state.set_session_locked(locked);
                    }
                    state.flush_polkit_actions(serial);
                    state.flush_shell_dialog_actions(serial);
                    state.flush_screenshot_selection(serial);
                }
                Some(DrmKeyOutcome::CommitSwitcher) => {
                    state.commit_window_switcher(serial);
                }
                None if chord_cycle_layout => state.cycle_keyboard_layout(),
                None => {}
            }
        }
        InputEvent::PointerMotion { event } => {
            state.note_user_activity();
            let (min_x, min_y, max_x, max_y) = state.space_pointer_bounds();
            let pos = smithay::utils::Point::from((
                (state.pointer_location.x + event.delta_x()).clamp(min_x, max_x),
                (state.pointer_location.y + event.delta_y()).clamp(min_y, max_y),
            ));
            let serial = SERIAL_COUNTER.next_serial();
            state.dispatch_relative_pointer_motion(
                pointer,
                smithay::utils::Point::from((event.delta_x(), event.delta_y())),
                smithay::utils::Point::from((event.delta_x_unaccel(), event.delta_y_unaccel())),
                pos,
                event.time_msec(),
                event.time(),
                serial,
            );
        }
        InputEvent::PointerMotionAbsolute { event } => {
            state.note_user_activity();
            let pos = transform_abs_to_space(state, &event);
            let serial = SERIAL_COUNTER.next_serial();
            state.dispatch_pointer_motion(pointer, pos, event.time_msec(), serial);
        }
        InputEvent::PointerButton { event } => {
            state.note_user_activity();
            let serial = SERIAL_COUNTER.next_serial();
            state.dispatch_pointer_button(
                pointer,
                event.button_code(),
                event.state(),
                event.time_msec(),
                serial,
                socket_name,
            );
        }
        InputEvent::PointerAxis { event } => {
            state.dispatch_pointer_axis_event(pointer, &event);
        }
        InputEvent::GestureSwipeBegin { event } => {
            state.gesture_fingers = event.fingers();
            state.gesture_dx = 0.0;
            state.gesture_dy = 0.0;
            if event.fingers() != 3
                && !state.session_locked
                && state.shell.overlay == crate::shell::ActiveOverlay::None
            {
                let serial = SERIAL_COUNTER.next_serial();
                pointer.gesture_swipe_begin(
                    state,
                    &smithay::input::pointer::GestureSwipeBeginEvent {
                        serial,
                        time: event.time_msec(),
                        fingers: event.fingers(),
                    },
                );
            }
        }
        InputEvent::GestureSwipeUpdate { event } => {
            state.gesture_dx += event.delta_x();
            state.gesture_dy += event.delta_y();
            if state.gesture_fingers != 3
                && !state.session_locked
                && state.shell.overlay == crate::shell::ActiveOverlay::None
            {
                pointer.gesture_swipe_update(
                    state,
                    &smithay::input::pointer::GestureSwipeUpdateEvent {
                        time: event.time_msec(),
                        delta: (event.delta_x(), event.delta_y()).into(),
                    },
                );
            }
        }
        InputEvent::GestureSwipeEnd { event } => {
            let fingers = state.gesture_fingers;
            let dx = state.gesture_dx;
            let dy = state.gesture_dy;
            state.gesture_fingers = 0;
            state.gesture_dx = 0.0;
            state.gesture_dy = 0.0;
            let serial = SERIAL_COUNTER.next_serial();
            if fingers == 3 {
                state.handle_swipe_gesture(fingers, dx, dy, event.cancelled(), serial);
            } else if !state.session_locked
                && state.shell.overlay == crate::shell::ActiveOverlay::None
            {
                pointer.gesture_swipe_end(
                    state,
                    &smithay::input::pointer::GestureSwipeEndEvent {
                        serial,
                        time: event.time_msec(),
                        cancelled: event.cancelled(),
                    },
                );
            }
        }
        InputEvent::GesturePinchBegin { event } => {
            if !state.session_locked && state.shell.overlay == crate::shell::ActiveOverlay::None {
                let serial = SERIAL_COUNTER.next_serial();
                pointer.gesture_pinch_begin(
                    state,
                    &smithay::input::pointer::GesturePinchBeginEvent {
                        serial,
                        time: event.time_msec(),
                        fingers: event.fingers(),
                    },
                );
            }
        }
        InputEvent::GesturePinchUpdate { event } => {
            if !state.session_locked && state.shell.overlay == crate::shell::ActiveOverlay::None {
                pointer.gesture_pinch_update(
                    state,
                    &smithay::input::pointer::GesturePinchUpdateEvent {
                        time: event.time_msec(),
                        delta: (event.delta_x(), event.delta_y()).into(),
                        scale: event.scale(),
                        rotation: event.rotation(),
                    },
                );
            }
        }
        InputEvent::GesturePinchEnd { event } => {
            if !state.session_locked && state.shell.overlay == crate::shell::ActiveOverlay::None {
                let serial = SERIAL_COUNTER.next_serial();
                pointer.gesture_pinch_end(
                    state,
                    &smithay::input::pointer::GesturePinchEndEvent {
                        serial,
                        time: event.time_msec(),
                        cancelled: event.cancelled(),
                    },
                );
            }
        }
        InputEvent::GestureHoldBegin { event } => {
            if !state.session_locked && state.shell.overlay == crate::shell::ActiveOverlay::None {
                let serial = SERIAL_COUNTER.next_serial();
                pointer.gesture_hold_begin(
                    state,
                    &smithay::input::pointer::GestureHoldBeginEvent {
                        serial,
                        time: event.time_msec(),
                        fingers: event.fingers(),
                    },
                );
            }
        }
        InputEvent::GestureHoldEnd { event } => {
            if !state.session_locked && state.shell.overlay == crate::shell::ActiveOverlay::None {
                let serial = SERIAL_COUNTER.next_serial();
                pointer.gesture_hold_end(
                    state,
                    &smithay::input::pointer::GestureHoldEndEvent {
                        serial,
                        time: event.time_msec(),
                        cancelled: event.cancelled(),
                    },
                );
            }
        }
        InputEvent::TouchDown { event } => {
            let pos = transform_abs_to_space(state, &event);
            let serial = SERIAL_COUNTER.next_serial();
            state.dispatch_touch_down(touch, event.slot(), pos, event.time_msec(), serial);
        }
        InputEvent::TouchMotion { event } => {
            let pos = transform_abs_to_space(state, &event);
            state.dispatch_touch_motion(touch, event.slot(), pos, event.time_msec());
        }
        InputEvent::TouchUp { event } => {
            let serial = SERIAL_COUNTER.next_serial();
            state.dispatch_touch_up(touch, event.slot(), event.time_msec(), serial);
        }
        InputEvent::TouchCancel { .. } => {
            state.dispatch_touch_cancel(touch);
        }
        InputEvent::TouchFrame { .. } => {
            state.dispatch_touch_frame(touch);
        }
        InputEvent::TabletToolProximity { event } => {
            state.note_user_activity();
            let pos = transform_abs_to_space(state, &event);
            let serial = SERIAL_COUNTER.next_serial();
            let tablet_seat = state.seat.tablet_seat();
            let dh = state.display_handle.clone();
            let tool = tablet_seat.add_tool::<RageState>(state, &dh, &event.tool());
            if event.state() == ProximityState::Out
                || state.session_locked
                || state.shell.overlay != crate::shell::ActiveOverlay::None
            {
                tool.proximity_out(event.time_msec());
            } else if let (Some((surf, surf_loc)), Some(tab)) = (
                state.surface_under(pos),
                devices
                    .iter()
                    .find(|d| d.has_capability(input::DeviceCapability::TabletTool))
                    .and_then(|d| tablet_seat.get_tablet(&TabletDescriptor::from(d))),
            ) {
                tool.proximity_in(pos, (surf, surf_loc.to_f64()), &tab, serial, event.time_msec());
            }
        }
        InputEvent::TabletToolAxis { event } => {
            state.note_user_activity();
            let pos = transform_abs_to_space(state, &event);
            let serial = SERIAL_COUNTER.next_serial();
            let tablet_seat = state.seat.tablet_seat();
            let dh = state.display_handle.clone();
            let tool = tablet_seat.add_tool::<RageState>(state, &dh, &event.tool());
            if state.session_locked || state.shell.overlay != crate::shell::ActiveOverlay::None {
                tool.proximity_out(event.time_msec());
                return;
            }
            if event.pressure_has_changed() {
                tool.pressure(event.pressure());
            }
            if event.distance_has_changed() {
                tool.distance(event.distance());
            }
            if event.tilt_has_changed() {
                tool.tilt(event.tilt());
            }
            if event.rotation_has_changed() {
                tool.rotation(event.rotation());
            }
            if event.slider_has_changed() {
                tool.slider_position(event.slider_position());
            }
            if event.wheel_has_changed() {
                tool.wheel(event.wheel_delta(), event.wheel_delta_discrete());
            }
            let under = state.surface_under(pos).map(|(s, l)| (s, l.to_f64()));
            if let Some(tab) = devices
                .iter()
                .find(|d| d.has_capability(input::DeviceCapability::TabletTool))
                .and_then(|d| tablet_seat.get_tablet(&TabletDescriptor::from(d)))
            {
                tool.motion(pos, under, &tab, serial, event.time_msec());
            }
        }
        InputEvent::TabletToolTip { event } => {
            state.note_user_activity();
            let serial = SERIAL_COUNTER.next_serial();
            let dh = state.display_handle.clone();
            let tool = state
                .seat
                .tablet_seat()
                .add_tool::<RageState>(state, &dh, &event.tool());
            if state.session_locked || state.shell.overlay != crate::shell::ActiveOverlay::None {
                return;
            }
            match event.tip_state() {
                input::event::tablet_tool::TipState::Down => tool.tip_down(serial, event.time_msec()),
                input::event::tablet_tool::TipState::Up => tool.tip_up(event.time_msec()),
            }
        }
        InputEvent::TabletToolButton { event } => {
            state.note_user_activity();
            let serial = SERIAL_COUNTER.next_serial();
            let dh = state.display_handle.clone();
            let tool = state
                .seat
                .tablet_seat()
                .add_tool::<RageState>(state, &dh, &event.tool());
            if state.session_locked || state.shell.overlay != crate::shell::ActiveOverlay::None {
                return;
            }
            tool.button(event.button(), event.button_state().into(), serial, event.time_msec());
        }
        _ => {}
    }
}

/// Maps Settings pointer speed (`0..=100`, default `50`) to libinput acceleration (`-1.0..=1.0`).
fn pointer_speed_to_libinput_accel(speed_pct: u8) -> f64 {
    ((speed_pct.min(100) as f64 - 50.0) / 50.0).clamp(-1.0, 1.0)
}

/// Applies Settings input preferences (`tap_to_click`, `natural_scroll`, `pointer_speed`) to a libinput device.
fn apply_libinput_prefs(device: &mut input::Device, prefs: &rage_theme::DesktopPrefs) {
    let is_touchpad = device.config_tap_finger_count() > 0;
    if is_touchpad {
        let _ = device.config_tap_set_enabled(prefs.tap_to_click);
        let _ = device.config_dwt_set_enabled(true);
    }
    if device.config_scroll_has_natural_scroll() {
        // Apply natural scrolling only to touchpads so desktop mouse wheels keep standard direction.
        let _ = device.config_scroll_set_natural_scroll_enabled(is_touchpad && prefs.natural_scroll);
    }
    if device.config_accel_is_available() {
        let _ = device.config_accel_set_speed(pointer_speed_to_libinput_accel(prefs.pointer_speed));
    }
}

/// Applies HiDPI scale factor and optional `width x height` DRM modeset to active outputs.
fn apply_drm_display_prefs(rt: &mut DrmRuntime, mode_req: Option<(i32, i32)>) {
    let scale = rt.state.display_scale();
    for gpu in rt.gpus.values_mut() {
        for surf in gpu.surfaces.values_mut() {
            let mut next_mode: Option<Mode> = None;
            if let (true, Some((req_w, req_h))) = (surf.is_primary, mode_req) {
                if let Ok(conn) = gpu.drm.get_connector(surf.conn, false) {
                    if let Some(drm_mode) = conn
                        .modes()
                        .iter()
                        .filter(|m| m.size() == (req_w as u16, req_h as u16))
                        .max_by_key(|m| Mode::from(**m).refresh)
                        .copied()
                    {
                        if let Err(err) = surf.compositor.use_mode(drm_mode) {
                            warn!(?err, "DRM mode switch failed");
                        } else {
                            let sm_mode = Mode::from(drm_mode);
                            surf.output.set_preferred(sm_mode);
                            next_mode = Some(sm_mode);
                        }
                    }
                }
            }

            surf.output.change_current_state(
                next_mode,
                None,
                Some(Scale::Fractional(scale)),
                None,
            );
            surf.compositor.set_output_mode_source((&surf.output).into());

            let phys = surf
                .output
                .current_mode()
                .map(|m| m.size)
                .unwrap_or_else(|| (1280, 800).into());
            let logical = crate::state::scaled_logical_size(phys.w, phys.h, scale);
            rt.state.shell.sync_output(
                &surf.output.name(),
                logical,
                scale,
                surf.is_primary,
                gpu.dev_id,
                Some(&gpu.shaders),
                &rt.state.theme,
            );
        }
    }
    reflow_outputs_and_relocate_windows(rt);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_pointer_speed_percentage_to_libinput_range() {
        assert!((pointer_speed_to_libinput_accel(0) + 1.0).abs() < 1e-6);
        assert!(pointer_speed_to_libinput_accel(50).abs() < 1e-6);
        assert!((pointer_speed_to_libinput_accel(100) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn selects_highest_refresh_at_preferred_resolution() {
        let modes = [
            (2560, 1440, 60_000, true),
            (2560, 1440, 144_000, false),
            (2560, 1440, 165_000, false),
            (1920, 1080, 240_000, false),
        ];
        assert_eq!(select_best_mode_index(&modes), Some(2));
        assert_eq!(select_best_mode_index(&[]), None);
    }

    #[test]
    fn computes_frame_interval_and_dispatch_timeout() {
        assert_eq!(output_frame_interval(0), Duration::from_nanos(16_666_666));
        assert_eq!(output_frame_interval(60_000), Duration::from_nanos(16_666_666));
        assert_eq!(output_frame_interval(120_000), Duration::from_nanos(8_333_333));
        assert_eq!(output_frame_interval(144_000), Duration::from_nanos(6_944_444));
        assert_eq!(output_frame_interval(240_000), Duration::from_nanos(4_166_666));

        let iv_144 = output_frame_interval(144_000);
        let idle = Duration::from_millis(250);
        assert_eq!(drm_dispatch_timeout(true, false, true, false, iv_144, idle), Duration::ZERO);
        assert_eq!(drm_dispatch_timeout(false, true, true, false, iv_144, idle), iv_144);
        assert_eq!(
            drm_dispatch_timeout(false, false, false, true, iv_144, idle),
            Duration::from_millis(16)
        );
        assert_eq!(drm_dispatch_timeout(false, false, true, false, iv_144, idle), idle);
    }

    #[test]
    fn vrr_policy_enables_only_for_supported_fullscreen_direct_scanout() {
        assert!(!should_enable_vrr(false, false));
        assert!(!should_enable_vrr(false, true));
        assert!(!should_enable_vrr(true, false));
        assert!(should_enable_vrr(true, true));
    }

    #[test]
    fn dynamic_frame_scheduler_adapts_ewma_margin_and_deadline() {
        assert_eq!(update_render_time_ewma(2_000, 2_000, 8_000), 2_000);
        // Spike reacts faster (25% weight) while clamping to max_us
        assert_eq!(update_render_time_ewma(2_000, 6_000, 8_000), 3_000);
        assert_eq!(update_render_time_ewma(2_000, 50_000, 8_000), 3_500);
        // Drop decays smoothly (12.5% weight)
        assert_eq!(update_render_time_ewma(2_000, 400, 8_000), 1_800);

        // Safety margin widens by +500µs on miss (capped at 4000) and tightens by -50µs (min 1000)
        assert_eq!(update_safety_margin(1_500, true), 2_000);
        assert_eq!(update_safety_margin(3_800, true), 4_000);
        assert_eq!(update_safety_margin(1_500, false), 1_450);
        assert_eq!(update_safety_margin(1_020, false), 1_000);

        let vb = Instant::now();
        let iv = Duration::from_micros(10_000);
        let dl = compute_next_render_deadline(vb, iv, 2_000, 1_500);
        assert_eq!(dl.duration_since(vb), Duration::from_micros(6_500));
        // Heavy load exceeding frame interval saturates cleanly to immediate render
        assert_eq!(compute_next_render_deadline(vb, iv, 12_000, 2_000), vb);
    }

    #[test]
    fn collects_overlay_scanout_formats_intersected_with_renderer() {
        use drm::control::PlaneType;
        use drm_fourcc::{DrmFormat, DrmModifier};

        let argb_lin = DrmFormat {
            code: DrmFourcc::Argb8888,
            modifier: DrmModifier::Linear,
        };
        let nv12_lin = DrmFormat {
            code: DrmFourcc::Nv12,
            modifier: DrmModifier::Linear,
        };
        let renderer_set = FormatSet::from_iter([argb_lin]);
        let overlay_set = FormatSet::from_iter([argb_lin, nv12_lin]);

        let planes = [PlaneInfo {
            handle: unsafe { std::mem::transmute::<u32, drm::control::plane::Handle>(42u32) },
            type_: PlaneType::Overlay,
            zpos: Some(1),
            formats: overlay_set,
            size_hints: None,
        }];
        let collected = collect_overlay_scanout_formats(&planes, &renderer_set);
        assert_eq!(collected, vec![argb_lin]);
        assert!(collect_overlay_scanout_formats(&[], &renderer_set).is_empty());
    }
}
