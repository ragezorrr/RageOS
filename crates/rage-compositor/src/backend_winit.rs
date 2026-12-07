use std::time::{Duration, Instant};

use smithay::{
    backend::{
        egl::EGLDevice,
        input::{
            AbsolutePositionEvent, Event, InputEvent, KeyboardKeyEvent, PointerButtonEvent,
            TouchEvent,
        },
        renderer::{
            damage::OutputDamageTracker,
            element::{
                surface::{render_elements_from_surface_tree, WaylandSurfaceRenderElement},
                Kind,
            },
            gles::GlesRenderer,
        },
        winit::{self, WinitEvent},
    },
    desktop::space::space_render_elements,
    input::keyboard::{FilterResult, XkbConfig},
    output::{Mode, Output, PhysicalProperties, Scale, Subpixel},
    reexports::wayland_server::{Display, ListeningSocket},
    render_elements,
    utils::{Scale as UtilsScale, Transform, SERIAL_COUNTER},
    wayland::dmabuf::DmabufFeedbackBuilder,
};
use tracing::info;

use crate::{
    handlers::{classify_shortcut, CompositorShortcut},
    shaders::ShellShaders,
    shell::{ActiveOverlay, ShellRenderElement},
    state::RageState,
};

render_elements! {
    DesktopElements<=GlesRenderer>;
    Shell=ShellRenderElement,
    Window=WaylandSurfaceRenderElement<GlesRenderer>,
    Scene=crate::state::WindowSceneElement,
}

pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut display: Display<RageState> = Display::new()?;
    let dh = display.handle();

    let listener = ListeningSocket::bind_auto("wayland-rage", 0..32)?;
    let socket_name = listener
        .socket_name()
        .and_then(|s| s.to_str())
        .unwrap_or("wayland-rage-0")
        .to_string();
    info!(
        %socket_name,
        shell_bus = rage_proto::dbus::SHELL_SERVICE,
        "Listening on Wayland socket"
    );
    // Set WAYLAND_DISPLAY before RageState::new spawns any background threads.
    std::env::set_var("WAYLAND_DISPLAY", &socket_name);

    let mut state = RageState::new(dh.clone(), "rage-seat-0");

    let (mut backend, mut winit) = winit::init::<GlesRenderer>()?;
    {
        use smithay::backend::renderer::ImportDma;
        let (renderer, _) = backend.bind()?;
        let dmabuf_formats = renderer.dmabuf_formats();
        let feedback = EGLDevice::device_for_display(renderer.egl_context().display())
            .ok()
            .and_then(|d| d.try_get_render_node().ok().flatten())
            .and_then(|node| DmabufFeedbackBuilder::new(node.dev_id(), dmabuf_formats.clone()).build().ok());
        if let Some(fb) = feedback {
            state
                .dmabuf_state
                .create_global_with_default_feedback::<RageState>(&dh, &fb);
        } else {
            state
                .dmabuf_state
                .create_global::<RageState>(&dh, dmabuf_formats);
        }
        let shaders = ShellShaders::compile(renderer)?;
        state.shell.init_shaders(shaders, &state.theme);
    }

    let mut xwayland = if std::env::var_os("RAGE_GREETER").is_some() {
        state.launch_greeter(&socket_name);
        None
    } else {
        crate::xwayland::XWaylandRuntime::spawn(&mut state)
    };

    backend.window().set_cursor_visible(false);
    let initial_size = backend.window_size();
    let mode = Mode {
        size: initial_size,
        refresh: 60_000,
    };
    let output = Output::new(
        "rage-winit-0".to_string(),
        PhysicalProperties {
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make: "RageOS".into(),
            model: "Virtual Output".into(),
        },
    );
    let _global = output.create_global::<RageState>(&dh);
    let init_scale = state.display_scale();
    output.change_current_state(
        Some(mode),
        Some(Transform::Flipped180),
        Some(Scale::Fractional(init_scale)),
        Some((0, 0).into()),
    );
    output.set_preferred(mode);
    state.space.map_output(&output, (0, 0));

    let logical_size = crate::state::scaled_logical_size(initial_size.w, initial_size.h, init_scale);
    state.shell.sync_output(
        &output.name(),
        logical_size,
        init_scale,
        true,
        0,
        None,
        &state.theme,
    );

    let xkb_cfg = XkbConfig {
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

    let mut damage_tracker = OutputDamageTracker::from_output(&output);
    let start_time = Instant::now();
    let mut last_frame = Instant::now() - Duration::from_secs(1);
    let mut force_render = true;
    let mut last_pointer_location = state.pointer_location;
    let sched_mode = rage_sys::scheduler::elevate_compositor_thread();
    info!(sched_mode, "Configured winit compositor main thread scheduling");

    loop {
        state.poll_theme_sync();
        if state.take_display_prefs_dirty() {
            let scale = state.display_scale();
            output.change_current_state(None, None, Some(Scale::Fractional(scale)), None);
            let phys = output.current_mode().map(|m| m.size).unwrap_or(initial_size);
            let logical = crate::state::scaled_logical_size(phys.w, phys.h, scale);
            state.shell.sync_output(
                &output.name(),
                logical,
                scale,
                true,
                0,
                None,
                &state.theme,
            );
            state.sync_fullscreen_windows();
            state.sync_fractional_scales();
            force_render = true;
        }
        let _ = state.take_display_mode_request();
        let animated = state.shell.tick_animations() | state.tick_window_animations();
        if state.session_locked
            && !state.ext_lock_active
            && state.shell.overlay != ActiveOverlay::LockScreen
        {
            state.set_session_locked(false);
        }
        state.poll_wm_watchdog(SERIAL_COUNTER.next_serial());
        let mut had_event = false;

        let status = winit.dispatch_new_events(|event| {
            had_event = true;
            match event {
            WinitEvent::Resized { size, .. } => {
                let new_mode = Mode { size, refresh: 60_000 };
                output.change_current_state(Some(new_mode), None, None, None);
                output.set_preferred(new_mode);
                let scale = output.current_scale().fractional_scale();
                let logical = crate::state::scaled_logical_size(size.w, size.h, scale);
                state.shell.sync_output(
                    &output.name(),
                    logical,
                    scale,
                    true,
                    0,
                    None,
                    &state.theme,
                );
                state.sync_fullscreen_windows();
            }
            WinitEvent::Input(input_event) => match input_event {
                InputEvent::Keyboard { event } => {
                    state.note_user_activity();
                    let serial = SERIAL_COUNTER.next_serial();
                    let time = event.time_msec();
                    let pressed = event.state() == smithay::backend::input::KeyState::Pressed;
                    enum KeyOutcome {
                        Shortcut(CompositorShortcut),
                        OverlayHandled,
                        CommitSwitcher,
                    }
                    let mut chord_cycle_layout = false;
                    let outcome = keyboard.input::<KeyOutcome, _>(
                        &mut state,
                        event.key_code(),
                        event.state(),
                        serial,
                        time,
                        |state, modifiers, handle| {
                            let (is_repeat, trigger_layout) = state.layout_switch.process_key(
                                event.key_code().raw(),
                                pressed,
                                modifiers,
                                handle.modified_sym(),
                                &handle.raw_syms(),
                            );
                            if trigger_layout {
                                chord_cycle_layout = true;
                            }
                            if !pressed
                                && state.shell.overlay == ActiveOverlay::WindowSwitcher
                                && !modifiers.alt
                            {
                                return FilterResult::Intercept(KeyOutcome::CommitSwitcher);
                            }
                            if pressed {
                                if let Some(shortcut) = classify_shortcut(
                                    modifiers,
                                    handle.modified_sym(),
                                    &handle.raw_syms(),
                                ) {
                                    if is_repeat && !crate::handlers::allows_repeat(shortcut) {
                                        return FilterResult::Intercept(KeyOutcome::OverlayHandled);
                                    }
                                    if matches!(shortcut, CompositorShortcut::CycleLayout)
                                        || !state.session_locked
                                    {
                                        return FilterResult::Intercept(KeyOutcome::Shortcut(shortcut));
                                    }
                                }
                            }
                            if pressed
                                && state.shell.handle_overlay_key(
                                    handle.modified_sym(),
                                    handle.modified_sym().key_char(),
                                )
                            {
                                return FilterResult::Intercept(KeyOutcome::OverlayHandled);
                            }
                            FilterResult::Forward
                        },
                    );
                    if let Some(KeyOutcome::Shortcut(act)) = outcome {
                        state.execute_shortcut(act, serial, &socket_name);
                    } else if matches!(outcome, Some(KeyOutcome::CommitSwitcher)) {
                        state.commit_window_switcher(serial);
                    } else if matches!(outcome, Some(KeyOutcome::OverlayHandled)) {
                        let locked = state.shell.overlay == ActiveOverlay::LockScreen;
                        if state.session_locked != locked {
                            state.set_session_locked(locked);
                        }
                        state.flush_polkit_actions(serial);
                        state.flush_shell_dialog_actions(serial);
                        state.flush_screenshot_selection(serial);
                    } else if chord_cycle_layout {
                        state.cycle_keyboard_layout();
                    }
                }
                InputEvent::PointerMotionAbsolute { event } => {
                    state.note_user_activity();
                    let pos = event.position_transformed(state.shell.output_size);
                    let serial = SERIAL_COUNTER.next_serial();
                    state.dispatch_pointer_motion(&pointer, pos, event.time_msec(), serial);
                }
                InputEvent::PointerButton { event } => {
                    state.note_user_activity();
                    let serial = SERIAL_COUNTER.next_serial();
                    state.dispatch_pointer_button(
                        &pointer,
                        event.button_code(),
                        event.state(),
                        event.time_msec(),
                        serial,
                        &socket_name,
                    );
                }
                InputEvent::PointerAxis { event } => {
                    state.dispatch_pointer_axis_event(&pointer, &event);
                }
                InputEvent::TouchDown { event } => {
                    let pos = event.position_transformed(state.shell.output_size);
                    let serial = SERIAL_COUNTER.next_serial();
                    state.dispatch_touch_down(&touch, event.slot(), pos, event.time_msec(), serial);
                }
                InputEvent::TouchMotion { event } => {
                    let pos = event.position_transformed(state.shell.output_size);
                    state.dispatch_touch_motion(&touch, event.slot(), pos, event.time_msec());
                }
                InputEvent::TouchUp { event } => {
                    let serial = SERIAL_COUNTER.next_serial();
                    state.dispatch_touch_up(&touch, event.slot(), event.time_msec(), serial);
                }
                InputEvent::TouchCancel { .. } => {
                    state.dispatch_touch_cancel(&touch);
                }
                InputEvent::TouchFrame { .. } => {
                    state.dispatch_touch_frame(&touch);
                }
                _ => {}
            },
            _ => {}
        }
        });

        if let ::winit::platform::pump_events::PumpStatus::Exit(_) = status {
            return Ok(());
        }
        if state.should_exit {
            return Ok(());
        }

        while let Some(stream) = listener.accept()? {
            display
                .handle()
                .insert_client(stream, RageState::client_state_default())?;
            force_render = true;
        }

        if pointer.is_grabbed() && state.pointer_location != last_pointer_location {
            state.shell.mark_backdrop_dirty();
        }

        display.dispatch_clients(&mut state)?;
        if let Ok((renderer, _)) = backend.bind() {
            state.flush_pending_dmabuf_imports(renderer);
        }
        if let Some(xw) = &mut xwayland {
            xw.dispatch(&mut state);
        }
        // Deliver pending keyboard/pointer events immediately before compositor frame pacing or rendering.
        display.flush_clients()?;
        state.space.refresh();
        state.popups.cleanup();

        let pointer_moved = state.pointer_location != last_pointer_location;
        let cursor_dirty = state.take_cursor_dirty();
        let needs_render = force_render
            || animated
            || state.surface_committed
            || state.shell.needs_redraw()
            || pointer_moved
            || cursor_dirty
            || state.has_pending_screenshot()
            || (had_event && pointer.is_grabbed());

        if needs_render {
            let frame_interval = {
                let mhz = output
                    .current_mode()
                    .map(|m| m.refresh)
                    .unwrap_or(60_000)
                    .clamp(30_000, 1_000_000) as u64;
                Duration::from_nanos(1_000_000_000_000 / mhz)
            };
            let since = last_frame.elapsed();
            if since < frame_interval {
                let rem_ms = (frame_interval - since).as_millis().clamp(1, 16) as i32;
                let mut pfd = libc::pollfd {
                    fd: {
                        use std::os::fd::AsRawFd;
                        display.backend().poll_fd().as_raw_fd()
                    },
                    events: libc::POLLIN,
                    revents: 0,
                };
                unsafe {
                    libc::poll(&mut pfd, 1, rem_ms);
                }
                display.dispatch_clients(&mut state)?;
            }

            let out_phys = backend.window_size();
            let out_scale = output.current_scale().fractional_scale();
            let out_name = output.name();
            let is_locked = state.session_locked || state.shell.overlay == ActiveOverlay::LockScreen;
            let hide_shell = !is_locked && state.has_fullscreen_window_on(&out_name);
            if !hide_shell && !state.ext_lock_active {
                if state.shell.will_update_backdrop_for_output(&out_name) {
                    let renderer = backend.renderer();
                    if let Ok(preview_win_elems) =
                        space_render_elements(renderer, [&state.space], &output, 1.0_f32)
                    {
                        state.shell.prepare_backdrop_for_output(
                            &out_name,
                            renderer,
                            out_phys,
                            out_scale,
                            &preview_win_elems,
                        );
                    } else {
                        state.shell.sync_backdrop_tracking_flags_for_output(&out_name);
                    }
                } else {
                    state.shell.sync_backdrop_tracking_flags_for_output(&out_name);
                }
            }

            let clear_color = state.theme.palette().desktop_fallback_bg.to_array();
            if let Some(pending) = state.take_screenshot_request() {
                let cap = state.capture_scene_screenshot_rgba(
                    backend.renderer(),
                    &output,
                    out_phys,
                    out_scale,
                    clear_color,
                    hide_shell,
                    &pending,
                );
                state.dispatch_screenshot_save(cap, pending);
            }

            {
                let (renderer, mut framebuffer) = backend.bind()?;
                let (mut elements, render_clear): (Vec<DesktopElements>, [f32; 4]) = if state.ext_lock_active {
                    let mut v = Vec::new();
                    if let Some(ls) = state.lock_surfaces.get(&output.name()) {
                        let ls_elems = render_elements_from_surface_tree::<_, WaylandSurfaceRenderElement<GlesRenderer>>(
                            renderer,
                            ls.wl_surface(),
                            (0, 0),
                            UtilsScale::from(out_scale),
                            1.0,
                            Kind::Unspecified,
                        );
                        v.extend(ls_elems.into_iter().map(DesktopElements::Window));
                    }
                    (v, [0.0, 0.0, 0.0, 1.0])
                } else if is_locked {
                    let shell_elems = state.shell.render_elements_for_output(
                        &out_name,
                        renderer,
                        &state.theme,
                        out_scale,
                        false,
                    );
                    let mut v: Vec<DesktopElements> = Vec::with_capacity(shell_elems.len() + 2);
                    v.extend(shell_elems.into_iter().map(DesktopElements::Shell));
                    if let Some(wp) = state.shell.wallpaper_element_for_output(&out_name, renderer) {
                        v.push(DesktopElements::Shell(wp));
                    }
                    (v, clear_color)
                } else {
                    let shell_elems = state.shell.render_elements_for_output(
                        &out_name,
                        renderer,
                        &state.theme,
                        out_scale,
                        hide_shell,
                    );
                    let top_layers = state.build_layer_elements(
                        renderer,
                        &output,
                        out_scale,
                        &[
                            smithay::wayland::shell::wlr_layer::Layer::Overlay,
                            smithay::wayland::shell::wlr_layer::Layer::Top,
                        ],
                    );
                    let win_scene = state.build_window_scene_elements(
                        renderer,
                        &output,
                        out_scale,
                        hide_shell,
                    );
                    let bottom_layers = state.build_layer_elements(
                        renderer,
                        &output,
                        out_scale,
                        &[
                            smithay::wayland::shell::wlr_layer::Layer::Bottom,
                            smithay::wayland::shell::wlr_layer::Layer::Background,
                        ],
                    );
                    let mut v: Vec<DesktopElements> = Vec::with_capacity(
                        shell_elems.len() + top_layers.len() + win_scene.len() + bottom_layers.len() + 3,
                    );
                    if let Some(nc) = state.shell.night_color_element_for_output(&out_name) {
                        v.push(DesktopElements::Shell(nc));
                    }
                    v.extend(shell_elems.into_iter().map(DesktopElements::Shell));
                    v.extend(top_layers.into_iter().map(DesktopElements::Window));
                    v.extend(win_scene.into_iter().map(DesktopElements::Scene));
                    v.extend(bottom_layers.into_iter().map(DesktopElements::Window));
                    if let Some(wp) = state.shell.wallpaper_element_for_output(&out_name, renderer) {
                        v.push(DesktopElements::Shell(wp));
                    }
                    (v, clear_color)
                };

                if !state.ext_lock_active {
                    if let Some(cur) = state.shell.cursor_element(
                        renderer,
                        state.pointer_location,
                        &state.theme,
                        &state.cursor_status,
                        hide_shell,
                        out_scale,
                    ) {
                        elements.insert(0, DesktopElements::Shell(cur));
                    }
                }

                damage_tracker.render_output(
                    renderer,
                    &mut framebuffer,
                    0,
                    &elements,
                    render_clear,
                )?;
                drop(framebuffer);
                state.flush_capture_requests(
                    renderer,
                    &output,
                    out_phys,
                    out_scale,
                    render_clear,
                    &elements,
                    is_locked,
                );
            }

            if is_locked {
                state.ack_sleep_lock_if_pending();
            }
            let elapsed_ms = start_time.elapsed().as_millis() as u32;
            state.send_frame_callbacks(&output, elapsed_ms);
            state.surface_committed = false;
            last_pointer_location = state.pointer_location;
            display.flush_clients()?;
            backend.submit(None)?;
            last_frame = Instant::now();
            force_render = false;
        } else {
            let _ = display.flush_clients();
            let mut pfd = libc::pollfd {
                fd: {
                    use std::os::fd::AsRawFd;
                    display.backend().poll_fd().as_raw_fd()
                },
                events: libc::POLLIN,
                revents: 0,
            };
            unsafe {
                libc::poll(&mut pfd, 1, 8);
            }
        }
    }
}
