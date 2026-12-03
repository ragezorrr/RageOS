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
        allocator::gbm::{GbmAllocator, GbmBufferFlags, GbmDevice},
        drm::{
            compositor::{DrmCompositor, FrameFlags},
            exporter::gbm::GbmFramebufferExporter,
            DrmDevice, DrmDeviceFd, DrmEvent, DrmEventTime, DrmNode, NodeType, VrrSupport,
        },
        egl::{EGLContext, EGLDevice, EGLDisplay},
        input::{
            AbsolutePositionEvent, Event, GestureBeginEvent, GestureEndEvent,
            GestureSwipeUpdateEvent, InputEvent, KeyboardKeyEvent, PointerButtonEvent,
            PointerMotionEvent,
        },
        libinput::{LibinputInputBackend, LibinputSessionInterface},
        renderer::{
            element::{surface::WaylandSurfaceRenderElement, AsRenderElements},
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
        wayland_server::{Display, ListeningSocket, Resource},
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
    compositor: RageDrmCompositor,
    is_primary: bool,
    vblank_pending: bool,
    vrr_supported: bool,
}

fn should_enable_vrr(vrr_supported: bool, fullscreen_direct: bool) -> bool {
    vrr_supported && fullscreen_direct
}

struct GpuDevice {
    drm: DrmDevice,
    gbm: GbmDevice<DrmDeviceFd>,
    renderer: GlesRenderer,
    surfaces: HashMap<crtc::Handle, OutputSurface>,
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
    Space=smithay::desktop::space::SpaceRenderElements<GlesRenderer, WaylandSurfaceRenderElement<GlesRenderer>>,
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

    let mut state = RageState::new(dh.clone(), &seat_name);
    let xkb_cfg = smithay::input::keyboard::XkbConfig {
        layout: "us,ru",
        ..Default::default()
    };
    let keyboard = state
        .seat
        .add_keyboard(xkb_cfg, 200, 25)
        .or_else(|_| state.seat.add_keyboard(Default::default(), 200, 25))?;
    let pointer = state.seat.add_pointer();

