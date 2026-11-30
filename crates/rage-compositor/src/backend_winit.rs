use std::time::{Duration, Instant};

use smithay::{
    backend::{
        egl::EGLDevice,
        input::{
            AbsolutePositionEvent, Event, InputEvent, KeyboardKeyEvent, PointerButtonEvent,
        },
        renderer::{
            damage::OutputDamageTracker,
            element::surface::WaylandSurfaceRenderElement,
            gles::{GlesRenderer, GlesTexture},
            utils::draw_render_elements,
            Bind, ExportMem, Frame, Offscreen, Renderer,
        },
        winit::{self, WinitEvent},
    },
    desktop::space::{space_render_elements, SpaceRenderElements},
    input::keyboard::{FilterResult, XkbConfig},
    output::{Mode, Output, PhysicalProperties, Scale, Subpixel},
    reexports::wayland_server::{Display, ListeningSocket},
    render_elements,
    utils::{Buffer as BufferCoord, Rectangle, Size, Transform, SERIAL_COUNTER},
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
    Space=SpaceRenderElements<GlesRenderer, WaylandSurfaceRenderElement<GlesRenderer>>,
}

pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut display: Display<RageState> = Display::new()?;
    let dh = display.handle();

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
    std::env::set_var("WAYLAND_DISPLAY", &socket_name);
    let mut xwayland = if std::env::var_os("RAGE_GREETER").is_some() {
        state.launch_greeter(&socket_name);
        None
    } else {
        crate::xwayland::XWaylandRuntime::spawn(&mut state)
    };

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
    output.change_current_state(Some(mode), Some(Transform::Flipped180), None, Some((0, 0).into()));
    output.set_preferred(mode);
    state.space.map_output(&output, (0, 0));

    let logical_size: Size<i32, _> = (initial_size.w, initial_size.h).into();
    state.shell.sync_theme_and_size(&state.theme, logical_size);

    let xkb_cfg = XkbConfig {
        layout: "us,ru",
        ..Default::default()
    };
    let keyboard = state
        .seat
        .add_keyboard(xkb_cfg, 200, 25)
        .or_else(|_| state.seat.add_keyboard(Default::default(), 200, 25))?;
    let pointer = state.seat.add_pointer();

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
            state.shell.sync_theme_and_size(&state.theme, logical);
            force_render = true;
        }
        let _ = state.take_display_mode_request();
        let animated = state.shell.tick_animations() | state.tick_window_animations();
        if state.session_locked && state.shell.overlay != ActiveOverlay::LockScreen {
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
                state.shell.sync_theme_and_size(&state.theme, logical);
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
                    let outcome = keyboard.input::<KeyOutcome, _>(
                        &mut state,
                        event.key_code(),
                        event.state(),
                        serial,
                        time,
                        |state, modifiers, handle| {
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
                        state.flush_screenshot_selection(serial);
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
            let since = last_frame.elapsed();
            if since < Duration::from_millis(16) {
                std::thread::sleep(Duration::from_millis(16) - since);
            }

            let out_phys = backend.window_size();
            let out_scale = output.current_scale().fractional_scale();
            let hide_shell = state.has_fullscreen_window();
            let cached_wins = {
                let renderer = backend.renderer();
                let preview_win_elems =
                    space_render_elements(renderer, [&state.space], &output, out_scale as f32)
                        .ok();
                if !hide_shell {
                    if let Some(elems_ref) = preview_win_elems.as_deref() {
                        state
                            .shell
                            .prepare_backdrop(renderer, out_phys, elems_ref);
                    }
                }
                preview_win_elems
            };

            let clear_color = state.theme.palette().desktop_fallback_bg.to_array();
            if let Some(pending) = state.take_screenshot_request() {
                // Render screenshot via offscreen GlesTexture so wl_egl_window never loses its surface mid-frame.
                let renderer = backend.renderer();
                let shell_elems = if hide_shell {
                    Vec::new()
                } else {
                    state.shell.render_elements(renderer, &state.theme)
                };
                let win_elems = if let Some(w) = cached_wins.as_ref() {
                    let _ = w;
                    space_render_elements(renderer, [&state.space], &output, out_scale as f32)?
                } else {
                    space_render_elements(renderer, [&state.space], &output, out_scale as f32)?
                };
                let win_shadows = if hide_shell {
                    Vec::new()
                } else {
                    state.shell.window_shadow_elements(&state.space, &state.theme)
                };
                let mut elems: Vec<DesktopElements> =
                    Vec::with_capacity(shell_elems.len() + win_elems.len() + win_shadows.len() + 3);
                if let Some(nc) = state.shell.night_color_element() {
                    elems.push(DesktopElements::Shell(nc));
                }
                if pending.req.include_pointer {
                    if let Some(cur) = state.shell.cursor_element(
                        renderer,
                        state.pointer_location,
                        &state.theme,
                        &state.cursor_status,
                        hide_shell,
                        out_scale,
                    ) {
                        elems.push(DesktopElements::Shell(cur));
                    }
                }
                elems.extend(shell_elems.into_iter().map(DesktopElements::Shell));
                elems.extend(win_elems.into_iter().map(DesktopElements::Space));
                elems.extend(
                    win_shadows
                        .into_iter()
                        .map(|s| DesktopElements::Shell(ShellRenderElement::Glass(s))),
                );
                if let Some(wp) = state.shell.wallpaper_element(renderer) {
                    elems.push(DesktopElements::Shell(wp));
                }

                let buf_sz: Size<i32, BufferCoord> =
                    Size::from((out_phys.w.max(1), out_phys.h.max(1)));
                let full_dmg = [Rectangle::from_size(out_phys)];
                let region = Rectangle::from_size(buf_sz);
                let phys_crop = pending.req.crop.map(|r| {
                    let max_w = out_phys.w.max(1) as u32;
                    let max_h = out_phys.h.max(1) as u32;
                    let x = ((r.x as f64 * out_scale).round().max(0.0) as u32)
                        .min(max_w.saturating_sub(1));
                    let y = ((r.y as f64 * out_scale).round().max(0.0) as u32)
                        .min(max_h.saturating_sub(1));
                    let w = ((r.w as f64 * out_scale).round().max(1.0) as u32).min(max_w - x);
                    let h = ((r.h as f64 * out_scale).round().max(1.0) as u32).min(max_h - y);
                    (x, y, w, h)
                });
                let saved = Offscreen::<GlesTexture>::create_buffer(
                    renderer,
                    smithay::backend::allocator::Fourcc::Abgr8888,
                    buf_sz,
                )
                .and_then(|mut shot_tex| {
                    let mut target = renderer.bind(&mut shot_tex)?;
                    {
                        let mut frame = renderer.render(&mut target, out_phys, Transform::Normal)?;
                        let _ = frame.clear(clear_color.into(), &full_dmg);
                        let _ = draw_render_elements(&mut frame, out_scale, &elems, &full_dmg);
                        let _ = frame.finish()?;
                    }
                    let mapping = renderer.copy_framebuffer(
                        &target,
                        region,
                        smithay::backend::allocator::Fourcc::Abgr8888,
                    )?;
                    let bytes = renderer.map_texture(&mapping)?;
                    match rage_ui::save_rgba_png_cropped(
                        std::path::Path::new(&pending.req.path),
                        out_phys.w.max(1) as u32,
                        out_phys.h.max(1) as u32,
                        bytes,
                        false,
                        phys_crop,
                    ) {
                        Ok(()) => Ok(true),
                        Err(err) => {
                            tracing::warn!(path = %pending.req.path, %err, "Failed to save screenshot PNG");
                            Ok(false)
                        }
                    }
                })
                .unwrap_or_else(|err| {
                    tracing::warn!(?err, "Offscreen winit screenshot render failed");
                    false
                });
                state.finish_screenshot(pending, saved);
            }

            {
                let (renderer, mut framebuffer) = backend.bind()?;
                let shell_elems = if hide_shell {
                    Vec::new()
                } else {
                    state.shell.render_elements(renderer, &state.theme)
                };
                let win_elems = match cached_wins {
                    Some(w) => w,
                    None => space_render_elements(renderer, [&state.space], &output, out_scale as f32)?,
                };
                let win_shadows = if hide_shell {
                    Vec::new()
                } else {
                    state.shell.window_shadow_elements(&state.space, &state.theme)
                };

                let mut elements: Vec<DesktopElements> =
                    Vec::with_capacity(shell_elems.len() + win_elems.len() + win_shadows.len() + 2);
                if let Some(nc) = state.shell.night_color_element() {
                    elements.push(DesktopElements::Shell(nc));
                }
                elements.extend(shell_elems.into_iter().map(DesktopElements::Shell));
                elements.extend(win_elems.into_iter().map(DesktopElements::Space));
                elements.extend(
                    win_shadows
                        .into_iter()
                        .map(|s| DesktopElements::Shell(ShellRenderElement::Glass(s))),
                );
                if let Some(wp) = state.shell.wallpaper_element(renderer) {
                    elements.push(DesktopElements::Shell(wp));
                }

                damage_tracker.render_output(
                    renderer,
                    &mut framebuffer,
                    0,
                    &elements,
                    clear_color,
                )?;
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
            std::thread::sleep(Duration::from_millis(8));
        }
    }
}
