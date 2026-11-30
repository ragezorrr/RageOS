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
            gbm::{GbmAllocator, GbmBufferFlags, GbmDevice},
            Fourcc,
        },
        drm::{
            compositor::DrmCompositor, exporter::gbm::GbmFramebufferExporter, DrmDevice,
            DrmDeviceFd, DrmEvent, DrmNode, NodeType,
        },
        egl::{EGLContext, EGLDevice, EGLDisplay},
        input::{
            AbsolutePositionEvent, Event, GestureBeginEvent, GestureEndEvent,
            GestureSwipeUpdateEvent, InputEvent, KeyboardKeyEvent, PointerButtonEvent,
            PointerMotionEvent,
        },
        libinput::{LibinputInputBackend, LibinputSessionInterface},
        renderer::{
            gles::{GlesRenderer, GlesTexture},
            utils::draw_render_elements,
            Bind, ExportMem, Frame, ImportDma, Offscreen, Renderer,
        },
        session::{libseat::LibSeatSession, Event as SessionEvent, Session},
        udev::{primary_gpu, UdevBackend, UdevEvent},
    },
    desktop::space::space_render_elements,
    input::keyboard::FilterResult,
    output::{Mode, Output, PhysicalProperties, Scale, Subpixel},
    reexports::{
        wayland_protocols::wp::linux_dmabuf::zv1::server::zwp_linux_dmabuf_feedback_v1::TrancheFlags,
        wayland_server::{Display, ListeningSocket},
    },
    render_elements,
    utils::{Buffer as BufferCoord, DeviceFd, Rectangle, Size, Transform, SERIAL_COUNTER},
    wayland::dmabuf::DmabufFeedbackBuilder,
};
use tracing::{info, warn};

use crate::{
    shaders::ShellShaders,
    shell::{ActiveOverlay, ShellRenderElement},
    state::RageState,
};

type RageDrmCompositor =
    DrmCompositor<GbmAllocator<DrmDeviceFd>, GbmFramebufferExporter<DrmDeviceFd>, (), DrmDeviceFd>;