    let listener = ListeningSocket::bind_auto("wayland-rage", 0..32)?;
    let socket_name = listener
        .socket_name()
        .and_then(|s| s.to_str())
        .unwrap_or("wayland-rage-0")
        .to_string();
    info!(%socket_name, %seat_name, "DRM compositor listening on Wayland socket");
    std::env::set_var("WAYLAND_DISPLAY", &socket_name);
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
                for surf in gpu.surfaces.into_values() {
                    rt.state.space.unmap_output(&surf.output);
                }
            }
        }
        UdevEvent::Changed { .. } => {}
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
        for gpu in runtime.gpus.values() {
            for surf in gpu.surfaces.values() {
                if surf.vblank_pending {
                    any_vblank_pending = true;
                } else {
                    any_surface_ready = true;
                }
                if let Some(mode) = surf.output.current_mode() {
                    fastest_refresh_mhz = fastest_refresh_mhz.max(mode.refresh);
                }
            }
        }
        let frame_interval = output_frame_interval(fastest_refresh_mhz);
        let dispatch_timeout = drm_dispatch_timeout(
            force_render,
            prev_animated,
            any_surface_ready,
            any_vblank_pending,
            frame_interval,
            runtime.state.shell.next_idle_timeout(),
        );
        if event_loop
            .dispatch(Some(dispatch_timeout), &mut runtime)
            .is_err()
        {
            break;
        }
        let _ = runtime.display.dispatch_clients(&mut runtime.state);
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
        let needs_render = force_render
            || want_shot
            || animated
            || runtime.state.surface_committed
            || runtime.state.shell.needs_redraw()
            || pointer_moved
            || cursor_dirty;
        let any_ready = runtime
            .gpus
            .values()
            .any(|g| g.surfaces.values().any(|s| !s.vblank_pending));

        if needs_render && (any_ready || want_shot) {
            render_all_outputs(&mut runtime);
            force_render = false;
            runtime.state.surface_committed = false;
            last_pointer_location = runtime.state.pointer_location;
        } else if needs_render {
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
    rt.state.shell.init_shaders(shaders, &rt.state.theme);

    let renderer_formats = renderer.dmabuf_formats();
    let egl_render_node = EGLDevice::device_for_display(&egl_display)
        .ok()
        .and_then(|d| d.try_get_render_node().ok().flatten());
    let drm_dev_id = drm.device_fd().dev_id().ok();
    let res_handles = drm.resource_handles()?;
    let mut surfaces = HashMap::new();
    let mut next_output_x: i32 = 0;

    for conn_handle in res_handles.connectors() {
        let conn = drm.get_connector(*conn_handle, true)?;
        if conn.state() != connector::State::Connected {
            continue;
        }
        let Some(mode) = select_best_drm_mode(conn.modes()) else {
            continue;
        };
        let Some(enc_handle) = conn.current_encoder().or_else(|| conn.encoders().first().copied()) else {
            continue;
        };
        let enc = drm.get_encoder(enc_handle)?;
        let Some(crtc_handle) = enc.crtc().or_else(|| {
            res_handles
                .crtcs()
                .iter()
                .find(|c| !surfaces.contains_key(*c))
                .copied()
        }) else {
            continue;
        };

        let surface = drm.create_surface(crtc_handle, mode, &[*conn_handle])?;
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
        let _global = output.create_global::<RageState>(&rt.display.handle());
        let sm_mode = Mode::from(mode);
        let scale = rt.state.display_scale();
        let logical = crate::state::scaled_logical_size(sm_mode.size.w, sm_mode.size.h, scale);
        let out_loc = (next_output_x, 0);
        output.change_current_state(
            Some(sm_mode),
            Some(Transform::Normal),
            Some(Scale::Fractional(scale)),
            Some(out_loc.into()),
        );
        output.set_preferred(sm_mode);
        rt.state.space.map_output(&output, out_loc);
        if next_output_x == 0 {
            rt.state
                .shell
                .sync_theme_and_size(&rt.state.theme, logical);
            rt.state.sync_fullscreen_window_to_primary();
        }
        next_output_x += logical.w;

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

        let vrr_supported = matches!(drm_comp.vrr_supported(*conn_handle), Ok(VrrSupport::Supported));
        let is_primary = out_loc.0 == 0;
        surfaces.insert(
            crtc_handle,
            OutputSurface {
                conn: *conn_handle,
                output,
                compositor: drm_comp,
                is_primary,
                vblank_pending: false,
                vrr_supported,
            },
        );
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
            let elapsed_ms = rt.start_time.elapsed().as_millis() as u32;
            if let Some(gpu) = rt.gpus.get_mut(&key) {
                if let Some(surf) = gpu.surfaces.get_mut(&crtc) {
                    let submitted = surf.compositor.frame_submitted().ok().flatten().flatten();
                    surf.vblank_pending = false;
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
            drm,
            gbm,
            renderer,
            surfaces,
        },
    );
    Ok(())
}

fn render_all_outputs(rt: &mut DrmRuntime) {
    let clear = rt.state.theme.palette().desktop_fallback_bg.to_array();
    let elapsed_ms = rt.start_time.elapsed().as_millis() as u32;
    let mut pending_shot = rt.state.take_screenshot_request();
    let hide_shell = rt.state.has_fullscreen_window();
    let direct_scanout_win = if hide_shell {
        rt.state.active_fullscreen_window()
    } else {
        None
    };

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

        let out_sz = primary_output
            .as_ref()
            .and_then(|o| o.current_mode().map(|m| m.size))
            .unwrap_or_else(|| (1280, 800).into());
        let primary_scale = primary_output
            .as_ref()
            .map(|o| o.current_scale().fractional_scale())
            .unwrap_or(1.0);
        let mut cached_primary_wins = if direct_scanout_win.is_none() {
            primary_output.as_ref().and_then(|o| {
                space_render_elements(&mut gpu.renderer, [&rt.state.space], o, 1.0_f32).ok()
            })
        } else {
            None
        };
        if !hide_shell {
            if let Some(preview_wins) = cached_primary_wins.as_deref() {
                rt.state
                    .shell
                    .prepare_backdrop(&mut gpu.renderer, out_sz, primary_scale, preview_wins);
            }
        }
        let win_shadows = if hide_shell {
            Vec::new()
        } else {
            rt.state.shell.window_shadow_elements(&rt.state.space, &rt.state.theme)
        };
        for surf in gpu.surfaces.values_mut() {
            let is_primary_target = primary_output.as_ref() == Some(&surf.output);
            let want_shot = is_primary_target && pending_shot.is_some();
            if surf.vblank_pending && !want_shot {
                continue;
            }
            let out_scale = surf.output.current_scale().fractional_scale();
            let out_geo = rt
                .state
                .space
                .output_geometry(&surf.output)
                .unwrap_or_default();
            let fs_elems = if is_primary_target {
                direct_scanout_win.as_ref().map(|fs_win| {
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
                })
            } else {
                None
            };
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
            } else {
                let win_elems = if is_primary_target {
                    if let Some(w) = cached_primary_wins.take() {
                        w
                    } else if let Ok(w) = space_render_elements(
                        &mut gpu.renderer,
                        [&rt.state.space],
                        &surf.output,
                        1.0_f32,
                    ) {
                        w
                    } else {
                        continue;
                    }
                } else if let Ok(w) = space_render_elements(
                    &mut gpu.renderer,
                    [&rt.state.space],
                    &surf.output,
                    1.0_f32,
                ) {
                    w
                } else {
                    continue;
                };
                let shell_elems = if surf.is_primary && !hide_shell {
                    rt.state.shell.render_elements(&mut gpu.renderer, &rt.state.theme, out_scale)
                } else {
                    Vec::new()
                };
                let mut v: Vec<DrmElements> =
                    Vec::with_capacity(shell_elems.len() + win_elems.len() + win_shadows.len() + 3);
                v.extend(shell_elems.into_iter().map(DrmElements::Shell));
                v.extend(win_elems.into_iter().map(DrmElements::Space));
                v.extend(
                    win_shadows
                        .iter()
                        .cloned()
                        .map(|s| DrmElements::Shell(ShellRenderElement::Glass(s))),
                );
                if let Some(wp) = rt.state.shell.wallpaper_element(&mut gpu.renderer) {
                    v.push(DrmElements::Shell(wp));
                }
                (v, clear, FrameFlags::DEFAULT)
            };

            let mut cursor_insert_idx = 0;
            if let Some(nc) = rt.state.shell.night_color_element() {
                elems.insert(0, DrmElements::Shell(nc));
                cursor_insert_idx = 1;
            }
            let out_pos = out_geo.loc;
            let rel_cursor = smithay::utils::Point::from((
                rt.state.pointer_location.x - out_pos.x as f64,
                rt.state.pointer_location.y - out_pos.y as f64,
            ));
            let mut cursor_elem = rt
                .state
                .shell
                .cursor_element(
                    &mut gpu.renderer,
                    rel_cursor,
                    &rt.state.theme,
                    &rt.state.cursor_status,
                    hide_shell,
                    out_scale,
                )
                .map(DrmElements::Shell);

            if is_primary_target {
                if let Some(pending) = pending_shot.take() {
                    let phys = surf.output.current_mode().map(|m| m.size).unwrap_or(out_sz);
                    let saved = if let Some(wkey) = pending.req.target_window_key {
                        rt.state
                            .capture_isolated_window_screenshot(
                                &mut gpu.renderer,
                                &surf.output,
                                phys,
                                out_scale,
                                wkey,
                                &pending,
                            )
                            .unwrap_or_else(|| {
                                crate::state::save_offscreen_elements(
                                    &mut gpu.renderer,
                                    phys,
                                    out_scale,
                                    frame_clear,
                                    &elems,
                                    &pending.req.path,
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
                        crate::state::save_offscreen_elements(
                            &mut gpu.renderer,
                            phys,
                            out_scale,
                            frame_clear,
                            &elems,
                            &pending.req.path,
                            pending.req.crop,
                            false,
                        )
                    };
                    rt.state.finish_screenshot(pending, saved);
                }
            }
            if let Some(cur) = cursor_elem.take() {
                elems.insert(cursor_insert_idx, cur);
            }

            if !surf.vblank_pending {
                let want_vrr = should_enable_vrr(surf.vrr_supported, fullscreen_direct);
                if surf.compositor.vrr_enabled() != want_vrr {
                    if let Err(err) = surf.compositor.use_vrr(want_vrr) {
                        warn!(?err, want_vrr, "Failed to toggle DRM VRR state");
                    }
                }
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
                if !queued {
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

fn handle_input(
    state: &mut RageState,
    session: &mut LibSeatSession,
    devices: &mut Vec<input::Device>,
    socket_name: &str,
    keyboard: &smithay::input::keyboard::KeyboardHandle<RageState>,
    pointer: &smithay::input::pointer::PointerHandle<RageState>,
    event: InputEvent<LibinputInputBackend>,
) {
    match event {
        InputEvent::DeviceAdded { mut device } => {
            apply_libinput_prefs(&mut device, &state.theme.prefs);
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
            let act = keyboard.input::<DrmKeyOutcome, _>(
                state,
                event.key_code(),
                event.state(),
                serial,
                event.time_msec(),
                |state, mods, handle| {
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
                None => {}
            }
        }
        InputEvent::PointerMotion { event } => {
            state.note_user_activity();
            let max_x = state
                .space
                .outputs()
                .filter_map(|o| state.space.output_geometry(o))
                .map(|g| g.loc.x + g.size.w)
                .max()
                .unwrap_or(state.shell.output_size.w)
                .max(1) as f64;
            let max_y = state
                .space
                .outputs()
                .filter_map(|o| state.space.output_geometry(o))
                .map(|g| g.loc.y + g.size.h)
                .max()
                .unwrap_or(state.shell.output_size.h)
                .max(1) as f64;
            let pos = smithay::utils::Point::from((
                (state.pointer_location.x + event.delta_x()).clamp(0.0, max_x - 1.0),
                (state.pointer_location.y + event.delta_y()).clamp(0.0, max_y - 1.0),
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
            let sz: Size<i32, _> = state.shell.output_size;
            let pos = event.position_transformed(sz);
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
        }
        InputEvent::GestureSwipeUpdate { event } => {
            state.gesture_dx += event.delta_x();
            state.gesture_dy += event.delta_y();
        }
        InputEvent::GestureSwipeEnd { event } => {
            let fingers = state.gesture_fingers;
            let dx = state.gesture_dx;
            let dy = state.gesture_dy;
            state.gesture_fingers = 0;
            state.gesture_dx = 0.0;
            state.gesture_dy = 0.0;
            let serial = SERIAL_COUNTER.next_serial();
            state.handle_swipe_gesture(fingers, dx, dy, event.cancelled(), serial);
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

            if surf.is_primary {
                let phys = surf
                    .output
                    .current_mode()
                    .map(|m| m.size)
                    .unwrap_or_else(|| (1280, 800).into());
                let logical = crate::state::scaled_logical_size(phys.w, phys.h, scale);
                rt.state
                    .shell
                    .sync_theme_and_size(&rt.state.theme, logical);
                rt.state.sync_fullscreen_window_to_primary();
            }
        }
    }
    rt.state.sync_fractional_scales();
    rt.state.shell.mark_backdrop_dirty();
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
}