struct OutputSurface {
    conn: connector::Handle,
    output: Output,
    compositor: RageDrmCompositor,
    is_primary: bool,
    vblank_pending: bool,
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
    Space=smithay::desktop::space::SpaceRenderElements<GlesRenderer, smithay::backend::renderer::element::surface::WaylandSurfaceRenderElement<GlesRenderer>>,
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
        if let Err(err) = init_gpu(&mut runtime, &loop_handle, dev_id as u64, &path) {
            warn!(?path, ?err, "Skipping DRM device");
        }
    }
    if runtime.state.greeter_mode {
        let out_sz = runtime.state.shell.output_size;
        runtime.state.pointer_location =
            smithay::utils::Point::from((out_sz.w as f64 * 0.5, out_sz.h as f64 * 0.5));
        runtime.state.launch_greeter(&runtime.socket_name);
    }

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
            if let Err(err) = init_gpu(rt, &lh_udev, device_id as u64, &path) {
                warn!(?path, ?err, "Failed to initialize hotplugged GPU");
            }
        }
        UdevEvent::Removed { device_id } => {
            if let Some(gpu) = rt.gpus.remove(&(device_id as u64)) {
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
        let any_vblank_pending = runtime
            .gpus
            .values()
            .any(|g| g.surfaces.values().any(|s| s.vblank_pending));
        let dispatch_timeout = if force_render || prev_animated || any_vblank_pending {
            Duration::from_millis(16)
        } else {
            Duration::from_millis(50)
        };
        if event_loop
            .dispatch(Some(dispatch_timeout), &mut runtime)
            .is_err()
        {
            break;
        }
        let _ = runtime.display.dispatch_clients(&mut runtime.state);
        if let Some(xw) = &mut runtime.xwayland {
            xw.dispatch(&mut runtime.state);
        }
        // Flush keyboard/pointer/frame events to clients immediately before compositor rendering work.
        let _ = runtime.display.flush_clients();

        runtime.state.poll_theme_sync();
        if runtime.state.take_input_prefs_dirty() {
            let prefs = runtime.state.theme.prefs.clone();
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
        let Some(mode) = conn
            .modes()
            .iter()
            .find(|m| m.mode_type().contains(drm::control::ModeTypeFlags::PREFERRED))
            .or_else(|| conn.modes().first())
            .copied()
        else {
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
        let sm_mode = Mode {
            size: (mode.size().0 as i32, mode.size().1 as i32).into(),
            refresh: (mode.vrefresh() * 1000) as i32,
        };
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

        let is_primary = out_loc.0 == 0;
        surfaces.insert(
            crtc_handle,
            OutputSurface {
                conn: *conn_handle,
                output,
                compositor: drm_comp,
                is_primary,
                vblank_pending: false,
            },
        );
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

    let key = dev_id as u64;
    loop_handle.insert_source(notifier, move |event, _, rt| match event {
        DrmEvent::VBlank(crtc) => {
            let elapsed_ms = rt.start_time.elapsed().as_millis() as u32;
            if let Some(gpu) = rt.gpus.get_mut(&key) {
                if let Some(surf) = gpu.surfaces.get_mut(&crtc) {
                    let _ = surf.compositor.frame_submitted();
                    surf.vblank_pending = false;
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
        let mut cached_primary_wins = primary_output.as_ref().and_then(|o| {
            space_render_elements(&mut gpu.renderer, [&rt.state.space], o, primary_scale as f32).ok()
        });
        if !hide_shell {
            if let Some(preview_wins) = cached_primary_wins.as_deref() {
                rt.state
                    .shell
                    .prepare_backdrop(&mut gpu.renderer, out_sz, preview_wins);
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
            let win_elems = if is_primary_target {
                if let Some(w) = cached_primary_wins.take() {
                    w
                } else if let Ok(w) = space_render_elements(
                    &mut gpu.renderer,
                    [&rt.state.space],
                    &surf.output,
                    out_scale as f32,
                ) {
                    w
                } else {
                    continue;
                }
            } else if let Ok(w) = space_render_elements(
                &mut gpu.renderer,
                [&rt.state.space],
                &surf.output,
                out_scale as f32,
            ) {
                w
            } else {
                continue;
            };
            let shell_elems = if surf.is_primary && !hide_shell {
                rt.state.shell.render_elements(&mut gpu.renderer, &rt.state.theme)
            } else {
                Vec::new()
            };
            let mut elems: Vec<DrmElements> =
                Vec::with_capacity(shell_elems.len() + win_elems.len() + win_shadows.len() + 3);
            let mut cursor_insert_idx = 0;
            if let Some(nc) = rt.state.shell.night_color_element() {
                elems.push(DrmElements::Shell(nc));
                cursor_insert_idx = 1;
            }
            let out_pos = rt.state.space.output_geometry(&surf.output).map(|g| g.loc).unwrap_or_default();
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

            elems.extend(shell_elems.into_iter().map(DrmElements::Shell));
            elems.extend(win_elems.into_iter().map(DrmElements::Space));
            elems.extend(
                win_shadows
                    .iter()
                    .cloned()
                    .map(|s| DrmElements::Shell(ShellRenderElement::Glass(s))),
            );
            if let Some(wp) = rt.state.shell.wallpaper_element(&mut gpu.renderer) {
                elems.push(DrmElements::Shell(wp));
            }

            if is_primary_target {
                if let Some(pending) = pending_shot.take() {
                    if pending.req.include_pointer {
                        if let Some(cur) = cursor_elem.take() {
                            elems.insert(cursor_insert_idx, cur);
                        }
                    }
                    let phys = surf.output.current_mode().map(|m| m.size).unwrap_or(out_sz);
                    let buf_sz: Size<i32, BufferCoord> = Size::from((phys.w.max(1), phys.h.max(1)));
                    let full_dmg = [Rectangle::from_size(phys)];
                    let region = Rectangle::from_size(buf_sz);
                    let phys_crop = pending.req.crop.map(|r| {
                        let max_w = phys.w.max(1) as u32;
                        let max_h = phys.h.max(1) as u32;
                        let x = ((r.x as f64 * out_scale).round().max(0.0) as u32)
                            .min(max_w.saturating_sub(1));
                        let y = ((r.y as f64 * out_scale).round().max(0.0) as u32)
                            .min(max_h.saturating_sub(1));
                        let w = ((r.w as f64 * out_scale).round().max(1.0) as u32).min(max_w - x);
                        let h = ((r.h as f64 * out_scale).round().max(1.0) as u32).min(max_h - y);
                        (x, y, w, h)
                    });
                    let saved = Offscreen::<GlesTexture>::create_buffer(
                        &mut gpu.renderer,
                        Fourcc::Abgr8888,
                        buf_sz,
                    )
                    .and_then(|mut shot_tex| {
                        let mut target = gpu.renderer.bind(&mut shot_tex)?;
                        {
                            let mut frame =
                                gpu.renderer.render(&mut target, phys, Transform::Normal)?;
                            let _ = frame.clear(clear.into(), &full_dmg);
                            let _ = draw_render_elements(&mut frame, out_scale, &elems, &full_dmg);
                            let _ = frame.finish()?;
                        }
                        let mapping = gpu.renderer.copy_framebuffer(
                            &target,
                            region,
                            Fourcc::Abgr8888,
                        )?;
                        let bytes = gpu.renderer.map_texture(&mapping)?;
                        match rage_ui::save_rgba_png_cropped(
                            Path::new(&pending.req.path),
                            phys.w.max(1) as u32,
                            phys.h.max(1) as u32,
                            bytes,
                            false,
                            phys_crop,
                        ) {
                            Ok(()) => Ok(true),
                            Err(err) => {
                                warn!(path = %pending.req.path, %err, "Failed to save screenshot PNG");
                                Ok(false)
                            }
                        }
                    })
                    .unwrap_or_else(|err| {
                        warn!(?err, "Offscreen DRM screenshot render failed");
                        false
                    });
                    rt.state.finish_screenshot(pending, saved);
                }
            }
            if let Some(cur) = cursor_elem.take() {
                elems.insert(cursor_insert_idx, cur);
            }

            if !surf.vblank_pending {
                let queued = match surf.compositor.render_frame::<_, _>(
                    &mut gpu.renderer,
                    &elems,
                    clear,
                    smithay::backend::drm::compositor::FrameFlags::DEFAULT,
                ) {
                    Ok(res) if !res.is_empty && surf.compositor.queue_frame(()).is_ok() => {
                        surf.vblank_pending = true;
                        true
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
            state.dispatch_pointer_motion(pointer, pos, event.time_msec(), serial);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_pointer_speed_percentage_to_libinput_range() {
        assert!((pointer_speed_to_libinput_accel(0) + 1.0).abs() < 1e-6);
        assert!(pointer_speed_to_libinput_accel(50).abs() < 1e-6);
        assert!((pointer_speed_to_libinput_accel(100) - 1.0).abs() < 1e-6);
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
                        .max_by_key(|m| m.vrefresh())
                        .copied()
                    {
                        if let Err(err) = surf.compositor.use_mode(drm_mode) {
                            warn!(?err, "DRM mode switch failed");
                        } else {
                            let sm_mode = Mode {
                                size: (drm_mode.size().0 as i32, drm_mode.size().1 as i32).into(),
                                refresh: (drm_mode.vrefresh() * 1000) as i32,
                            };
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
    rt.state.shell.mark_backdrop_dirty();
}
