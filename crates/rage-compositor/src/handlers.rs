use std::{
    os::fd::FromRawFd,
    os::unix::io::OwnedFd,
    time::{Duration, Instant},
};

use smithay::{
    backend::input::{Axis, AxisSource, ButtonState, InputBackend, PointerAxisEvent},
    backend::renderer::{element::RenderElementStates, utils::on_commit_buffer_handler},
    delegate_compositor, delegate_cursor_shape, delegate_data_control, delegate_data_device,
    delegate_drm_syncobj, delegate_fractional_scale, delegate_idle_inhibit, delegate_layer_shell,
    delegate_output, delegate_pointer_constraints, delegate_presentation,
    delegate_primary_selection, delegate_relative_pointer, delegate_seat, delegate_session_lock,
    delegate_shm, delegate_viewporter, delegate_xdg_activation, delegate_xdg_decoration,
    delegate_xdg_shell,
    desktop::{
        find_popup_root_surface, layer_map_for_output,
        utils::{surface_presentation_feedback_flags_from_states, OutputPresentationFeedback},
        LayerSurface, PopupKind, PopupUngrabStrategy, Window, WindowSurfaceType,
    },
    input::{
        keyboard::{keysyms, Keysym, ModifiersState},
        pointer::{
            AxisFrame, ButtonEvent, CursorImageStatus, Focus, GrabStartData, MotionEvent,
            PointerHandle, RelativeMotionEvent,
        },
        Seat, SeatHandler, SeatState,
    },
    output::Output,
    reexports::wayland_server::{
        protocol::{
            wl_buffer, wl_data_device_manager::DndAction, wl_output::WlOutput, wl_seat,
            wl_surface::WlSurface,
        },
        Client, Resource,
    },
    utils::{Logical, Point, Rectangle, Serial, Size},
    wayland::{
        buffer::BufferHandler,
        compositor::{
            add_blocker, add_pre_commit_hook, with_states, with_surface_tree_downward,
            CompositorClientState, CompositorHandler, CompositorState, TraversalAction,
        },
        drm_syncobj::{DrmSyncobjCachedState, DrmSyncobjHandler, DrmSyncobjState},
        fractional_scale::{self, FractionalScaleHandler},
        idle_inhibit::IdleInhibitHandler,
        output::OutputHandler,
        pointer_constraints::{
            with_pointer_constraint, PointerConstraint, PointerConstraintsHandler,
        },
        seat::WaylandFocus,
        selection::{
            data_device::{
                request_data_device_client_selection, set_data_device_selection, start_dnd,
                ClientDndGrabHandler, DataDeviceHandler, DataDeviceState, ServerDndGrabHandler,
                SourceMetadata,
            },
            primary_selection::{PrimarySelectionHandler, PrimarySelectionState},
            wlr_data_control::{DataControlHandler, DataControlState},
            SelectionHandler, SelectionSource, SelectionTarget,
        },
        session_lock::{LockSurface, SessionLockHandler, SessionLockManagerState, SessionLocker},
        shell::{
            wlr_layer::{KeyboardInteractivity, Layer, WlrLayerShellHandler, WlrLayerShellState},
            xdg::{
                decoration::XdgDecorationHandler, PopupSurface, PositionerState, ShellClient,
                ToplevelSurface, XdgShellHandler, XdgShellState, XdgToplevelSurfaceData,
            },
        },
        shm::{ShmHandler, ShmState},
        xdg_activation::{
            XdgActivationHandler, XdgActivationState, XdgActivationToken, XdgActivationTokenData,
        },
    },
};
use wayland_protocols::xdg::{
    decoration::zv1::server::zxdg_toplevel_decoration_v1, shell::server::xdg_toplevel,
};

use crate::{
    grabs::{MoveSurfaceGrab, ResizeSurfaceGrab},
    shell::ActiveOverlay,
    state::{ClientState, RageState},
    wm_ui::{HotCorner, NotRespondingState, OverviewCard, SwitcherEntry},
};

const WORKSPACE_COUNT: usize = 4;

impl BufferHandler for RageState {
    fn buffer_destroyed(&mut self, _buffer: &wl_buffer::WlBuffer) {}
}

impl CompositorHandler for RageState {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor_state
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        if let Some(cs) = client.get_data::<ClientState>() {
            return &cs.compositor_state;
        }
        if let Some(xs) = client.get_data::<smithay::xwayland::XWaylandClientData>() {
            return &xs.compositor_state;
        }
        tracing::error!("Wayland client missing ClientState/XWaylandClientData; using fallback");
        static FALLBACK_CLIENT_STATE: std::sync::OnceLock<CompositorClientState> =
            std::sync::OnceLock::new();
        FALLBACK_CLIENT_STATE.get_or_init(CompositorClientState::default)
    }

    fn new_surface(&mut self, surface: &WlSurface) {
        add_pre_commit_hook::<Self, _>(surface, |state, _dh, surface| {
            let acquire_point = with_states(surface, |states| {
                states
                    .cached_state
                    .get::<DrmSyncobjCachedState>()
                    .pending()
                    .acquire_point
                    .clone()
            });
            if let Some(point) = acquire_point {
                if let Ok((blocker, source)) = point.generate_blocker() {
                    add_blocker(surface, blocker);
                    state.pending_syncobj_sources.push((surface.clone(), source));
                }
            }
        });
    }

    fn commit(&mut self, surface: &WlSurface) {
        on_commit_buffer_handler::<Self>(surface);
        self.popups.commit(surface);
        self.surface_committed = true;

        if matches!(&self.cursor_status, CursorImageStatus::Surface(cs) if cs == surface) {
            self.cursor_dirty = true;
            return;
        }

        let mut hit_layer_surface = false;
        for out in self.space.outputs() {
            let mut map = layer_map_for_output(out);
            if let Some(layer) = map
                .layer_for_surface(surface, WindowSurfaceType::TOPLEVEL)
                .cloned()
            {
                let needs_init = layer
                    .layer_surface()
                    .with_pending_state(|s| s.size.is_none());
                let arranged = map.arrange();
                if needs_init || arranged {
                    layer.layer_surface().send_configure();
                }
                hit_layer_surface = true;
                break;
            }
        }
        if hit_layer_surface {
            self.sync_layer_keyboard_focus(smithay::utils::SERIAL_COUNTER.next_serial());
            self.shell.mark_backdrop_dirty();
            return;
        }

        let panels_hidden = self.has_fullscreen_window();
        let direct_window = self
            .space
            .elements()
            .find(|w| w.wl_surface().is_some_and(|s| s.as_ref() == surface))
            .cloned();
        let owning_window = direct_window.clone().or_else(|| {
            let mut root = surface.clone();
            while let Some(parent) = smithay::wayland::compositor::get_parent(&root) {
                root = parent;
            }
            if root != *surface {
                self.space
                    .elements()
                    .find(|w| w.wl_surface().is_some_and(|s| s.as_ref() == &root))
                    .cloned()
            } else {
                None
            }
        });

        if let Some(window) = owning_window {
            window.on_commit();
            if direct_window.is_some() {
                self.sync_shell_window_on_commit(&window);
                let pref_scale = self.surface_preferred_scale(surface);
                self.apply_scale_to_surface_tree(surface, pref_scale);
                let has_buffer = smithay::backend::renderer::utils::with_renderer_surface_state(
                    surface,
                    |rs| rs.buffer().is_some(),
                )
                .unwrap_or(false)
                    || window.geometry().size.w > 0;
                if has_buffer {
                    if let Some(key) = window_key(&window) {
                        if self.pending_initial_placement.remove(&key) {
                            let is_fs = self
                                .fullscreen_windows
                                .values()
                                .any(|(w, _, _)| w == &window);
                            if self.window_is_maximized(&window) {
                                self.fit_maximized_window(&window);
                            } else if !is_fs {
                                let target_out = self
                                    .output_for_window(&window)
                                    .or_else(|| self.output_at_point(self.pointer_location))
                                    .or_else(|| self.primary_output());
                                let work = target_out
                                    .as_ref()
                                    .map(|o| self.work_area_for_output(o))
                                    .unwrap_or_else(|| self.work_area());
                                let tb_h = self.ssd_top_inset(&window);
                                let avail: Size<i32, Logical> =
                                    (work.size.w, (work.size.h - tb_h).max(160)).into();
                                let cur_sz = window.geometry().size;
                                let mut eff_sz = cur_sz;
                                let (min_sz, _) = self.window_size_limits(&window);
                                if !self.window_is_fixed_size(&window)
                                    && (cur_sz.w > avail.w || cur_sz.h > avail.h)
                                {
                                    let min_w = if min_sz.w > 0 { min_sz.w.min(avail.w) } else { 240 };
                                    let min_h = if min_sz.h > 0 { min_sz.h.min(avail.h) } else { 180 };
                                    let clamped = Size::from((
                                        cur_sz.w.min(avail.w).max(min_w),
                                        cur_sz.h.min(avail.h).max(min_h),
                                    ));
                                    if let Some(tl) = window.toplevel() {
                                        tl.with_pending_state(|s| {
                                            s.bounds = Some(avail);
                                            s.size = Some(clamped);
                                        });
                                        tl.send_configure();
                                    }
                                    eff_sz = clamped;
                                }
                                let parent_geo = window
                                    .toplevel()
                                    .and_then(|tl| tl.parent())
                                    .and_then(|p_surf| {
                                        self.space
                                            .elements()
                                            .find(|w| {
                                                w.wl_surface().is_some_and(|s| s.as_ref() == &p_surf)
                                            })
                                            .and_then(|w| self.space.element_geometry(w))
                                    });
                                let existing_locs: Vec<Point<i32, Logical>> = self
                                    .space
                                    .elements()
                                    .filter(|w| *w != &window)
                                    .filter(|w| {
                                        target_out.as_ref().is_none_or(|to| {
                                            self.output_for_window(w)
                                                .is_none_or(|wo| wo.name() == to.name())
                                        })
                                    })
                                    .filter_map(|w| self.space.element_location(w))
                                    .collect();
                                let placed = compute_smart_window_placement(
                                    work,
                                    tb_h,
                                    eff_sz,
                                    parent_geo,
                                    &existing_locs,
                                );
                                self.space.map_element(window.clone(), placed, false);
                                for anim in &mut self.window_open_anims {
                                    if anim.window == window {
                                        anim.target = placed;
                                    }
                                }
                            }
                        }
                    }
                    let now = Instant::now();
                    for anim in &mut self.window_open_anims {
                        if anim.window == window && anim.started.is_none() {
                            anim.started = Some(now);
                        }
                    }
                }
            }
            if !panels_hidden {
                if self
                    .space
                    .element_geometry(&window)
                    .is_some_and(|g| self.shell.rect_overlaps_frosted_panels(g, false))
                {
                    self.shell.mark_backdrop_content_dirty();
                } else {
                    self.shell.mark_backdrop_stale();
                }
            }
        } else if !panels_hidden {
            if let Some(popup) = self.popups.find_popup(surface) {
                let overlaps_panels = find_popup_root_surface(&popup)
                    .ok()
                    .and_then(|root| {
                        let win_loc = self
                            .space
                            .elements()
                            .find(|w| w.wl_surface().is_some_and(|s| s.as_ref() == &root))
                            .and_then(|w| self.space.element_location(w))?;
                        let (_, rel_loc) =
                            smithay::desktop::PopupManager::popups_for_surface(&root)
                                .find(|(p, _)| p.wl_surface() == surface)?;
                        let rect = Rectangle::new(win_loc + rel_loc, popup.geometry().size);
                        Some(self.shell.rect_overlaps_frosted_panels(rect, false))
                    })
                    .unwrap_or(true);
                if overlaps_panels {
                    self.shell.mark_backdrop_content_dirty();
                } else {
                    self.shell.mark_backdrop_stale();
                }
            } else {
                self.shell.mark_backdrop_stale();
            }
        }
    }
}

fn compute_popup_constraint_rect(
    win_loc: Point<i32, Logical>,
    output_size: Size<i32, Logical>,
    topbar_h: i32,
    dock_y: i32,
    panels_hidden: bool,
    dock_hidden: bool,
) -> Rectangle<i32, Logical> {
    let top_limit = if panels_hidden { 0 } else { topbar_h.max(0) };
    let out_w = output_size.w.max(320);
    let out_h = output_size.h.max(top_limit + 124);
    let bottom_limit = if panels_hidden || dock_hidden {
        out_h - 4
    } else {
        (dock_y - 4).clamp(top_limit + 120, out_h - 4)
    };
    Rectangle::new(
        (-win_loc.x, top_limit - win_loc.y).into(),
        (out_w, (bottom_limit - top_limit).max(120)).into(),
    )
}

fn constrain_popup_geometry(
    positioner: &PositionerState,
    target: Rectangle<i32, Logical>,
) -> Rectangle<i32, Logical> {
    let mut geo = positioner.get_unconstrained_geometry(target);
    if geo.size.w <= target.size.w {
        let min_x = target.loc.x;
        let max_x = target.loc.x + target.size.w - geo.size.w;
        geo.loc.x = geo.loc.x.clamp(min_x, max_x.max(min_x));
    }
    if geo.size.h <= target.size.h {
        let min_y = target.loc.y;
        let max_y = target.loc.y + target.size.h - geo.size.h;
        geo.loc.y = geo.loc.y.clamp(min_y, max_y.max(min_y));
    }
    geo
}

impl RageState {
    fn popup_constraint_rect(&self, popup_kind: &PopupKind) -> Rectangle<i32, Logical> {
        let root_win = find_popup_root_surface(popup_kind).ok().and_then(|root| {
            self.space
                .elements()
                .find(|w| w.wl_surface().is_some_and(|s| s.as_ref() == &root))
                .cloned()
        });
        let target_out = root_win
            .as_ref()
            .and_then(|w| self.output_for_window(w))
            .or_else(|| self.primary_output());
        let out_geo = target_out
            .as_ref()
            .and_then(|o| self.space.output_geometry(o))
            .unwrap_or_else(|| Rectangle::from_size(self.shell.output_size));
        let win_loc = root_win
            .as_ref()
            .and_then(|w| self.space.element_location(w))
            .unwrap_or(out_geo.loc);
        let rel_win_loc = Point::from((win_loc.x - out_geo.loc.x, win_loc.y - out_geo.loc.y));
        let out_name = target_out
            .as_ref()
            .map(|o| o.name())
            .unwrap_or_else(|| "default".to_string());
        let dock_y = if self.shell.active_output.is_empty() || out_name == self.shell.active_output {
            self.shell.layout.dock.loc.y
        } else {
            out_geo.size.h
        };
        let dock_hidden = self.shell.dock_is_hidden()
            || (!self.shell.active_output.is_empty() && out_name != self.shell.active_output);
        compute_popup_constraint_rect(
            rel_win_loc,
            out_geo.size,
            self.shell.layout.topbar.size.h,
            dock_y,
            self.has_fullscreen_window_on(&out_name),
            dock_hidden,
        )
    }
}

impl XdgShellHandler for RageState {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg_shell_state
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        let window = Window::new_wayland_window(surface.clone());
        let target_out = self
            .output_at_point(self.pointer_location)
            .or_else(|| self.primary_output());
        let out_geo = target_out
            .as_ref()
            .and_then(|o| self.space.output_geometry(o))
            .unwrap_or_else(|| Rectangle::from_size(self.shell.output_size));
        let out_name = target_out
            .as_ref()
            .map(|o| o.name())
            .unwrap_or_else(|| "default".to_string());
        if self.greeter_mode {
            let out_sz = out_geo.size;
            self.window_open_anims.clear();
            self.space.map_element(window.clone(), out_geo.loc, false);
            self.fullscreen_windows
                .insert(out_name, (window.clone(), out_geo.loc, out_sz));
            surface.with_pending_state(|state| {
                state.states.set(xdg_toplevel::State::Fullscreen);
                state.size = Some(out_sz);
            });
            self.activate_window(&window, smithay::utils::SERIAL_COUNTER.next_serial());
            self.sync_shell_windows();
            return;
        }
        let work = target_out
            .as_ref()
            .map(|o| self.work_area_for_output(o))
            .unwrap_or_else(|| self.work_area());
        let avail_bounds = Size::from((
            work.size.w,
            (work.size.h - crate::ssd::SSD_TITLEBAR_H).max(200),
        ));
        surface.with_pending_state(|state| {
            if state.bounds.is_none() {
                state.bounds = Some(avail_bounds);
            }
        });
        let idx = self.space.elements().count() as i32;
        let top_offset = work.loc.y + crate::ssd::SSD_TITLEBAR_H + 24 + (idx % 6) * 26;
        let left_offset = work.loc.x + 48 + (idx % 6) * 28;
        let target: Point<i32, Logical> = (left_offset, top_offset).into();
        self.space.map_element(window.clone(), target, false);
        if let Some(key) = window_key(&window) {
            self.window_workspaces.insert(key, self.active_workspace);
            self.pending_initial_placement.insert(key);
        }
        self.show_desktop_saved.clear();
        self.queue_window_open_anim(&window, target);

        if !self.session_locked
            && !matches!(
                self.shell.overlay,
                ActiveOverlay::Launcher
                    | ActiveOverlay::PolkitAuth
                    | ActiveOverlay::ConfirmDialog
                    | ActiveOverlay::WifiPassword
                    | ActiveOverlay::PowerSplash
                    | ActiveOverlay::LockScreen
                    | ActiveOverlay::ScreenshotSelect
            )
        {
            self.activate_window(&window, smithay::utils::SERIAL_COUNTER.next_serial());
        } else {
            surface.send_configure();
        }
        self.sync_shell_windows();
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        let sid = crate::state::surface_window_id(surface.wl_surface());
        self.ssd_wayland_windows.remove(&sid);
        self.pending_initial_placement.remove(&sid);
        self.pre_maximize_geom.remove(&sid);
        self.pre_minimize_loc.remove(&sid);
        self.window_workspaces.remove(&sid);
        for vec in self.workspace_hidden.values_mut() {
            vec.retain(|(w, _)| !w.toplevel().is_some_and(|t| t == &surface));
        }
        self.show_desktop_saved
            .retain(|(w, _)| !w.toplevel().is_some_and(|t| t == &surface));
        self.pending_pings.retain(|(_, k, _, _, _)| *k != sid);
        self.shell.dismiss_not_responding_for(sid);
        let found = self
            .space
            .elements()
            .find(|w| w.toplevel().is_some_and(|t| t == &surface))
            .cloned();
        let before_min = self.minimized_windows.len();
        self.minimized_windows
            .retain(|w| !w.toplevel().is_some_and(|t| t == &surface));
        self.window_open_anims
            .retain(|a| !a.window.toplevel().is_some_and(|t| t == &surface));
        self.minimize_anims
            .retain(|a| !a.window.toplevel().is_some_and(|t| t == &surface));
        self.geom_anims
            .retain(|a| !a.window.toplevel().is_some_and(|t| t == &surface));
        if let Some(snap_key) = found.as_ref().and_then(crate::shell::shadow_window_key) {
            self.queue_window_close_by_shadow_key(snap_key);
        }
        self.fullscreen_windows
            .retain(|_, (w, _, _)| !w.toplevel().is_some_and(|t| t == &surface));
        if let Some(window) = found {
            self.space.unmap_elem(&window);
            self.focus_top_window(smithay::utils::SERIAL_COUNTER.next_serial());
            self.sync_shell_windows();
        } else if self.minimized_windows.len() != before_min {
            self.sync_shell_windows();
        }
        if self.shell.overlay == ActiveOverlay::Overview {
            let cards = self.build_overview_cards();
            let counts = self.workspace_window_counts();
            self.shell.refresh_overview(self.active_workspace, counts, cards);
        }
    }

    fn client_pong(&mut self, client: ShellClient) {
        let mut recovered_keys = Vec::new();
        self.pending_pings.retain(|(c, key, _, _, _)| {
            if c == &client {
                recovered_keys.push(*key);
                false
            } else {
                true
            }
        });
        for key in recovered_keys {
            self.shell.dismiss_not_responding_for(key);
        }
    }

    fn new_popup(&mut self, surface: PopupSurface, positioner: PositionerState) {
        let popup_kind = PopupKind::Xdg(surface.clone());
        let target = self.popup_constraint_rect(&popup_kind);
        surface.with_pending_state(|state| {
            state.geometry = constrain_popup_geometry(&positioner, target);
            state.positioner = positioner;
        });
        if let Err(err) = self.popups.track_popup(popup_kind) {
            tracing::warn!(?err, "Failed to track XDG popup");
        }
        if let Err(err) = surface.send_configure() {
            tracing::debug!(?err, "Popup initial configure failed");
        }
    }

    fn grab(&mut self, surface: PopupSurface, seat: wl_seat::WlSeat, serial: Serial) {
        let Some(seat) = Seat::from_resource(&seat) else {
            return;
        };
        let popup = PopupKind::Xdg(surface);
        let Ok(root) = find_popup_root_surface(&popup) else {
            return;
        };
        let Ok(mut grab) = self.popups.grab_popup(root, popup, &seat, serial) else {
            return;
        };
        let prev_serial = grab.previous_serial().unwrap_or(serial);
        if let Some(keyboard) = seat.get_keyboard() {
            if keyboard.is_grabbed()
                && !(keyboard.has_grab(serial) || keyboard.has_grab(prev_serial))
            {
                grab.ungrab(PopupUngrabStrategy::All);
                return;
            }
        }
        if let Some(pointer) = seat.get_pointer() {
            if pointer.is_grabbed()
                && !(pointer.has_grab(serial) || pointer.has_grab(prev_serial))
            {
                grab.ungrab(PopupUngrabStrategy::All);
                return;
            }
        }
        if let Some(keyboard) = seat.get_keyboard() {
            keyboard.set_focus(self, grab.current_grab(), serial);
            keyboard.set_grab(
                self,
                smithay::desktop::PopupKeyboardGrab::new(&grab),
                serial,
            );
        }
        if let Some(pointer) = seat.get_pointer() {
            pointer.set_grab(
                self,
                smithay::desktop::PopupPointerGrab::new(&grab),
                serial,
                Focus::Keep,
            );
        }
    }

    fn reposition_request(
        &mut self,
        surface: PopupSurface,
        positioner: PositionerState,
        token: u32,
    ) {
        let popup_kind = PopupKind::Xdg(surface.clone());
        let target = self.popup_constraint_rect(&popup_kind);
        surface.with_pending_state(|state| {
            state.geometry = constrain_popup_geometry(&positioner, target);
            state.positioner = positioner;
        });
        surface.send_repositioned(token);
    }

    fn move_request(&mut self, surface: ToplevelSurface, seat: wl_seat::WlSeat, serial: Serial) {
        let Some(seat) = Seat::from_resource(&seat) else {
            return;
        };
        let Some(pointer) = seat.get_pointer() else {
            return;
        };
        if !pointer.has_grab(serial) {
            return;
        }
        let Some(window) = self
            .space
            .elements()
            .find(|w| w.toplevel().is_some_and(|t| t == &surface))
            .cloned()
        else {
            return;
        };
        if let Some(key) = window_key(&window) {
            self.pending_initial_placement.remove(&key);
        }
        let initial_window_loc = self.space.element_location(&window).unwrap_or_default();
        let start_data = pointer.grab_start_data().unwrap_or(GrabStartData {
            focus: None,
            button: 0x110,
            location: self.pointer_location,
        });
        let grab = MoveSurfaceGrab::new(start_data, window, initial_window_loc);
        pointer.set_grab(self, grab, serial, smithay::input::pointer::Focus::Clear);
    }

    fn resize_request(
        &mut self,
        surface: ToplevelSurface,
        seat: wl_seat::WlSeat,
        serial: Serial,
        edges: xdg_toplevel::ResizeEdge,
    ) {
        let Some(seat) = Seat::from_resource(&seat) else {
            return;
        };
        let Some(pointer) = seat.get_pointer() else {
            return;
        };
        if !pointer.has_grab(serial) {
            return;
        }
        let Some(window) = self
            .space
            .elements()
            .find(|w| w.toplevel().is_some_and(|t| t == &surface))
            .cloned()
        else {
            return;
        };
        let initial_window_size = window.geometry().size;
        let initial_window_loc = self.space.element_location(&window).unwrap_or_default();
        let start_data = pointer.grab_start_data().unwrap_or(GrabStartData {
            focus: None,
            button: 0x110,
            location: self.pointer_location,
        });
        let grab = ResizeSurfaceGrab::new(
            start_data,
            window,
            edges,
            initial_window_loc,
            initial_window_size,
        );
        pointer.set_grab(self, grab, serial, smithay::input::pointer::Focus::Clear);
    }

    fn maximize_request(&mut self, surface: ToplevelSurface) {
        let sid = crate::state::surface_window_id(surface.wl_surface());
        self.pending_initial_placement.remove(&sid);
        let found = self
            .space
            .elements()
            .find(|w| w.toplevel().is_some_and(|t| t == &surface))
            .cloned();
        if found.as_ref().is_some_and(|w| self.window_is_fixed_size(w)) {
            surface.send_configure();
            return;
        }
        let work = found
            .as_ref()
            .and_then(|w| self.output_for_window(w))
            .or_else(|| self.output_at_point(self.pointer_location))
            .or_else(|| self.primary_output())
            .map(|o| self.work_area_for_output(&o))
            .unwrap_or_else(|| self.work_area());
        let tb_h = found.as_ref().map_or(0, |w| self.ssd_titlebar_height(w));
        let max_loc: Point<i32, Logical> = (work.loc.x, work.loc.y + tb_h).into();
        let max_size: Size<i32, Logical> = (work.size.w, (work.size.h - tb_h).max(160)).into();
        if let Some(window) = found {
            self.window_open_anims.retain(|a| a.window != window);
            let cur_loc = self
                .space
                .element_location(&window)
                .unwrap_or((work.loc.x + 72, work.loc.y + tb_h + 24).into());
            let cur_sz = window.geometry().size;
            if cur_sz.w > 0 && cur_sz.h > 0 {
                self.pre_maximize_geom.entry(sid).or_insert((cur_loc, cur_sz));
                let from_geo = self
                    .window_client_visual_geometry(&window)
                    .unwrap_or_else(|| Rectangle::new(cur_loc, cur_sz));
                let to_geo = Rectangle::new(max_loc, max_size);
                self.queue_window_geom_anim(&window, from_geo, to_geo);
            }
            self.fit_maximized_window(&window);
        } else {
            surface.with_pending_state(|state| {
                state.states.set(xdg_toplevel::State::Maximized);
                state.bounds = Some(max_size);
                state.size = Some(max_size);
            });
            surface.send_configure();
        }
    }

    fn unmaximize_request(&mut self, surface: ToplevelSurface) {
        let sid = crate::state::surface_window_id(surface.wl_surface());
        self.pending_initial_placement.remove(&sid);
        let restored = self.pre_maximize_geom.remove(&sid);
        let found = self
            .space
            .elements()
            .find(|w| w.toplevel().is_some_and(|t| t == &surface))
            .cloned();
        let target_out = found
            .as_ref()
            .and_then(|w| self.output_for_window(w))
            .or_else(|| self.primary_output());
        let work = target_out
            .as_ref()
            .map(|o| self.work_area_for_output(o))
            .unwrap_or_else(|| self.work_area());
        let tb_h = found.as_ref().map_or(0, |w| self.ssd_titlebar_height(w));
        let avail_h = (work.size.h - tb_h).max(160);
        let (target_loc, target_size) = if let Some((loc, sz)) = restored {
            let rw = sz.w.clamp(320, work.size.w);
            let rh = sz.h.clamp(240, avail_h);
            let max_rx = (work.loc.x + work.size.w - rw).max(work.loc.x);
            let min_ry = work.loc.y + tb_h;
            let max_ry = (work.loc.y + tb_h + avail_h - rh).max(min_ry);
            (
                Point::from((loc.x.clamp(work.loc.x, max_rx), loc.y.clamp(min_ry, max_ry))),
                Size::from((rw, rh)),
            )
        } else {
            let rw = (work.size.w * 2 / 3).clamp(520, (work.size.w - 64).max(520));
            let rh = (avail_h * 4 / 5).clamp(360, (avail_h - 32).max(360));
            let sz = Size::from((rw, rh));
            let loc = compute_smart_window_placement(work, tb_h, sz, None, &[]);
            (loc, sz)
        };
        if let Some(window) = found {
            if let Some(from_geo) = self.window_client_visual_geometry(&window) {
                self.queue_window_geom_anim(&window, from_geo, Rectangle::new(target_loc, target_size));
            }
            self.space.map_element(window, target_loc, false);
        }
        surface.with_pending_state(|state| {
            state.states.unset(xdg_toplevel::State::Maximized);
            state.bounds = Some((work.size.w, avail_h).into());
            state.size = Some(target_size);
        });
        surface.send_configure();
    }

    fn fullscreen_request(
        &mut self,
        surface: ToplevelSurface,
        output: Option<WlOutput>,
    ) {
        self.pending_initial_placement
            .remove(&crate::state::surface_window_id(surface.wl_surface()));
        let found = self
            .space
            .elements()
            .find(|w| w.toplevel().is_some_and(|t| t == &surface))
            .cloned();
        let target_out = output
            .as_ref()
            .and_then(Output::from_resource)
            .or_else(|| found.as_ref().and_then(|w| self.output_for_window(w)))
            .or_else(|| self.primary_output());
        let out_geom = target_out
            .as_ref()
            .and_then(|o| self.space.output_geometry(o))
            .unwrap_or_else(|| {
                smithay::utils::Rectangle::new((0, 0).into(), self.shell.output_size)
            });
        let out_name = target_out
            .as_ref()
            .map(|o| o.name())
            .unwrap_or_else(|| "default".to_string());
        if let Some(window) = found {
            self.window_open_anims.retain(|a| a.window != window);
            let prev_loc = self
                .space
                .element_location(&window)
                .unwrap_or((out_geom.loc.x + 72, out_geom.loc.y + 56).into());
            let prev_sz = window.geometry().size;
            self.fullscreen_windows
                .insert(out_name, (window.clone(), prev_loc, prev_sz));
            self.space.map_element(window, out_geom.loc, false);
        }
        surface.with_pending_state(|state| {
            state.states.set(xdg_toplevel::State::Fullscreen);
            state.size = Some(out_geom.size);
        });
        surface.send_configure();
        self.shell.mark_backdrop_dirty();
    }

    fn unfullscreen_request(&mut self, surface: ToplevelSurface) {
        let matched_key = self
            .fullscreen_windows
            .iter()
            .find(|(_, (w, _, _))| w.toplevel().is_some_and(|t| t == &surface))
            .map(|(k, _)| k.clone());
        let prev = matched_key.and_then(|k| self.fullscreen_windows.remove(&k));
        let found = self
            .space
            .elements()
            .find(|w| w.toplevel().is_some_and(|t| t == &surface))
            .cloned();
        let work = found
            .as_ref()
            .and_then(|w| self.output_for_window(w))
            .or_else(|| self.primary_output())
            .map(|o| self.work_area_for_output(&o))
            .unwrap_or_else(|| self.work_area());
        let tb_h = found.as_ref().map_or(0, |w| self.ssd_titlebar_height(w));
        let avail_h = (work.size.h - tb_h).max(160);
        let (restore_loc, restore_size) = if let Some((_, loc, sz)) = prev {
            if sz.w > 100 && sz.h > 100 {
                let rw = sz.w.min(work.size.w);
                let rh = sz.h.min(avail_h);
                let max_x = (work.loc.x + work.size.w - rw).max(work.loc.x);
                let min_y = work.loc.y + tb_h;
                let max_y = (work.loc.y + tb_h + avail_h - rh).max(min_y);
                (
                    Point::from((loc.x.clamp(work.loc.x, max_x), loc.y.clamp(min_y, max_y))),
                    Size::from((rw, rh)),
                )
            } else {
                let sz = Size::from((820.min(work.size.w), 560.min(avail_h)));
                let centered = compute_smart_window_placement(work, tb_h, sz, None, &[]);
                (centered, sz)
            }
        } else {
            let sz = Size::from((820.min(work.size.w), 560.min(avail_h)));
            let centered = compute_smart_window_placement(work, tb_h, sz, None, &[]);
            (centered, sz)
        };
        if let Some(window) = found {
            self.space.map_element(window, restore_loc, false);
        }
        surface.with_pending_state(|state| {
            state.states.unset(xdg_toplevel::State::Fullscreen);
            state.bounds = Some((work.size.w, avail_h).into());
            state.size = Some(restore_size);
        });
        surface.send_configure();
        self.shell.mark_backdrop_dirty();
    }

    fn minimize_request(&mut self, surface: ToplevelSurface) {
        let found = self
            .space
            .elements()
            .find(|w| w.toplevel().is_some_and(|t| t == &surface))
            .cloned();
        if let Some(window) = found {
            self.fullscreen_windows.retain(|_, (w, _, _)| w != &window);
            let from_geo = self.window_client_visual_geometry(&window);
            if let Some(loc) = self.space.element_location(&window) {
                self.pre_minimize_loc
                    .insert(crate::state::surface_window_id(surface.wl_surface()), loc);
            }
            window.set_activated(false);
            surface.send_configure();
            self.space.unmap_elem(&window);
            self.window_open_anims.retain(|a| a.window != window);
            self.geom_anims.retain(|a| a.window != window);
            if let Some(fg) = from_geo {
                self.queue_window_minimize_anim(&window, fg, false);
            }
            self.minimized_windows.push(window);
            self.focus_top_window(smithay::utils::SERIAL_COUNTER.next_serial());
            self.sync_shell_windows();
        }
    }
}

/// Resolves the negotiated `xdg-decoration` mode: prefers SSD for windows that request
/// system decorations or leave it unspecified, while honoring explicit `ClientSide` apps.
pub fn resolve_xdg_decoration_mode(
    requested: Option<zxdg_toplevel_decoration_v1::Mode>,
    greeter_mode: bool,
) -> zxdg_toplevel_decoration_v1::Mode {
    if greeter_mode {
        return zxdg_toplevel_decoration_v1::Mode::ClientSide;
    }
    match requested {
        Some(zxdg_toplevel_decoration_v1::Mode::ClientSide) => {
            zxdg_toplevel_decoration_v1::Mode::ClientSide
        }
        _ => zxdg_toplevel_decoration_v1::Mode::ServerSide,
    }
}

/// Computes smart initial placement inside `work` (centering windows/dialogs and cascading overlaps).
pub(crate) fn compute_smart_window_placement(
    work: Rectangle<i32, Logical>,
    tb_h: i32,
    win_size: Size<i32, Logical>,
    parent_geo: Option<Rectangle<i32, Logical>>,
    existing_locs: &[Point<i32, Logical>],
) -> Point<i32, Logical> {
    let ux = work.loc.x;
    let uy = work.loc.y + tb_h;
    let uw = work.size.w.max(1);
    let uh = (work.size.h - tb_h).max(160);
    let w = win_size.w.min(uw).max(1);
    let h = win_size.h.min(uh).max(1);
    let max_x = (ux + uw - w).max(ux);
    let max_y = (uy + uh - h).max(uy);

    if let Some(p) = parent_geo {
        let cx = p.loc.x + (p.size.w - w) / 2;
        let cy = p.loc.y + (p.size.h - h) / 2;
        return Point::from((cx.clamp(ux, max_x), cy.clamp(uy, max_y)));
    }

    let base_x = ux + (uw - w) / 2;
    let base_y = uy + (uh - h) / 2;
    let mut candidate = Point::from((base_x.clamp(ux, max_x), base_y.clamp(uy, max_y)));
    for _step in 0..8 {
        let collides = existing_locs
            .iter()
            .any(|p| (p.x - candidate.x).abs() < 18 && (p.y - candidate.y).abs() < 18);
        if !collides {
            break;
        }
        let next_x = candidate.x + 28;
        let next_y = candidate.y + 26;
        candidate.x = if next_x > max_x { ux } else { next_x };
        candidate.y = if next_y > max_y { uy } else { next_y };
    }
    candidate
}

impl RageState {
    /// Fits a maximized window cleanly inside its output work area, subtracting SSD titlebar if active.
    pub(crate) fn fit_maximized_window(&mut self, window: &Window) {
        let work = self
            .output_for_window(window)
            .or_else(|| self.output_at_point(self.pointer_location))
            .or_else(|| self.primary_output())
            .map(|o| self.work_area_for_output(&o))
            .unwrap_or_else(|| self.work_area());
        let tb_h = self.ssd_titlebar_height(window);
        let max_loc: Point<i32, Logical> = (work.loc.x, work.loc.y + tb_h).into();
        let max_size: Size<i32, Logical> = (work.size.w, (work.size.h - tb_h).max(160)).into();
        self.window_open_anims.retain(|a| a.window != *window);
        self.space.map_element(window.clone(), max_loc, false);
        if let Some(tl) = window.toplevel() {
            tl.with_pending_state(|state| {
                state.states.set(xdg_toplevel::State::Maximized);
                state.bounds = Some(max_size);
                state.size = Some(max_size);
            });
            tl.send_configure();
        } else if let Some(x11) = window.x11_surface() {
            let _ = x11.set_maximized(true);
            let _ = x11.configure(Some(Rectangle::new(max_loc, max_size)));
        }
    }

    fn apply_xdg_decoration_mode(
        &mut self,
        toplevel: &ToplevelSurface,
        requested: Option<zxdg_toplevel_decoration_v1::Mode>,
    ) {
        let mode = resolve_xdg_decoration_mode(requested, self.greeter_mode);
        let sid = crate::state::surface_window_id(toplevel.wl_surface());
        if mode == zxdg_toplevel_decoration_v1::Mode::ServerSide {
            self.ssd_wayland_windows.insert(sid);
        } else {
            self.ssd_wayland_windows.remove(&sid);
        }
        let found_win = self
            .space
            .elements()
            .find(|w| w.toplevel().is_some_and(|t| t == toplevel))
            .cloned();
        if let Some(win) = &found_win {
            if self.window_is_maximized(win) {
                toplevel.with_pending_state(|state| {
                    state.decoration_mode = Some(mode);
                });
                self.fit_maximized_window(win);
                return;
            }
        }
        let work = found_win
            .as_ref()
            .and_then(|w| self.output_for_window(w))
            .or_else(|| self.primary_output())
            .map(|o| self.work_area_for_output(&o))
            .unwrap_or_else(|| self.work_area());
        let tb_h = found_win.as_ref().map_or(
            if mode == zxdg_toplevel_decoration_v1::Mode::ServerSide && !self.greeter_mode {
                crate::ssd::SSD_TITLEBAR_H
            } else {
                0
            },
            |w| self.ssd_titlebar_height(w),
        );
        let avail_bounds = Size::from((work.size.w, (work.size.h - tb_h).max(160)));
        let existing_sz = (mode == zxdg_toplevel_decoration_v1::Mode::ServerSide)
            .then(|| found_win.as_ref().map(|w| w.geometry().size))
            .flatten()
            .filter(|s| s.w > 0 && s.h > 0);
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(mode);
            state.bounds = Some(avail_bounds);
            if let Some(sz) = existing_sz {
                state.size = Some(sz);
            }
        });
        toplevel.send_configure();
        if mode == zxdg_toplevel_decoration_v1::Mode::ServerSide {
            if let Some(win) = found_win {
                self.ensure_ssd_below_topbar(&win);
            }
        }
    }
}

impl XdgDecorationHandler for RageState {
    fn new_decoration(&mut self, toplevel: ToplevelSurface) {
        self.apply_xdg_decoration_mode(&toplevel, None);
    }

    fn request_mode(&mut self, toplevel: ToplevelSurface, mode: zxdg_toplevel_decoration_v1::Mode) {
        self.apply_xdg_decoration_mode(&toplevel, Some(mode));
    }

    fn unset_mode(&mut self, toplevel: ToplevelSurface) {
        self.apply_xdg_decoration_mode(&toplevel, None);
    }
}

impl WlrLayerShellHandler for RageState {
    fn shell_state(&mut self) -> &mut WlrLayerShellState {
        &mut self.wlr_layer_shell_state
    }

    fn new_layer_surface(
        &mut self,
        surface: smithay::wayland::shell::wlr_layer::LayerSurface,
        output: Option<WlOutput>,
        _layer: Layer,
        namespace: String,
    ) {
        let output = output
            .as_ref()
            .and_then(Output::from_resource)
            .or_else(|| self.primary_output());

        if let Some(output) = output {
            {
                let mut map = layer_map_for_output(&output);
                let _ = map.map_layer(&LayerSurface::new(surface.clone(), namespace));
                map.arrange();
            }
            surface.send_configure();
            self.sync_layer_keyboard_focus(smithay::utils::SERIAL_COUNTER.next_serial());
            self.shell.mark_backdrop_dirty();
        }
    }

    fn layer_destroyed(&mut self, surface: smithay::wayland::shell::wlr_layer::LayerSurface) {
        for output in self.space.outputs() {
            let mut map = layer_map_for_output(output);
            let found = map
                .layers()
                .find(|l| l.layer_surface() == &surface)
                .cloned();
            if let Some(layer) = found {
                map.unmap_layer(&layer);
                map.arrange();
            }
        }
        self.focus_top_window(smithay::utils::SERIAL_COUNTER.next_serial());
        self.shell.mark_backdrop_dirty();
    }
}

impl FractionalScaleHandler for RageState {
    fn new_fractional_scale(&mut self, surface: WlSurface) {
        let scale = self.surface_preferred_scale(&surface);
        with_states(&surface, |states| {
            fractional_scale::with_fractional_scale(states, |fs| {
                fs.set_preferred_scale(scale);
            });
        });
    }
}

impl RageState {
    /// Computes the maximum fractional scale factor among outputs intersected by `surface`.
    pub fn surface_preferred_scale(&self, surface: &WlSurface) -> f64 {
        if let Some(win) = self
            .space
            .elements()
            .find(|w| w.wl_surface().is_some_and(|s| s.as_ref() == surface))
        {
            let max_s = self
                .space
                .outputs_for_element(win)
                .into_iter()
                .map(|o| o.current_scale().fractional_scale())
                .fold(0.0_f64, f64::max);
            if max_s > 0.0 {
                return max_s;
            }
        }
        self.output_for_surface(surface)
            .map(|o| o.current_scale().fractional_scale())
            .unwrap_or_else(|| self.display_scale())
    }

    /// Applies fractional preferred scale to `root` and all subsurfaces/popups.
    pub fn apply_scale_to_surface_tree(&self, root: &WlSurface, scale: f64) {
        let update_tree = |node: &WlSurface| {
            with_surface_tree_downward(
                node,
                (),
                |_, _, _| TraversalAction::DoChildren(()),
                |_, states, _| {
                    fractional_scale::with_fractional_scale(states, |fs| {
                        fs.set_preferred_scale(scale);
                    });
                },
                |_, _, _| true,
            );
        };
        update_tree(root);
        for (popup, _) in smithay::desktop::PopupManager::popups_for_surface(root) {
            update_tree(popup.wl_surface());
        }
    }

    /// Propagates each window's output fractional scale across all mapped toplevels, subsurfaces, and popups.
    pub fn sync_fractional_scales(&self) {
        for w in self.space.elements() {
            if let Some(surf) = w.wl_surface() {
                let scale = self.surface_preferred_scale(&surf);
                self.apply_scale_to_surface_tree(&surf, scale);
            }
        }
        if let Some(disp) = self.xwayland_display {
            crate::xwayland::sync_xwayland_dpi_async(disp, self.display_scale());
        }
    }
}

impl SessionLockHandler for RageState {
    fn lock_state(&mut self) -> &mut SessionLockManagerState {
        &mut self.session_lock_manager_state
    }

    fn lock(&mut self, confirmation: SessionLocker) {
        self.ext_lock_active = true;
        self.set_session_locked(true);
        self.pending_sleep_lock_ack = true;
        confirmation.lock();
    }

    fn unlock(&mut self) {
        self.ext_lock_active = false;
        self.lock_surfaces.clear();
        if self.shell.overlay != ActiveOverlay::LockScreen {
            self.set_session_locked(false);
        }
    }

    fn new_surface(&mut self, surface: LockSurface, output: WlOutput) {
        if let Some(out) = Output::from_resource(&output) {
            if let Some(mode) = out.current_mode() {
                let scale = out.current_scale().fractional_scale();
                let logical = crate::state::scaled_logical_size(mode.size.w, mode.size.h, scale);
                surface.with_pending_state(|state| {
                    state.size = Some((logical.w.max(1) as u32, logical.h.max(1) as u32).into());
                });
                surface.send_configure();
                self.lock_surfaces.insert(out.name(), surface);
            }
        }
    }
}

impl ShmHandler for RageState {
    fn shm_state(&self) -> &ShmState {
        &self.shm_state
    }
}

impl SeatHandler for RageState {
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.seat_state
    }

    fn focus_changed(&mut self, seat: &Seat<Self>, focused: Option<&WlSurface>) {
        use smithay::wayland::text_input::TextInputSeat;

        let dh = &self.display_handle;
        let client = focused.and_then(|s| dh.get_client(s.id()).ok());
        smithay::wayland::selection::data_device::set_data_device_focus(dh, seat, client.clone());
        smithay::wayland::selection::primary_selection::set_primary_focus(dh, seat, client);

        let ti = seat.text_input();
        ti.leave();
        ti.set_focus(focused.cloned());
        if focused.is_some() {
            ti.enter();
        }
    }

    fn cursor_image(&mut self, _seat: &Seat<Self>, image: CursorImageStatus) {
        if self.cursor_status != image {
            self.cursor_status = image;
            self.cursor_dirty = true;
        }
    }
}

impl SelectionHandler for RageState {
    type SelectionUserData = ();

    fn new_selection(&mut self, ty: SelectionTarget, source: Option<SelectionSource>, seat: Seat<Self>) {
        if ty == SelectionTarget::Clipboard {
            self.compositor_clipboard_payload = None;
            if let Some(src) = &source {
                let mimes = src.mime_types();
                let preferred = if mimes.iter().any(|m| m == "text/plain;charset=utf-8") {
                    Some("text/plain;charset=utf-8".to_string())
                } else if mimes.iter().any(|m| m == "text/plain") {
                    Some("text/plain".to_string())
                } else {
                    None
                };
                if let Some(mime) = preferred {
                    let mut fds = [0i32; 2];
                    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) } == 0 {
                        let read_fd = unsafe { OwnedFd::from_raw_fd(fds[0]) };
                        let write_fd = unsafe { OwnedFd::from_raw_fd(fds[1]) };
                        if request_data_device_client_selection(&seat, mime, write_fd).is_ok() {
                            let tx = self.clipboard_tx.clone();
                            let wake = self.wake.clone();
                            std::thread::spawn(move || {
                                use std::io::Read;
                                use std::os::fd::AsRawFd;
                                let mut file = std::fs::File::from(read_fd);
                                let raw_fd = file.as_raw_fd();
                                let mut buf = Vec::with_capacity(1024);
                                let mut chunk = [0u8; 4096];
                                let deadline = Instant::now() + Duration::from_millis(2000);
                                while buf.len() < 65536 {
                                    let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                                        break;
                                    };
                                    let mut pfd = libc::pollfd {
                                        fd: raw_fd,
                                        events: libc::POLLIN | libc::POLLHUP,
                                        revents: 0,
                                    };
                                    let timeout_ms = (rem.as_millis() as i32).max(1);
                                    let ready = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
                                    if ready <= 0 {
                                        break;
                                    }
                                    match file.read(&mut chunk) {
                                        Ok(0) => break,
                                        Ok(n) => {
                                            let take = n.min(65536 - buf.len());
                                            buf.extend_from_slice(&chunk[..take]);
                                        }
                                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
                                        Err(_) => break,
                                    }
                                }
                                if let Ok(text) = String::from_utf8(buf) {
                                    if !text.trim().is_empty() && tx.send(text).is_ok() {
                                        wake.notify();
                                    }
                                }
                            });
                        }
                    }
                }
            }
        }
        if let Some(wm) = self.xwm.as_mut() {
            let _ = wm.new_selection(ty, source.map(|s| s.mime_types()));
        }
    }

    fn send_selection(
        &mut self,
        ty: SelectionTarget,
        mime_type: String,
        fd: OwnedFd,
        _seat: Seat<Self>,
        _user_data: &Self::SelectionUserData,
    ) {
        if ty == SelectionTarget::Clipboard
            && (mime_type.starts_with("text/plain")
                || mime_type == "UTF8_STRING"
                || mime_type == "STRING"
                || mime_type == "TEXT")
        {
            if let Some(payload) = self.compositor_clipboard_payload.clone() {
                std::thread::spawn(move || {
                    use std::io::Write;
                    let mut file = std::fs::File::from(fd);
                    let _ = file.write_all(payload.as_bytes());
                });
                return;
            }
        }
        if let (Some(wm), Some(handle)) = (self.xwm.as_mut(), self.xwayland_loop_handle.as_ref()) {
            let _ = wm.send_selection(ty, mime_type, fd, handle.clone());
        }
    }
}

impl smithay::wayland::tablet_manager::TabletSeatHandler for RageState {}

impl PrimarySelectionHandler for RageState {
    fn primary_selection_state(&self) -> &PrimarySelectionState {
        &self.primary_selection_state
    }
}

const XDG_ACTIVATION_TOKEN_TTL: Duration = Duration::from_secs(10);

fn allow_xdg_activation_token(
    session_locked: bool,
    shell_grace: bool,
    has_serial: bool,
    requester_matches_focused: bool,
) -> bool {
    if session_locked {
        return false;
    }
    if shell_grace {
        return true;
    }
    has_serial && requester_matches_focused
}

fn allow_xdg_activation_request(session_locked: bool, token_age: Duration) -> bool {
    !session_locked && token_age <= XDG_ACTIVATION_TOKEN_TTL
}

impl XdgActivationHandler for RageState {
    fn activation_state(&mut self) -> &mut XdgActivationState {
        &mut self.xdg_activation_state
    }

    fn token_created(&mut self, _token: XdgActivationToken, data: XdgActivationTokenData) -> bool {
        self.xdg_activation_state
            .retain_tokens(|_, d| d.timestamp.elapsed() <= XDG_ACTIVATION_TOKEN_TTL);
        let focused_client_id = self
            .seat
            .get_keyboard()
            .and_then(|k| k.current_focus())
            .and_then(|s| s.client())
            .map(|c| c.id());
        let requester_client_id = data
            .surface
            .as_ref()
            .and_then(|s| s.client())
            .map(|c| c.id())
            .or(data.client_id);
        let requester_matches_focused =
            focused_client_id.is_some() && requester_client_id == focused_client_id;
        allow_xdg_activation_token(
            self.session_locked,
            self.shell_activation_grace_active(),
            data.serial.is_some(),
            requester_matches_focused,
        )
    }

    fn request_activation(
        &mut self,
        token: XdgActivationToken,
        token_data: XdgActivationTokenData,
        surface: WlSurface,
    ) {
        self.xdg_activation_state.remove_token(&token);
        if !allow_xdg_activation_request(self.session_locked, token_data.timestamp.elapsed()) {
            return;
        }
        let target = self
            .space
            .elements()
            .find(|w| w.wl_surface().is_some_and(|s| s.as_ref() == &surface))
            .cloned();
        let serial = smithay::utils::SERIAL_COUNTER.next_serial();
        if let Some(window) = target {
            self.activate_window(&window, serial);
            self.sync_shell_windows();
        } else if let Some(min_key) = self
            .minimized_windows
            .iter()
            .find(|w| w.wl_surface().is_some_and(|s| s.as_ref() == &surface))
            .and_then(window_key)
        {
            self.focus_window_by_key(min_key, serial);
        }
    }
}

impl DataDeviceHandler for RageState {
    fn data_device_state(&self) -> &DataDeviceState {
        &self.data_device_state
    }
}

impl DataControlHandler for RageState {
    fn data_control_state(&self) -> &DataControlState {
        &self.data_control_state
    }
}
delegate_data_control!(RageState);

impl ClientDndGrabHandler for RageState {}
impl ServerDndGrabHandler for RageState {
    fn accept(&mut self, mime_type: Option<String>, _seat: Seat<Self>) {
        self.shell.set_screenshot_dnd_accepted(mime_type.is_some());
    }

    fn dropped(&mut self, _seat: Seat<Self>) {
        self.shell.finish_screenshot_preview_drag(true);
    }

    fn cancelled(&mut self, _seat: Seat<Self>) {
        self.shell.finish_screenshot_preview_drag(false);
        self.screenshot_dnd_path = None;
    }

    fn finished(&mut self, _seat: Seat<Self>) {
        self.screenshot_dnd_path = None;
    }

    fn send(&mut self, mime_type: String, fd: OwnedFd, _seat: Seat<Self>) {
        let Some(path) = self.screenshot_dnd_path.clone() else {
            return;
        };
        std::thread::spawn(move || {
            use std::io::Write;
            let mut file = std::fs::File::from(fd);
            if mime_type == "text/uri-list" {
                let uri = rage_ui::encode_file_uri_list(&[path]);
                let _ = file.write_all(uri.as_bytes());
            } else if mime_type == "image/png" {
                if let Ok(bytes) = std::fs::read(&path) {
                    let _ = file.write_all(&bytes);
                }
            }
        });
    }
}

impl OutputHandler for RageState {}

impl RageState {
    /// Sets activation state uniformly for both Wayland and XWayland windows,
    /// raising `window` and directing keyboard focus to its underlying surface.
    pub fn activate_window(&mut self, window: &Window, serial: Serial) {
        let already_top = self.space.elements().last() == Some(window);
        if !already_top {
            self.space.raise_element(window, false);
        }
        let mut activation_changed = false;
        for w in self.space.elements() {
            let active = w == window;
            let state_changed = w.set_activated(active);
            let needs_initial = w
                .toplevel()
                .is_some_and(|tl| !tl.is_initial_configure_sent());
            if state_changed || needs_initial {
                activation_changed = true;
                if let Some(tl) = w.toplevel() {
                    tl.send_configure();
                }
            }
        }
        if self.shell.overlay == ActiveOverlay::None && !self.shell.outputs.is_empty() {
            if let Some(out) = self.output_for_window(window) {
                let name = out.name();
                if self.shell.active_output != name {
                    let _ = self.shell.set_active_output(&name, &self.theme);
                }
            }
        }
        if let Some(surface) = window.wl_surface().map(|s| s.into_owned()) {
            if let Some(kbd) = self.seat.get_keyboard() {
                if kbd.current_focus().as_ref() != Some(&surface) {
                    kbd.set_focus(self, Some(surface), serial);
                    activation_changed = true;
                }
            }
        }
        if (!already_top || activation_changed) && !self.has_fullscreen_window() {
            self.shell.mark_backdrop_dirty();
        }
    }

    /// Focuses and raises the top-most window under `loc`.
    pub fn focus_window_at(&mut self, loc: Point<f64, Logical>, serial: Serial) {
        if self.session_locked {
            return;
        }
        if let Some((window, _)) = self.space.element_under(loc).map(|(w, p)| (w.clone(), p)) {
            self.activate_window(&window, serial);
            self.sync_shell_windows();
        }
    }

    /// Focuses and raises the top-most window under the current pointer location.
    pub fn focus_window_at_pointer(&mut self, serial: Serial) {
        self.focus_window_at(self.pointer_location, serial);
    }

    fn sync_shell_window_on_commit(&mut self, window: &Window) {
        let (title, app_id) = window_title_and_app_id(window);
        if self.focused_window().as_ref() == Some(window) {
            let raw = title.as_deref().unwrap_or("RageOS");
            if self.shell.model.focused_app_id != app_id {
                self.sync_shell_windows();
            } else if !self.shell.matches_focused_info(raw, app_id.as_deref()) {
                let _ = self.shell.set_focused_app_info(raw, app_id.as_deref());
            }
        } else if let Some(id) = app_id {
            if !self.shell.has_running_app_id(&id) {
                self.sync_shell_windows();
            }
        }
    }

    /// Synchronizes TopBar app title, Dock running indicators, and open window list with mapped windows.
    pub fn sync_shell_windows(&mut self) {
        let mut running_ids = Vec::new();
        let focused_key = self.focused_window().and_then(|w| window_key(&w));
        let mut dock_windows = Vec::new();
        for (w, minimized) in self
            .space
            .elements()
            .rev()
            .map(|w| (w, false))
            .chain(self.minimized_windows.iter().map(|w| (w, true)))
        {
            let (title, app_id) = window_title_and_app_id(w);
            if let Some(id) = app_id {
                running_ids.push(id.clone());
                if let Some(key) = window_key(w) {
                    let clean_title = title
                        .filter(|t| !t.trim().is_empty())
                        .unwrap_or_else(|| id.clone());
                    dock_windows.push(crate::shell::DockWindowEntry {
                        key,
                        app_id: id,
                        title: clean_title,
                        minimized,
                        focused: Some(key) == focused_key && !minimized,
                    });
                }
            }
        }
        let (top_title, top_app_id) = self
            .focused_window()
            .map(|w| window_title_and_app_id(&w))
            .unwrap_or((None, None));
        let _ = self
            .shell
            .set_focused_app_info(top_title.as_deref().unwrap_or("RageOS"), top_app_id.as_deref());
        self.shell.set_dock_windows(dock_windows);
        let dock_changed = self.shell.sync_dock_running_apps(&self.theme, &running_ids);
        self.sync_foreign_toplevels();
        if dock_changed && !self.has_fullscreen_window() {
            self.shell.mark_backdrop_dirty();
        }
    }

    /// Returns the currently focused (or top-most mapped) window.
    pub fn focused_window(&self) -> Option<Window> {
        let kbd_surface = self.seat.get_keyboard().and_then(|k| k.current_focus());
        if let Some(surface) = kbd_surface {
            if let Some(w) = self
                .space
                .elements()
                .find(|w| w.wl_surface().is_some_and(|s| s.as_ref() == &surface))
            {
                return Some(w.clone());
            }
        }
        self.space.elements().last().cloned()
    }

    /// Sends a graceful close request to the focused window and pings its client to detect hangs.
    pub fn close_focused_window(&mut self) {
        if let Some(w) = self.focused_window() {
            self.ping_window(&w);
            close_window(&w);
        }
    }

    /// Minimizes a mapped Wayland or XWayland window into `minimized_windows`.
    pub fn minimize_window(&mut self, window: &Window) {
        if let Some(tl) = window.toplevel().cloned() {
            self.minimize_request(tl);
        } else if let Some(x11) = window.x11_surface().cloned() {
            use smithay::xwayland::XwmHandler;
            if let Some(id) = x11.xwm_id() {
                XwmHandler::minimize_request(self, id, x11);
            }
        }
    }

    /// Toggles maximized state on a mapped Wayland or XWayland window.
    pub fn toggle_maximize_window(&mut self, window: &Window) {
        if let Some(tl) = window.toplevel().cloned() {
            let is_max = tl.with_pending_state(|s| {
                s.states.contains(xdg_toplevel::State::Maximized)
            });
            if is_max {
                self.unmaximize_request(tl);
            } else {
                self.maximize_request(tl);
            }
        } else if let Some(x11) = window.x11_surface().cloned() {
            use smithay::xwayland::XwmHandler;
            if let Some(id) = x11.xwm_id() {
                if x11.is_maximized() {
                    XwmHandler::unmaximize_request(self, id, x11);
                } else {
                    XwmHandler::maximize_request(self, id, x11);
                }
            }
        }
    }

    /// Minimizes the focused window into `minimized_windows`.
    pub fn minimize_focused_window(&mut self) {
        if let Some(w) = self.focused_window() {
            self.minimize_window(&w);
        }
    }

    /// Toggles maximized state on the focused window.
    pub fn toggle_maximize_focused_window(&mut self) {
        if let Some(w) = self.focused_window() {
            self.toggle_maximize_window(&w);
        }
    }

    /// Unminimizes and raises the first mapped or minimized window matching `app_id`.
    pub fn focus_app_by_id(&mut self, app_id: &str, serial: Serial) -> bool {
        let mut restored = Vec::new();
        let mut remaining = Vec::new();
        for w in self.minimized_windows.drain(..) {
            let (_, id) = window_title_and_app_id(&w);
            if matches_app_id(id.as_deref(), app_id) {
                restored.push(w);
            } else {
                remaining.push(w);
            }
        }
        self.minimized_windows = remaining;
        let top = self.theme.shell.topbar_height;
        let top_offset = top + 24;
        for w in restored {
            let key = window_key(&w);
            let is_max = w
                .toplevel()
                .map(|tl| {
                    tl.with_pending_state(|s| s.states.contains(xdg_toplevel::State::Maximized))
                })
                .or_else(|| w.x11_surface().map(|x| x.is_maximized()))
                .unwrap_or(false);
            let restore_loc = key
                .and_then(|k| self.pre_minimize_loc.remove(&k))
                .unwrap_or_else(|| {
                    if is_max {
                        (0, top).into()
                    } else {
                        (72, top_offset).into()
                    }
                });
            if let Some(x11) = w.x11_surface() {
                let _ = x11.set_suspended(false);
                let _ = x11.set_mapped(true);
            }
            self.space.map_element(w.clone(), restore_loc, false);
            let target_sz = w.geometry().size;
            if target_sz.w > 0 && target_sz.h > 0 {
                self.queue_window_minimize_anim(&w, Rectangle::new(restore_loc, target_sz), true);
            }
        }

        let target = self
            .space
            .elements()
            .rfind(|w| {
                let (_, id) = window_title_and_app_id(w);
                matches_app_id(id.as_deref(), app_id)
            })
            .cloned();
        let Some(window) = target else {
            return false;
        };
        self.activate_window(&window, serial);
        self.sync_shell_windows();
        true
    }

    /// Minimizes all mapped windows belonging to `app_id`.
    pub fn minimize_app_by_id(&mut self, app_id: &str) {
        let matching: Vec<Window> = self
            .space
            .elements()
            .filter(|w| {
                let (_, id) = window_title_and_app_id(w);
                matches_app_id(id.as_deref(), app_id)
            })
            .cloned()
            .collect();
        for w in matching {
            if let Some(tl) = w.toplevel().cloned() {
                self.minimize_request(tl);
            } else if let Some(x11) = w.x11_surface().cloned() {
                use smithay::xwayland::XwmHandler;
                if let Some(id) = x11.xwm_id() {
                    XwmHandler::minimize_request(self, id, x11);
                }
            }
        }
    }

    /// Handles a classic Dock icon click for `app_id`:
    /// restores minimized windows -> brings app windows to front if unfocused -> cycles windows if multiple -> minimizes if single focused window.
    pub fn handle_dock_app_click(&mut self, app_id: &str, serial: Serial) -> bool {
        let has_minimized = self.minimized_windows.iter().any(|w| {
            let (_, id) = window_title_and_app_id(w);
            matches_app_id(id.as_deref(), app_id)
        });
        if has_minimized {
            return self.focus_app_by_id(app_id, serial);
        }

        let matching: Vec<Window> = self
            .space
            .elements()
            .filter(|w| {
                let (_, id) = window_title_and_app_id(w);
                matches_app_id(id.as_deref(), app_id)
            })
            .cloned()
            .collect();
        if matching.is_empty() {
            return false;
        }

        let is_focused = self.focused_window().is_some_and(|fw| {
            let (_, id) = window_title_and_app_id(&fw);
            matches_app_id(id.as_deref(), app_id)
        });

        if !is_focused {
            for w in &matching {
                self.space.raise_element(w, false);
            }
            if let Some(top) = matching.last() {
                self.activate_window(top, serial);
            }
            self.sync_shell_windows();
            return true;
        }

        if matching.len() > 1 {
            self.activate_window(&matching[0], serial);
            self.sync_shell_windows();
        } else if let Some(w) = matching.into_iter().next() {
            if let Some(tl) = w.toplevel().cloned() {
                self.minimize_request(tl);
            } else if let Some(x11) = w.x11_surface().cloned() {
                use smithay::xwayland::XwmHandler;
                if let Some(id) = x11.xwm_id() {
                    XwmHandler::minimize_request(self, id, x11);
                }
            }
        }
        true
    }

    /// Sends close requests to all windows belonging to `app_id`.
    pub fn quit_app_by_id(&mut self, app_id: &str) {
        let windows: Vec<Window> = self
            .space
            .elements()
            .chain(self.minimized_windows.iter())
            .filter(|w| {
                let (_, id) = window_title_and_app_id(w);
                matches_app_id(id.as_deref(), app_id)
            })
            .cloned()
            .collect();
        for w in windows {
            close_window(&w);
        }
    }

    /// Applies side effects of a `ShellClickResult` uniformly across backends.
    pub fn apply_shell_click(
        &mut self,
        click: crate::shell::ShellClickResult,
        serial: Serial,
        socket_name: &str,
    ) -> bool {
        if let Some(locked) = click.lock_changed {
            self.set_session_locked(locked);
        }
        if click.theme_changed {
            self.push_dark_mode_dbus();
        }
        if let Some(dnd) = click.dnd_changed {
            self.push_theme_bool_dbus("SetDndEnabled", dnd);
        }
        if let Some(show_pct) = click.show_battery_pct_changed {
            self.push_theme_bool_dbus("SetShowBatteryPct", show_pct);
        }
        if let Some(show_input) = click.show_input_name_changed {
            self.push_theme_bool_dbus("SetShowInputName", show_input);
        }
        if let Some(auto_hide) = click.dock_auto_hide_changed {
            self.push_theme_bool_dbus("SetDockAutoHide", auto_hide);
        }
        if let Some(magnify) = click.dock_magnify_changed {
            self.push_theme_bool_dbus("SetDockMagnify", magnify);
        }
        if click.close_focused_window {
            self.close_focused_window();
        }
        if click.minimize_focused_window {
            self.minimize_focused_window();
        }
        if click.maximize_focused_window {
            self.toggle_maximize_focused_window();
        }
        if let Some(app_id) = click.minimize_app_id {
            self.minimize_app_by_id(&app_id);
        }
        if let Some(app_id) = click.quit_app_id {
            self.quit_app_by_id(&app_id);
        }
        let mut focused_existing = false;
        if let Some(app_id) = click.dock_click_app_id {
            focused_existing = self.handle_dock_app_click(&app_id, serial);
        } else if let Some(app_id) = click.focus_app_id {
            focused_existing = self.focus_app_by_id(&app_id, serial);
        }
        if !focused_existing {
            if let Some((cmd, args)) = click.launch_args {
                crate::shell::spawn_app_with_args(&cmd, &args, socket_name);
            } else if let Some(exec) = click.launch_exec {
                crate::shell::spawn_app_command(&exec, socket_name);
            }
        }
        if let Some(idx) = click.set_keyboard_layout_index {
            self.set_keyboard_layout_index(idx);
        } else if click.switch_keyboard_layout {
            self.cycle_keyboard_layout();
        }
        if let Some(power) = click.power_action {
            self.execute_power_action(power);
        }
        if click.logout {
            self.should_exit = true;
        }
        if let Some(tray_action) = click.tray_click {
            self.note_shell_activation_intent();
            self.trigger_tray_click(tray_action);
        }
        if let Some((bus_name, menu_path, item_id)) = click.tray_menu_event {
            self.note_shell_activation_intent();
            self.trigger_tray_menu_event(bus_name, menu_path, item_id);
        }
        if let Some((bus_name, object_path)) = click.tray_activate {
            self.note_shell_activation_intent();
            self.trigger_tray_activate(bus_name, object_path);
        }
        if let Some(key) = click.focus_window_key {
            self.focus_window_by_key(key, serial);
        }
        if let Some(key) = click.close_window_key {
            self.close_window_by_key(key);
        }
        if let Some(ws) = click.switch_workspace {
            self.switch_workspace(ws, serial);
        }
        if click.open_overview {
            self.open_overview();
        }
        if click.toggle_show_desktop {
            self.toggle_show_desktop(serial);
        }
        if let Some(text) = click.clipboard_select {
            self.set_compositor_clipboard(text);
        }
        if let Some(key) = click.force_quit_window_key {
            self.force_quit_window_by_key(key);
        }
        if click.wait_not_responding {
            let now = Instant::now();
            for p in &mut self.pending_pings {
                p.4 = now;
            }
        }
        self.flush_polkit_actions(serial);
        self.flush_shell_dialog_actions(serial);
        self.flush_screenshot_selection(serial);
        click.consumed
    }

    fn layer_surface_under(
        &self,
        pos: Point<f64, Logical>,
        layers: &[Layer],
    ) -> Option<(WlSurface, Point<i32, Logical>, KeyboardInteractivity)> {
        let out = self.output_at_point(pos)?;
        let out_geo = self.space.output_geometry(&out).unwrap_or_default();
        let rel = Point::from((pos.x - out_geo.loc.x as f64, pos.y - out_geo.loc.y as f64));
        let map = layer_map_for_output(&out);
        for &layer_kind in layers {
            if let Some(layer) = map.layer_under(layer_kind, rel) {
                if let Some(geo) = map.layer_geometry(layer) {
                    if let Some((surf, s_loc)) =
                        layer.surface_under(rel - geo.loc.to_f64(), WindowSurfaceType::ALL)
                    {
                        let ki = layer.cached_state().keyboard_interactivity;
                        return Some((surf, s_loc + out_geo.loc + geo.loc, ki));
                    }
                }
            }
        }
        None
    }

    pub(crate) fn surface_under(&self, pos: Point<f64, Logical>) -> Option<(WlSurface, Point<i32, Logical>)> {
        if let Some((surf, loc, _)) =
            self.layer_surface_under(pos, &[Layer::Overlay, Layer::Top])
        {
            return Some((surf, loc));
        }
        if !self.session_locked {
            for (or_win, loc) in self.override_redirect_windows.iter().rev() {
                let render_loc = *loc - or_win.geometry().loc;
                if let Some((surf, s_loc)) =
                    or_win.surface_under(pos - render_loc.to_f64(), WindowSurfaceType::ALL)
                {
                    return Some((surf, s_loc + render_loc));
                }
            }
        }
        for w in self.space.elements().rev() {
            let Some(loc) = self.space.element_location(w) else {
                continue;
            };
            // Space renders elements at `loc - w.geometry().loc`; hit-testing must use the same render origin.
            let render_loc = loc - w.geometry().loc;
            if let Some((surf, s_loc)) =
                w.surface_under(pos - render_loc.to_f64(), WindowSurfaceType::ALL)
            {
                return Some((surf, s_loc + render_loc));
            }
        }
        if let Some((surf, loc, _)) =
            self.layer_surface_under(pos, &[Layer::Bottom, Layer::Background])
        {
            return Some((surf, loc));
        }
        None
    }

    /// Hit-tests top-to-bottom SSD window chrome (`titlebar`, control buttons, resize borders).
    fn hit_test_ssd(&self, pos: Point<f64, Logical>) -> Option<(Window, u64, crate::ssd::SsdPart)> {
        for win in self.space.elements().rev() {
            let Some(geo) = self.window_client_visual_geometry(win) else {
                continue;
            };
            let px = pos.x;
            let py = pos.y;
            let in_client = px >= geo.loc.x as f64
                && px < (geo.loc.x + geo.size.w) as f64
                && py >= geo.loc.y as f64
                && py < (geo.loc.y + geo.size.h) as f64;
            if in_client {
                return None;
            }
            if !self.window_has_ssd(win) {
                continue;
            }
            let Some(wkey) = crate::shell::shadow_window_key(win) else {
                continue;
            };
            if let Some(part) =
                crate::ssd::hit_test_ssd_window(pos, geo, self.window_is_maximized(win), &self.theme)
            {
                return Some((win.clone(), wkey, part));
            }
        }
        None
    }

    fn clear_ssd_hover(&mut self) {
        if self.ssd_hovered.take().is_some() {
            self.surface_committed = true;
        }
        if self.shell.ssd_cursor_override.take().is_some() {
            self.cursor_dirty = true;
        }
    }

    fn update_ssd_hover(&mut self, pos: Point<f64, Logical>, panels_hidden: bool) -> bool {
        if panels_hidden || self.shell.overlay != ActiveOverlay::None || self.session_locked {
            self.clear_ssd_hover();
            return false;
        }
        if let Some((_, wkey, part)) = self.hit_test_ssd(pos) {
            let next_hover = Some(crate::ssd::SsdHoverState {
                window_key: wkey,
                part,
            });
            let next_cursor = Some(crate::ssd::cursor_shape_for_ssd_part(part));
            if self.ssd_hovered != next_hover {
                self.ssd_hovered = next_hover;
                self.surface_committed = true;
            }
            if self.shell.ssd_cursor_override != next_cursor {
                self.shell.ssd_cursor_override = next_cursor;
                self.cursor_dirty = true;
            }
            true
        } else {
            self.clear_ssd_hover();
            false
        }
    }

    fn start_screenshot_preview_dnd(
        &mut self,
        pointer: &PointerHandle<Self>,
        path: std::path::PathBuf,
        pos: Point<f64, Logical>,
        time: u32,
        serial: Serial,
    ) {
        if !path.is_file() {
            self.shell.finish_screenshot_preview_drag(false);
            return;
        }
        self.screenshot_dnd_path = Some(path);
        self.shell_pointer_capture = false;
        self.clear_ssd_hover();
        let dh = self.display_handle.clone();
        let seat = self.seat.clone();
        start_dnd(
            &dh,
            &seat,
            self,
            serial,
            Some(GrabStartData {
                focus: None,
                button: 0x110,
                location: pos,
            }),
            None,
            SourceMetadata {
                mime_types: vec!["text/uri-list".into(), "image/png".into()],
                dnd_action: DndAction::Copy,
            },
        );
        self.pointer_location = pos;
        let under = self.surface_under(pos).map(|(s, l)| (s, l.to_f64()));
        pointer.motion(
            self,
            under,
            &MotionEvent {
                location: pos,
                serial,
                time,
            },
        );
        pointer.frame(self);
    }

    /// Resolves a surface's global logical origin, walking parent subsurfaces up to its toplevel or layer root.
    pub fn surface_global_origin(&self, surface: &WlSurface) -> Option<(Point<i32, Logical>, Size<i32, Logical>)> {
        let mut offset: Point<i32, Logical> = Point::from((0, 0));
        let mut cur = surface.clone();
        while let Some(parent) = smithay::wayland::compositor::get_parent(&cur) {
            let step = with_states(&cur, |states| {
                states
                    .cached_state
                    .get::<smithay::wayland::compositor::SubsurfaceCachedState>()
                    .current()
                    .location
            });
            offset += step;
            cur = parent;
        }
        let sub_size = with_states(surface, |states| {
            states
                .data_map
                .get::<smithay::backend::renderer::utils::RendererSurfaceStateUserData>()
                .and_then(|u| u.lock().ok().and_then(|g| g.surface_size()))
        });
        if let Some(geo) = self
            .space
            .elements()
            .find(|w| w.wl_surface().is_some_and(|s| s.as_ref() == &cur))
            .and_then(|w| self.space.element_geometry(w))
        {
            return Some((geo.loc + offset, sub_size.unwrap_or(geo.size)));
        }
        for out in self.space.outputs() {
            let out_loc = self.space.output_geometry(out).map(|g| g.loc).unwrap_or_default();
            let map = smithay::desktop::layer_map_for_output(out);
            for layer in map.layers() {
                if layer.wl_surface() == &cur {
                    if let Some(lg) = map.layer_geometry(layer) {
                        return Some((out_loc + lg.loc + offset, sub_size.unwrap_or(lg.size)));
                    }
                }
            }
        }
        None
    }

    fn apply_pointer_constraint(
        &self,
        pointer: &PointerHandle<Self>,
        pos: Point<f64, Logical>,
    ) -> (bool, Point<f64, Logical>) {
        if pointer.is_grabbed() || self.shell.overlay != ActiveOverlay::None || self.session_locked {
            return (false, pos);
        }
        let Some(focus) = pointer.current_focus() else {
            return (false, pos);
        };
        enum ConstraintEffect {
            None,
            Locked,
            Confined(Option<smithay::wayland::compositor::RegionAttributes>),
        }
        let effect = with_pointer_constraint(&focus, pointer, |constraint| match constraint {
            Some(c) => {
                if !c.is_active() {
                    c.activate();
                }
                match &*c {
                    PointerConstraint::Locked(_) => ConstraintEffect::Locked,
                    PointerConstraint::Confined(conf) => {
                        ConstraintEffect::Confined(conf.region().cloned())
                    }
                }
            }
            None => ConstraintEffect::None,
        });
        match effect {
            ConstraintEffect::Locked => (true, self.pointer_location),
            ConstraintEffect::Confined(region) => {
                if let Some((origin, size)) = self.surface_global_origin(&focus) {
                    (
                        false,
                        clamp_point_to_constraint_region(pos, origin, size, region.as_ref()),
                    )
                } else {
                    (false, pos)
                }
            }
            ConstraintEffect::None => (false, pos),
        }
    }

    /// Routes touch down events into active output focus, gating overlays/LockScreen.
    pub fn dispatch_touch_down(
        &mut self,
        touch: &smithay::input::touch::TouchHandle<Self>,
        slot: smithay::backend::input::TouchSlot,
        pos: Point<f64, Logical>,
        time: u32,
        serial: Serial,
    ) {
        self.note_user_activity();
        self.maybe_switch_active_output_at(
            pos,
            !self.session_locked && self.shell.overlay == ActiveOverlay::None,
        );
        if self.session_locked || self.shell.overlay != ActiveOverlay::None {
            return;
        }
        self.focus_window_at(pos, serial);
        let under = self.surface_under(pos).map(|(s, l)| (s, l.to_f64()));
        touch.down(
            self,
            under,
            &smithay::input::touch::DownEvent {
                slot,
                location: pos,
                serial,
                time,
            },
        );
    }

    /// Routes touch motion events cleanly in compositor space.
    pub fn dispatch_touch_motion(
        &mut self,
        touch: &smithay::input::touch::TouchHandle<Self>,
        slot: smithay::backend::input::TouchSlot,
        pos: Point<f64, Logical>,
        time: u32,
    ) {
        if self.session_locked || self.shell.overlay != ActiveOverlay::None {
            return;
        }
        let under = self.surface_under(pos).map(|(s, l)| (s, l.to_f64()));
        touch.motion(
            self,
            under,
            &smithay::input::touch::MotionEvent {
                slot,
                location: pos,
                time,
            },
        );
    }

    /// Routes touch release events cleanly.
    pub fn dispatch_touch_up(
        &mut self,
        touch: &smithay::input::touch::TouchHandle<Self>,
        slot: smithay::backend::input::TouchSlot,
        time: u32,
        serial: Serial,
    ) {
        touch.up(
            self,
            &smithay::input::touch::UpEvent {
                slot,
                serial,
                time,
            },
        );
    }

    /// Routes touch sequence cancellation cleanly.
    pub fn dispatch_touch_cancel(&mut self, touch: &smithay::input::touch::TouchHandle<Self>) {
        touch.cancel(self);
    }

    /// Commits pending touch frame events cleanly.
    pub fn dispatch_touch_frame(&mut self, touch: &smithay::input::touch::TouchHandle<Self>) {
        touch.frame(self);
    }

    /// Routes pointer motion uniformly across backends while isolating overlays, panels, and LockScreen.
    pub fn dispatch_pointer_motion(
        &mut self,
        pointer: &PointerHandle<Self>,
        pos: Point<f64, Logical>,
        time: u32,
        serial: Serial,
    ) {
        let (locked, effective_pos) = self.apply_pointer_constraint(pointer, pos);
        if locked {
            return;
        }
        self.pointer_location = effective_pos;
        self.maybe_switch_active_output_at(
            effective_pos,
            !pointer.is_grabbed() && self.shell.overlay == ActiveOverlay::None && !self.session_locked,
        );
        let local_pos = self.shell_local_point(effective_pos);
        let origin = self.active_output_origin();
        if self.shell.overlay == crate::shell::ActiveOverlay::ScreenshotSelect {
            let hovered = self.space.element_under(effective_pos).and_then(|(w, _)| {
                let geo = self.window_frame_geometry(w)?;
                let wkey = crate::shell::shadow_window_key(w);
                let (title, app_id) = window_title_and_app_id(w);
                Some((
                    rage_ui::Rect::new(
                        (geo.loc.x - origin.x) as f32,
                        (geo.loc.y - origin.y) as f32,
                        geo.size.w as f32,
                        geo.size.h as f32,
                    ),
                    title.or(app_id),
                    wkey,
                ))
            });
            match hovered {
                Some((rect, title, wkey)) => self
                    .shell
                    .update_screenshot_hovered_window(Some(rect), title, wkey),
                None => self.shell.update_screenshot_hovered_window(None, None, None),
            }
        }
        if self.shell.is_screenshot_dnd_active() {
            self.shell
                .update_screenshot_dnd_pos(local_pos.x as f32, local_pos.y as f32);
        }
        let panels_hidden = self.has_fullscreen_window();
        let captured = !pointer.is_grabbed()
            && (self.shell.handle_pointer_motion(
                local_pos.x as f32,
                local_pos.y as f32,
                &self.theme,
                panels_hidden,
            ) || self.session_locked);
        if captured {
            if let Some(req) = self.shell.take_pending_screenshot_dnd() {
                self.start_screenshot_preview_dnd(pointer, req.path, effective_pos, time, serial);
                return;
            }
            self.clear_ssd_hover();
            pointer.motion(
                self,
                None,
                &MotionEvent {
                    location: effective_pos,
                    serial,
                    time,
                },
            );
            pointer.frame(self);
            return;
        }
        if !pointer.is_grabbed() && self.update_ssd_hover(effective_pos, panels_hidden) {
            pointer.motion(
                self,
                None,
                &MotionEvent {
                    location: effective_pos,
                    serial,
                    time,
                },
            );
            pointer.frame(self);
            return;
        }
        let under = self.surface_under(effective_pos);
        pointer.motion(
            self,
            under.map(|(s, l)| (s, l.to_f64())),
            &MotionEvent {
                location: effective_pos,
                serial,
                time,
            },
        );
        pointer.frame(self);
    }

    /// Deactivates any active pointer constraint (lock/confine) on the current pointer focus.
    pub fn deactivate_pointer_constraint_on_focus(&mut self, pointer: &PointerHandle<Self>) {
        let Some(focus) = pointer.current_focus() else {
            return;
        };
        with_pointer_constraint(&focus, pointer, |constraint| {
            if let Some(c) = constraint {
                if c.is_active() {
                    c.deactivate();
                }
            }
        });
    }

    /// Routes relative pointer motion cleanly, enforcing `zwp_locked_pointer_v1` /
    /// `zwp_confined_pointer_v1` when an unlocked game or 3D client holds pointer focus.
    #[allow(clippy::too_many_arguments)]
    pub fn dispatch_relative_pointer_motion(
        &mut self,
        pointer: &PointerHandle<Self>,
        delta: Point<f64, Logical>,
        delta_unaccel: Point<f64, Logical>,
        pos: Point<f64, Logical>,
        time: u32,
        utime: u64,
        serial: Serial,
    ) {
        if self.shell.overlay != ActiveOverlay::None || self.session_locked {
            self.deactivate_pointer_constraint_on_focus(pointer);
            self.dispatch_pointer_motion(pointer, pos, time, serial);
            return;
        }

        let (locked, effective_pos) = self.apply_pointer_constraint(pointer, pos);
        if locked {
            if let Some(focus) = pointer.current_focus() {
                let focus_loc = self
                    .surface_global_origin(&focus)
                    .map(|(o, _)| o.to_f64())
                    .unwrap_or_default();
                pointer.relative_motion(
                    self,
                    Some((focus, focus_loc)),
                    &RelativeMotionEvent {
                        delta,
                        delta_unaccel,
                        utime,
                    },
                );
                pointer.frame(self);
                return;
            }
        }

        self.maybe_switch_active_output_at(
            effective_pos,
            !pointer.is_grabbed() && self.shell.overlay == ActiveOverlay::None && !self.session_locked,
        );
        let local_pos = self.shell_local_point(effective_pos);
        if self.shell.is_screenshot_dnd_active() {
            self.shell
                .update_screenshot_dnd_pos(local_pos.x as f32, local_pos.y as f32);
        }
        let panels_hidden = self.has_fullscreen_window();
        let captured = !pointer.is_grabbed()
            && self.shell.handle_pointer_motion(
                local_pos.x as f32,
                local_pos.y as f32,
                &self.theme,
                panels_hidden,
            );
        if captured {
            if let Some(req) = self.shell.take_pending_screenshot_dnd() {
                self.start_screenshot_preview_dnd(pointer, req.path, effective_pos, time, serial);
                return;
            }
            self.dispatch_pointer_motion(pointer, effective_pos, time, serial);
            return;
        }
        if !pointer.is_grabbed() && self.update_ssd_hover(effective_pos, panels_hidden) {
            self.pointer_location = effective_pos;
            pointer.motion(
                self,
                None,
                &MotionEvent {
                    location: effective_pos,
                    serial,
                    time,
                },
            );
            pointer.frame(self);
            return;
        }

        self.pointer_location = effective_pos;
        let under = self
            .surface_under(effective_pos)
            .map(|(s, l)| (s, l.to_f64()));
        pointer.motion(
            self,
            under.clone(),
            &MotionEvent {
                location: effective_pos,
                serial,
                time,
            },
        );
        pointer.relative_motion(
            self,
            under,
            &RelativeMotionEvent {
                delta,
                delta_unaccel,
                utime,
            },
        );
        pointer.frame(self);
    }

    /// Routes pointer button press/release uniformly while preventing pass-through under LockScreen/overlays.
    pub fn dispatch_pointer_button(
        &mut self,
        pointer: &PointerHandle<Self>,
        button: u32,
        state: ButtonState,
        time: u32,
        serial: Serial,
        socket_name: &str,
    ) {
        if state == ButtonState::Pressed && !pointer.is_grabbed() {
            let local_pos = self.shell_local_point(self.pointer_location);
            if self.greeter_mode
                && button == 0x110
                && rage_ui::AuthHitRegions::layout_pill_rect(self.shell.output_size.w as f32)
                    .contains(local_pos.x as f32, local_pos.y as f32)
            {
                self.cycle_keyboard_layout();
                self.shell_pointer_capture = true;
                return;
            }
            let is_right = button == 0x111;
            let panels_hidden = self.has_fullscreen_window();
            let click = self.shell.handle_pointer_press_masked(
                local_pos.x as f32,
                local_pos.y as f32,
                is_right,
                &mut self.theme,
                panels_hidden,
            );
            if self.apply_shell_click(click, serial, socket_name) || self.session_locked {
                self.shell_pointer_capture = true;
                return;
            }
            if !panels_hidden && self.shell.overlay == crate::shell::ActiveOverlay::None {
                if let Some((win, wkey, part)) = self.hit_test_ssd(self.pointer_location) {
                    self.activate_window(&win, serial);
                    self.sync_shell_windows();
                    let mut started_grab = false;
                    if button == 0x110 {
                        match part {
                            crate::ssd::SsdPart::Button(crate::ssd::SsdButton::Close) => {
                                self.last_ssd_click = None;
                                self.ping_window(&win);
                                close_window(&win);
                            }
                            crate::ssd::SsdPart::Button(crate::ssd::SsdButton::Minimize) => {
                                self.last_ssd_click = None;
                                self.minimize_window(&win);
                            }
                            crate::ssd::SsdPart::Button(crate::ssd::SsdButton::Maximize) => {
                                self.last_ssd_click = None;
                                self.toggle_maximize_window(&win);
                            }
                            crate::ssd::SsdPart::TitleBar => {
                                let now = Instant::now();
                                let is_double = self.last_ssd_click.is_some_and(|(pk, pt, pp)| {
                                    pk == wkey
                                        && now.duration_since(pt) <= Duration::from_millis(380)
                                        && (self.pointer_location.x - pp.x)
                                            .hypot(self.pointer_location.y - pp.y)
                                            <= 6.0
                                });
                                if is_double {
                                    self.last_ssd_click = None;
                                    self.toggle_maximize_window(&win);
                                } else {
                                    self.last_ssd_click = Some((wkey, now, self.pointer_location));
                                    let initial_loc =
                                        self.space.element_location(&win).unwrap_or_default();
                                    let start_data = GrabStartData {
                                        focus: None,
                                        button,
                                        location: self.pointer_location,
                                    };
                                    let grab = MoveSurfaceGrab::new_with_threshold(
                                        start_data,
                                        win,
                                        initial_loc,
                                        4.0,
                                    );
                                    pointer.set_grab(
                                        self,
                                        grab,
                                        serial,
                                        smithay::input::pointer::Focus::Clear,
                                    );
                                    started_grab = true;
                                }
                            }
                            crate::ssd::SsdPart::ResizeEdge(edge) => {
                                self.last_ssd_click = None;
                                if let Some(geo) = self.space.element_geometry(&win) {
                                    let start_data = GrabStartData {
                                        focus: None,
                                        button,
                                        location: self.pointer_location,
                                    };
                                    let grab = ResizeSurfaceGrab::new(
                                        start_data,
                                        win,
                                        edge,
                                        geo.loc,
                                        geo.size,
                                    );
                                    pointer.set_grab(
                                        self,
                                        grab,
                                        serial,
                                        smithay::input::pointer::Focus::Clear,
                                    );
                                    started_grab = true;
                                }
                            }
                        }
                    }
                    if started_grab {
                        self.shell_pointer_capture = false;
                        pointer.button(
                            self,
                            &ButtonEvent {
                                button,
                                state,
                                serial,
                                time,
                            },
                        );
                        pointer.frame(self);
                    } else {
                        self.shell_pointer_capture = true;
                    }
                    return;
                }
            }
            if is_right
                && self.shell.overlay == crate::shell::ActiveOverlay::None
                && !panels_hidden
                && self.surface_under(self.pointer_location).is_none()
            {
                self.shell.open_desktop_context_menu(
                    local_pos.x as f32,
                    local_pos.y as f32,
                );
                self.shell_pointer_capture = true;
                return;
            }
            self.shell_pointer_capture = false;
            self.focus_window_at_pointer(serial);
            if !pointer.is_grabbed() {
                if let Some((ls_surf, _, ki)) = self.layer_surface_under(
                    self.pointer_location,
                    &[Layer::Overlay, Layer::Top, Layer::Bottom, Layer::Background],
                ) {
                    if ki != KeyboardInteractivity::None {
                        if let Some(kbd) = self.seat.get_keyboard() {
                            kbd.set_focus(self, Some(ls_surf), serial);
                        }
                    }
                }
                let under = self.surface_under(self.pointer_location);
                if under.as_ref().map(|(s, _)| s) != pointer.current_focus().as_ref() {
                    pointer.motion(
                        self,
                        under.map(|(s, l)| (s, l.to_f64())),
                        &MotionEvent {
                            location: self.pointer_location,
                            serial,
                            time,
                        },
                    );
                }
            }
        } else if state == ButtonState::Released {
            if !(pointer.is_grabbed() && self.shell.is_screenshot_dnd_active()) {
                let mut theme = self.theme.clone();
                let release_click = self.shell.handle_pointer_release(&mut theme);
                self.theme = theme;
                if let Some(click) = release_click {
                    self.apply_shell_click(click, serial, socket_name);
                }
                self.flush_screenshot_selection(serial);
                if self.session_locked || (self.shell_pointer_capture && !pointer.is_grabbed()) {
                    self.shell_pointer_capture = false;
                    return;
                }
            }
        }
        pointer.button(
            self,
            &ButtonEvent {
                button,
                state,
                serial,
                time,
            },
        );
        pointer.frame(self);
    }

    /// Extracts both smooth pixel deltas and discrete v120 wheel steps from a backend axis event.
    pub fn dispatch_pointer_axis_event<B: InputBackend, E: PointerAxisEvent<B>>(
        &mut self,
        pointer: &PointerHandle<Self>,
        event: &E,
    ) {
        self.dispatch_pointer_axis(
            pointer,
            event.source(),
            event.amount(Axis::Vertical),
            event.amount(Axis::Horizontal),
            event.amount_v120(Axis::Vertical),
            event.amount_v120(Axis::Horizontal),
            event.time_msec(),
        );
    }

    /// Routes scroll wheel events uniformly while keeping scroll isolated from locked/covered windows.
    #[allow(clippy::too_many_arguments)]
    pub fn dispatch_pointer_axis(
        &mut self,
        pointer: &PointerHandle<Self>,
        source: AxisSource,
        vert: Option<f64>,
        horiz: Option<f64>,
        vert_v120: Option<f64>,
        horiz_v120: Option<f64>,
        time: u32,
    ) {
        if self.session_locked {
            return;
        }
        let resolved_v = vert.or_else(|| vert_v120.map(|v| (v / 120.0) * 18.0));
        let resolved_h = horiz.or_else(|| horiz_v120.map(|h| (h / 120.0) * 18.0));
        let mut frame = AxisFrame::new(time).source(source);
        if let Some(v) = resolved_v {
            if self.shell.handle_pointer_axis(v) {
                return;
            }
            frame = frame.value(Axis::Vertical, v);
        }
        if let Some(v120) = vert_v120 {
            frame = frame.v120(Axis::Vertical, v120.round() as i32);
        }
        if self.shell.overlay != crate::shell::ActiveOverlay::None {
            return;
        }
        if let Some(h) = resolved_h {
            frame = frame.value(Axis::Horizontal, h);
        }
        if let Some(h120) = horiz_v120 {
            frame = frame.v120(Axis::Horizontal, h120.round() as i32);
        }
        pointer.axis(self, frame);
        pointer.frame(self);
    }

    /// Queues a delayed open transition that starts when the window commits its first buffer.
    pub(crate) fn queue_window_open_anim(&mut self, window: &Window, target: Point<i32, Logical>) {
        if self.greeter_mode {
            return;
        }
        self.window_open_anims.retain(|a| &a.window != window);
        let started = (window.geometry().size.w > 0
            && window.wl_surface().is_some_and(|s| {
                smithay::backend::renderer::utils::with_renderer_surface_state(s.as_ref(), |rs| {
                    rs.buffer().is_some()
                })
                .unwrap_or(false)
            }))
        .then(Instant::now);
        self.window_open_anims.push(crate::state::WindowOpenAnim {
            window: window.clone(),
            target,
            started,
            duration: std::time::Duration::from_millis(200),
        });
    }

    /// Queues a fade-and-shrink close animation from the cached texture snapshot if available.
    pub(crate) fn queue_window_close_by_shadow_key(&mut self, shadow_key: u64) {
        if self.greeter_mode {
            self.window_snapshots.remove(&shadow_key);
            return;
        }
        if let Some(snapshot) = self.window_snapshots.remove(&shadow_key) {
            self.closing_window_anims.push(crate::state::WindowCloseAnim {
                snapshot,
                started: Instant::now(),
                duration: std::time::Duration::from_millis(150),
            });
        }
    }

    /// Queues a smooth Dock minimize or restore glide transition.
    pub(crate) fn queue_window_minimize_anim(
        &mut self,
        window: &Window,
        from_geo: Rectangle<i32, Logical>,
        restoring: bool,
    ) {
        if self.greeter_mode || from_geo.size.w <= 0 || from_geo.size.h <= 0 {
            return;
        }
        let (_, app_id) = window_title_and_app_id(window);
        let dock_point = self.shell.dock_icon_center_for_app(app_id.as_deref());
        self.minimize_anims.retain(|m| &m.window != window);
        self.minimize_anims.push(crate::state::WindowMinimizeAnim {
            window: window.clone(),
            from_geo,
            dock_point,
            restoring,
            started: Instant::now(),
            duration: std::time::Duration::from_millis(200),
        });
    }

    /// Queues a smooth geometry morph transition for maximize, unmaximize, and snap actions.
    pub(crate) fn queue_window_geom_anim(
        &mut self,
        window: &Window,
        from_geo: Rectangle<i32, Logical>,
        to_geo: Rectangle<i32, Logical>,
    ) {
        if self.greeter_mode || from_geo == to_geo || from_geo.size.w <= 0 || to_geo.size.w <= 0 {
            return;
        }
        self.geom_anims.retain(|g| &g.window != window);
        self.geom_anims.push(crate::state::WindowGeomAnim {
            window: window.clone(),
            from_geo,
            to_geo,
            started: Instant::now(),
            duration: std::time::Duration::from_millis(180),
        });
    }

    /// Advances smooth GPU window/workspace animations and updates frosted backdrops selectively.
    pub fn tick_window_animations(&mut self) -> bool {
        let now = Instant::now();
        let mut active_any = false;
        let mut overlaps_frosted = false;

        self.window_open_anims.retain(|a| {
            if self.space.element_location(&a.window).is_none() {
                return false;
            }
            let Some(started) = a.started else {
                return true;
            };
            active_any = true;
            if let Some(g) = self.space.element_geometry(&a.window) {
                if self.shell.rect_overlaps_frosted_panels(g, false) {
                    overlaps_frosted = true;
                }
            }
            now.duration_since(started) < a.duration
        });

        if !self.closing_window_anims.is_empty() {
            active_any = true;
            self.closing_window_anims.retain(|ca| {
                if self.shell.rect_overlaps_frosted_panels(ca.snapshot.visual_geo, false) {
                    overlaps_frosted = true;
                }
                now.duration_since(ca.started) < ca.duration
            });
        }

        if !self.minimize_anims.is_empty() {
            active_any = true;
            self.minimize_anims.retain(|ma| {
                if ma.restoring && self.space.element_location(&ma.window).is_none() {
                    return false;
                }
                if self.shell.rect_overlaps_frosted_panels(ma.from_geo, false) {
                    overlaps_frosted = true;
                }
                now.duration_since(ma.started) < ma.duration
            });
        }

        if !self.geom_anims.is_empty() {
            active_any = true;
            self.geom_anims.retain(|ga| {
                if self.space.element_location(&ga.window).is_none() {
                    return false;
                }
                if self.shell.rect_overlaps_frosted_panels(ga.from_geo, false)
                    || self.shell.rect_overlaps_frosted_panels(ga.to_geo, false)
                {
                    overlaps_frosted = true;
                }
                now.duration_since(ga.started) < ga.duration
            });
        }

        if let Some(slide) = &self.workspace_slide {
            active_any = true;
            overlaps_frosted = true;
            if now.duration_since(slide.started) >= slide.duration {
                self.workspace_slide = None;
            }
        }

        if !active_any {
            return false;
        }
        if overlaps_frosted {
            self.shell.mark_backdrop_dirty();
        } else {
            self.shell.mark_backdrop_stale();
        }
        true
    }

    /// Grants keyboard focus to the top-most `KeyboardInteractivity::Exclusive` layer surface, if any.
    pub fn sync_layer_keyboard_focus(&mut self, serial: Serial) -> bool {
        if self.session_locked {
            return false;
        }
        let mut target = None;
        for out in self.space.outputs() {
            let map = layer_map_for_output(out);
            for layer_kind in [Layer::Overlay, Layer::Top] {
                if let Some(layer) = map
                    .layers_on(layer_kind)
                    .rev()
                    .find(|l| l.cached_state().keyboard_interactivity == KeyboardInteractivity::Exclusive)
                {
                    target = Some(layer.wl_surface().clone());
                    break;
                }
            }
            if target.is_some() {
                break;
            }
        }
        if let Some(surf) = target {
            if let Some(kbd) = self.seat.get_keyboard() {
                if kbd.current_focus().as_ref() != Some(&surf) {
                    kbd.set_focus(self, Some(surf), serial);
                }
            }
            return true;
        }
        false
    }

    /// Focuses the top-most remaining mapped window (if any) when another window closes or minimizes.
    pub fn focus_top_window(&mut self, serial: Serial) {
        if self.session_locked {
            return;
        }
        if self.sync_layer_keyboard_focus(serial) {
            return;
        }
        if let Some(top) = self.space.elements().last().cloned() {
            self.activate_window(&top, serial);
        } else if let Some(kbd) = self.seat.get_keyboard() {
            kbd.set_focus(self, None, serial);
        }
    }

    /// Snaps the focused window to left half, right half, full work area, or centered restore.
    pub fn snap_focused_window(&mut self, snap: WindowSnap) {
        let Some(window) = self.focused_window() else {
            return;
        };
        self.snap_window(&window, snap);
    }

    /// Snaps `window` to left half, right half, full work area, or centered restore on its output.
    pub fn snap_window(&mut self, window: &Window, snap: WindowSnap) {
        self.window_open_anims.retain(|a| &a.window != window);
        let wkey = window_key(window);
        if let Some(k) = wkey {
            self.pending_initial_placement.remove(&k);
        }
        if matches!(snap, WindowSnap::Left | WindowSnap::Right | WindowSnap::Maximize)
            && self.window_is_fixed_size(window)
        {
            return;
        }
        let from_geo = self.window_client_visual_geometry(window);
        let work = self
            .output_for_window(window)
            .map(|o| self.work_area_for_output(&o))
            .unwrap_or_else(|| self.work_area());
        let left_x = work.loc.x;
        let top = work.loc.y;
        let out_w = work.size.w;
        let work_h = work.size.h;
        let half_w = (out_w / 2).max(320);
        let tb_h = self.ssd_titlebar_height(window);
        let snap_h = (work_h - tb_h).max(160);

        if matches!(snap, WindowSnap::Left | WindowSnap::Right | WindowSnap::Maximize) {
            if let Some(key) = wkey {
                let cur_loc = self
                    .space
                    .element_location(window)
                    .unwrap_or((left_x + 72, top + tb_h + 24).into());
                let cur_sz = window.geometry().size;
                if cur_sz.w > 0 && cur_sz.h > 0 {
                    self.pre_maximize_geom.entry(key).or_insert((cur_loc, cur_sz));
                }
            }
        }

        let (loc, size, max_flag, osd_label) = match snap {
            WindowSnap::Left => ((left_x, top + tb_h), (half_w, snap_h), false, "Snap Left"),
            WindowSnap::Right => (
                (left_x + half_w, top + tb_h),
                (out_w - half_w, snap_h),
                false,
                "Snap Right",
            ),
            WindowSnap::Maximize => ((left_x, top + tb_h), (out_w, snap_h), true, "Maximize"),
            WindowSnap::Restore => {
                if let Some((rloc, rsz)) = wkey.and_then(|k| self.pre_maximize_geom.remove(&k)) {
                    let rw = rsz.w.clamp(320, out_w);
                    let rh = rsz.h.clamp(240, snap_h);
                    let max_rx = (left_x + out_w - rw).max(left_x);
                    let max_ry = (top + tb_h + snap_h - rh).max(top + tb_h);
                    (
                        (
                            rloc.x.clamp(left_x, max_rx),
                            rloc.y.clamp(top + tb_h, max_ry),
                        ),
                        (rw, rh),
                        false,
                        "Restore",
                    )
                } else {
                    let rw = (out_w * 2 / 3).clamp(520, (out_w - 64).max(520));
                    let rh = (snap_h * 4 / 5).clamp(360, (snap_h - 32).max(360));
                    (
                        (left_x + (out_w - rw) / 2, top + tb_h + (snap_h - rh) / 2),
                        (rw, rh),
                        false,
                        "Restore",
                    )
                }
            }
        };

        self.space.map_element(window.clone(), loc, false);
        if let Some(fg) = from_geo {
            self.queue_window_geom_anim(window, fg, Rectangle::new(loc.into(), size.into()));
        }
        if let Some(tl) = window.toplevel().cloned() {
            tl.with_pending_state(|s| {
                s.size = Some(size.into());
                if max_flag {
                    s.states.set(xdg_toplevel::State::Maximized);
                } else {
                    s.states.unset(xdg_toplevel::State::Maximized);
                }
            });
            tl.send_configure();
        } else if let Some(x11) = window.x11_surface() {
            let _ = x11.set_maximized(max_flag);
            let _ = x11.configure(Some(smithay::utils::Rectangle::new(loc.into(), size.into())));
        }
        self.shell.mark_backdrop_dirty();
        self.shell
            .show_osd(rage_ui::IconKind::Maximize, osd_label, None);
    }

    /// Cycles the active XKB keyboard layout (`US` <-> `RU`) and updates the TopBar indicator.
    pub fn cycle_keyboard_layout(&mut self) {
        let mut active_idx = (self.keyboard_layout_idx + 1) % 2;
        if let Some(kbd) = self.seat.get_keyboard() {
            kbd.with_xkb_state(self, |mut xkb| {
                xkb.cycle_next_layout();
                if let Ok(guard) = xkb.xkb().lock() {
                    let count = guard.layouts().count().max(1);
                    active_idx = (guard.active_layout().0 as usize) % count;
                }
            });
        }
        self.keyboard_layout_idx = active_idx;
        let lbl = if self.keyboard_layout_idx == 0 { "US" } else { "RU" };
        self.shell.set_keyboard_layout(lbl);
    }

    /// Switches directly to the requested XKB layout index (`0` = `US`, `1` = `RU`).
    pub fn set_keyboard_layout_index(&mut self, idx: usize) {
        let mut target = idx % 2;
        if let Some(kbd) = self.seat.get_keyboard() {
            kbd.with_xkb_state(self, |mut xkb| {
                let num = xkb
                    .xkb()
                    .lock()
                    .ok()
                    .map(|g| g.layouts().count().max(1))
                    .unwrap_or(2);
                let clamped = idx % num;
                xkb.set_layout(smithay::input::keyboard::Layout(clamped as u32));
                if let Ok(guard) = xkb.xkb().lock() {
                    target = (guard.active_layout().0 as usize) % num;
                } else {
                    target = clamped;
                }
            });
        }
        self.keyboard_layout_idx = target;
        let lbl = if target == 0 { "US" } else { "RU" };
        self.shell.set_keyboard_layout(lbl);
    }

    /// Dispatches a system power action (`Sleep` / `Restart` / `PowerOff`) through `logind` D-Bus.
    pub fn execute_power_action(&mut self, action: crate::shell::PowerAction) {
        let label = match action {
            crate::shell::PowerAction::Sleep => "Suspending...",
            crate::shell::PowerAction::Restart => "Restarting...",
            crate::shell::PowerAction::PowerOff => "Shutting down...",
        };
        let is_power_transition = matches!(
            action,
            crate::shell::PowerAction::Restart | crate::shell::PowerAction::PowerOff
        );
        if is_power_transition {
            self.shell.show_power_splash(label);
        } else {
            self.shell.show_osd(rage_ui::IconKind::Power, label, None);
        }
        std::thread::spawn(move || {
            if is_power_transition {
                // Allow DRM to commit the fullscreen #0b0d12 splash frame before systemd tears down the session.
                std::thread::sleep(std::time::Duration::from_millis(120));
            }
            let ok = futures_lite::future::block_on(async {
                let conn = rage_sys::dbus_clients::system_bus().await.ok()?;
                let proxy = rage_sys::dbus_clients::LogindManagerProxy::new(&conn)
                    .await
                    .ok()?;
                let res = match action {
                    crate::shell::PowerAction::Sleep => proxy.suspend(true).await,
                    crate::shell::PowerAction::Restart => proxy.reboot(true).await,
                    crate::shell::PowerAction::PowerOff => proxy.power_off(true).await,
                };
                Some(res.is_ok())
            })
            .unwrap_or(false);
            if !ok {
                let arg = match action {
                    crate::shell::PowerAction::Sleep => "suspend",
                    crate::shell::PowerAction::Restart => "reboot",
                    crate::shell::PowerAction::PowerOff => "poweroff",
                };
                let _ = std::process::Command::new("systemctl").arg(arg).status();
            }
        });
    }

    /// Executes a classified global compositor shortcut uniformly across winit and DRM backends.
    pub fn execute_shortcut(
        &mut self,
        shortcut: CompositorShortcut,
        serial: Serial,
        socket_name: &str,
    ) {
        match shortcut {
            CompositorShortcut::ToggleTheme => {
                self.theme.mode = self.theme.mode.toggled();
                let sz = self.shell.output_size;
                self.shell.sync_theme_and_size(&self.theme, sz);
                self.push_dark_mode_dbus();
            }
            CompositorShortcut::ToggleLauncher => {
                self.shell
                    .toggle_overlay(crate::shell::ActiveOverlay::Launcher);
            }
            CompositorShortcut::ToggleControlCenter => {
                self.shell
                    .toggle_overlay(crate::shell::ActiveOverlay::ControlCenter);
            }
            CompositorShortcut::ToggleLock => {
                self.shell
                    .toggle_overlay(crate::shell::ActiveOverlay::LockScreen);
                let locked = self.shell.overlay == crate::shell::ActiveOverlay::LockScreen;
                self.set_session_locked(locked);
            }
            CompositorShortcut::CycleWindow => {
                self.trigger_window_switcher(false, serial);
            }
            CompositorShortcut::CycleWindowPrev => {
                self.trigger_window_switcher(true, serial);
            }
            CompositorShortcut::ToggleOverview => {
                self.toggle_overview();
            }
            CompositorShortcut::ToggleShowDesktop => {
                self.toggle_show_desktop(serial);
            }
            CompositorShortcut::WorkspacePrev => {
                let target = (self.active_workspace + WORKSPACE_COUNT - 1) % WORKSPACE_COUNT;
                self.switch_workspace(target, serial);
            }
            CompositorShortcut::WorkspaceNext => {
                let target = (self.active_workspace + 1) % WORKSPACE_COUNT;
                self.switch_workspace(target, serial);
            }
            CompositorShortcut::WorkspaceSwitch(ws) => {
                self.switch_workspace(ws, serial);
            }
            CompositorShortcut::MoveWindowToWorkspace(ws) => {
                self.move_focused_window_to_workspace(ws, serial);
            }
            CompositorShortcut::ToggleClipboard => {
                self.shell.toggle_overlay(ActiveOverlay::ClipboardHistory);
            }
            CompositorShortcut::CycleLayout => {
                self.cycle_keyboard_layout();
            }
            CompositorShortcut::VolumeUp => {
                self.shell.adjust_volume(1.0 / 16.0);
            }
            CompositorShortcut::VolumeDown => {
                self.shell.adjust_volume(-1.0 / 16.0);
            }
            CompositorShortcut::VolumeMute => {
                self.shell.toggle_volume_mute();
            }
            CompositorShortcut::BrightnessUp => {
                self.shell.adjust_brightness(1.0 / 16.0);
            }
            CompositorShortcut::BrightnessDown => {
                self.shell.adjust_brightness(-1.0 / 16.0);
            }
            CompositorShortcut::SnapLeft => {
                self.snap_focused_window(WindowSnap::Left);
            }
            CompositorShortcut::SnapRight => {
                self.snap_focused_window(WindowSnap::Right);
            }
            CompositorShortcut::SnapMaximize => {
                self.snap_focused_window(WindowSnap::Maximize);
            }
            CompositorShortcut::SnapRestore => {
                self.snap_focused_window(WindowSnap::Restore);
            }
            CompositorShortcut::OpenScreenshot => {
                crate::shell::spawn_app_command("rage-screenshot", socket_name);
            }
            CompositorShortcut::ScreenshotRegion => {
                let path = Self::default_screenshot_path();
                self.start_screenshot_session("region", path, false, "", serial);
            }
            CompositorShortcut::ScreenshotWindow => {
                let path = Self::default_screenshot_path();
                self.start_screenshot_session("window", path, false, "", serial);
            }
            CompositorShortcut::ScreenshotFull => {
                let path = Self::default_screenshot_path();
                self.start_screenshot_session("fullscreen", path, true, "", serial);
            }
            CompositorShortcut::CloseWindow => {
                self.close_focused_window();
            }
            CompositorShortcut::MediaPlayPause => {
                std::thread::spawn(|| {
                    let _ = futures_lite::future::block_on(
                        rage_sys::dbus_clients::send_mpris_command("PlayPause"),
                    );
                });
            }
            CompositorShortcut::MediaNext => {
                std::thread::spawn(|| {
                    let _ = futures_lite::future::block_on(
                        rage_sys::dbus_clients::send_mpris_command("Next"),
                    );
                });
            }
            CompositorShortcut::MediaPrev => {
                std::thread::spawn(|| {
                    let _ = futures_lite::future::block_on(
                        rage_sys::dbus_clients::send_mpris_command("Previous"),
                    );
                });
            }
            CompositorShortcut::SwitchVt(_) => {}
        }
    }

    fn icon_for_app_id(&self, app_id: Option<&str>) -> Option<String> {
        let id = app_id?;
        self.shell
            .apps
            .iter()
            .find(|e| {
                matches_app_id(Some(&e.id), id)
                    || e.startup_wm_class
                        .as_deref()
                        .is_some_and(|w| matches_app_id(Some(w), id))
            })
            .and_then(|e| e.icon.clone())
    }

    fn collect_switcher_entries(&self) -> Vec<SwitcherEntry> {
        let mut entries = Vec::new();
        for w in self.space.elements().rev() {
            let Some(key) = window_key(w) else {
                continue;
            };
            let (title_opt, app_id) = window_title_and_app_id(w);
            let title = title_opt
                .or_else(|| app_id.clone())
                .unwrap_or_else(|| "Window".into());
            let icon = self.icon_for_app_id(app_id.as_deref());
            entries.push(SwitcherEntry {
                window_key: key,
                title,
                app_id,
                icon,
                minimized: false,
            });
        }
        for w in &self.minimized_windows {
            let Some(key) = window_key(w) else {
                continue;
            };
            let ws = self.window_workspaces.get(&key).copied().unwrap_or(self.active_workspace);
            if ws != self.active_workspace {
                continue;
            }
            let (title_opt, app_id) = window_title_and_app_id(w);
            let title = title_opt
                .or_else(|| app_id.clone())
                .unwrap_or_else(|| "Window".into());
            let icon = self.icon_for_app_id(app_id.as_deref());
            entries.push(SwitcherEntry {
                window_key: key,
                title,
                app_id,
                icon,
                minimized: true,
            });
        }
        entries
    }

    /// Opens or advances the visual `Alt+Tab` / `Alt+Shift+Tab` window switcher.
    pub fn trigger_window_switcher(&mut self, reverse: bool, _serial: Serial) {
        if self.session_locked || self.greeter_mode {
            return;
        }
        if self.shell.overlay == ActiveOverlay::WindowSwitcher {
            self.shell.step_window_switcher(reverse);
            return;
        }
        let entries = self.collect_switcher_entries();
        if !entries.is_empty() {
            self.shell.open_window_switcher(entries, reverse);
        }
    }

    /// Commits the highlighted `WindowSwitcher` selection when `Alt` is released or confirmed.
    pub fn commit_window_switcher(&mut self, serial: Serial) {
        if let Some(key) = self.shell.take_switcher_commit() {
            self.focus_window_by_key(key, serial);
        }
    }

    /// Focuses/unminimizes any window matching `key`, switching workspaces if needed.
    pub fn focus_window_by_key(&mut self, key: u64, serial: Serial) {
        if self.session_locked {
            return;
        }
        if let Some(target_ws) = self.window_workspaces.get(&key).copied() {
            if target_ws != self.active_workspace && target_ws < WORKSPACE_COUNT {
                self.switch_workspace(target_ws, serial);
            }
        }
        let mapped = self
            .space
            .elements()
            .find(|w| window_key(w) == Some(key))
            .cloned();
        if let Some(w) = mapped {
            self.activate_window(&w, serial);
            self.sync_shell_windows();
            return;
        }
        if let Some(idx) = self.minimized_windows.iter().position(|w| window_key(w) == Some(key)) {
            let w = self.minimized_windows.remove(idx);
            let top = self.theme.shell.topbar_height;
            let restore_loc = self
                .pre_minimize_loc
                .remove(&key)
                .unwrap_or_else(|| (72, top + 24).into());
            if let Some(x11) = w.x11_surface() {
                let _ = x11.set_suspended(false);
                let _ = x11.set_mapped(true);
            }
            self.space.map_element(w.clone(), restore_loc, false);
            let target_sz = w.geometry().size;
            if target_sz.w > 0 && target_sz.h > 0 {
                self.queue_window_minimize_anim(&w, Rectangle::new(restore_loc, target_sz), true);
            }
            self.activate_window(&w, serial);
            self.sync_shell_windows();
        }
    }

    pub fn close_window_by_key(&mut self, key: u64) {
        let target = self
            .space
            .elements()
            .chain(self.minimized_windows.iter())
            .find(|w| window_key(w) == Some(key))
            .cloned();
        if let Some(w) = target {
            self.ping_window(&w);
            close_window(&w);
        }
    }

    pub fn workspace_window_counts(&self) -> [usize; WORKSPACE_COUNT] {
        let mut counts = [0usize; WORKSPACE_COUNT];
        counts[self.active_workspace] = self.space.elements().count();
        for (ws, list) in &self.workspace_hidden {
            if *ws < WORKSPACE_COUNT && *ws != self.active_workspace {
                counts[*ws] = list.len();
            }
        }
        for w in &self.minimized_windows {
            let ws = window_key(w)
                .and_then(|k| self.window_workspaces.get(&k).copied())
                .unwrap_or(self.active_workspace);
            if ws < WORKSPACE_COUNT {
                counts[ws] += 1;
            }
        }
        counts
    }

    pub fn build_overview_cards(&self) -> Vec<OverviewCard> {
        let mut cards = Vec::new();
        for w in self.space.elements().rev() {
            let Some(key) = window_key(w) else {
                continue;
            };
            let (title_opt, app_id) = window_title_and_app_id(w);
            let title = title_opt.unwrap_or_else(|| "Untitled".into());
            let app_name = crate::shell::resolve_focused_app_name(
                &title,
                app_id.as_deref(),
                &self.shell.apps,
            );
            let icon = self.icon_for_app_id(app_id.as_deref());
            cards.push(OverviewCard {
                window_key: key,
                title,
                app_name,
                app_id,
                icon,
                minimized: false,
            });
        }
        for w in &self.minimized_windows {
            let Some(key) = window_key(w) else {
                continue;
            };
            let ws = self.window_workspaces.get(&key).copied().unwrap_or(self.active_workspace);
            if ws != self.active_workspace {
                continue;
            }
            let (title_opt, app_id) = window_title_and_app_id(w);
            let title = title_opt.unwrap_or_else(|| "Untitled".into());
            let app_name = crate::shell::resolve_focused_app_name(
                &title,
                app_id.as_deref(),
                &self.shell.apps,
            );
            let icon = self.icon_for_app_id(app_id.as_deref());
            cards.push(OverviewCard {
                window_key: key,
                title,
                app_name,
                app_id,
                icon,
                minimized: true,
            });
        }
        cards
    }

    pub fn open_overview(&mut self) {
        if self.session_locked || self.greeter_mode {
            return;
        }
        let counts = self.workspace_window_counts();
        let cards = self.build_overview_cards();
        self.shell.open_overview(self.active_workspace, counts, cards);
    }

    pub fn toggle_overview(&mut self) {
        if self.shell.overlay == ActiveOverlay::Overview {
            self.shell.toggle_overlay(ActiveOverlay::Overview);
        } else {
            self.open_overview();
        }
    }

    /// Switches virtual workspace (`0..4`), parking current workspace windows offscreen and restoring target's.
    pub fn switch_workspace(&mut self, target: usize, serial: Serial) {
        if self.session_locked || self.greeter_mode || target >= WORKSPACE_COUNT {
            return;
        }
        if target == self.active_workspace {
            if self.shell.overlay == ActiveOverlay::Overview {
                let counts = self.workspace_window_counts();
                let cards = self.build_overview_cards();
                self.shell.refresh_overview(target, counts, cards);
            }
            return;
        }
        if !self.show_desktop_saved.is_empty() {
            self.toggle_show_desktop(serial);
        }
        let prev = self.active_workspace;
        let current_mapped: Vec<Window> = self.space.elements().cloned().collect();
        let mut parked = Vec::with_capacity(current_mapped.len());
        for w in current_mapped {
            let loc = self.space.element_location(&w).unwrap_or((48, 56).into());
            if let Some(key) = window_key(&w) {
                self.window_workspaces.insert(key, prev);
            }
            self.space.unmap_elem(&w);
            parked.push((w, loc));
        }
        self.workspace_hidden.insert(prev, parked.clone());
        self.active_workspace = target;

        if let Some(restored) = self.workspace_hidden.remove(&target) {
            for (w, loc) in restored {
                self.space.map_element(w, loc, false);
            }
        }
        if !self.greeter_mode && prev != target {
            self.workspace_slide = Some(crate::state::WorkspaceSlideAnim {
                direction: if target > prev { 1 } else { -1 },
                prev_windows: parked,
                started: Instant::now(),
                duration: std::time::Duration::from_millis(220),
            });
        }
        self.focus_top_window(serial);
        self.sync_shell_windows();
        let counts = self.workspace_window_counts();
        self.shell.set_active_workspace(target, counts);
        if self.shell.overlay == ActiveOverlay::Overview {
            let cards = self.build_overview_cards();
            self.shell.refresh_overview(target, counts, cards);
        } else {
            self.shell
                .show_workspace_osd(target, WORKSPACE_COUNT, false);
        }
        self.shell.mark_backdrop_dirty();
    }

    pub fn move_focused_window_to_workspace(&mut self, target: usize, serial: Serial) {
        if self.session_locked || self.greeter_mode || target >= WORKSPACE_COUNT || target == self.active_workspace {
            return;
        }
        let Some(window) = self.focused_window() else {
            return;
        };
        let loc = self.space.element_location(&window).unwrap_or((64, 56).into());
        if let Some(key) = window_key(&window) {
            self.window_workspaces.insert(key, target);
        }
        self.space.unmap_elem(&window);
        self.workspace_hidden
            .entry(target)
            .or_default()
            .push((window, loc));
        self.focus_top_window(serial);
        self.sync_shell_windows();
        let counts = self.workspace_window_counts();
        self.shell.set_active_workspace(self.active_workspace, counts);
        self.shell.show_workspace_osd(target, WORKSPACE_COUNT, true);
    }

    /// Toggles "Show Desktop": hides mapped windows cleanly or restores the saved set.
    pub fn toggle_show_desktop(&mut self, serial: Serial) {
        if self.session_locked || self.greeter_mode {
            return;
        }
        if !self.show_desktop_saved.is_empty() {
            let saved = std::mem::take(&mut self.show_desktop_saved);
            for (w, loc) in saved {
                self.space.map_element(w, loc, false);
            }
            self.focus_top_window(serial);
            self.sync_shell_windows();
            self.shell.mark_backdrop_dirty();
            return;
        }
        let mapped: Vec<Window> = self.space.elements().cloned().collect();
        if mapped.is_empty() {
            return;
        }
        for w in mapped {
            let loc = self.space.element_location(&w).unwrap_or((48, 56).into());
            self.space.unmap_elem(&w);
            self.show_desktop_saved.push((w, loc));
        }
        if let Some(kbd) = self.seat.get_keyboard() {
            kbd.set_focus(self, None, serial);
        }
        self.sync_shell_windows();
        self.shell.mark_backdrop_dirty();
    }

    pub fn set_compositor_clipboard(&mut self, text: String) {
        self.shell.push_clipboard_entry(text.clone());
        self.compositor_clipboard_payload = Some(text);
        set_data_device_selection(
            &self.display_handle,
            &self.seat,
            vec!["text/plain;charset=utf-8".into(), "text/plain".into()],
            (),
        );
        self.shell
            .show_osd(rage_ui::IconKind::Info, "Copied to Clipboard", None);
    }

    pub fn ping_window(&mut self, window: &Window) {
        let Some(tl) = window.toplevel() else {
            return;
        };
        let client = tl.client();
        if !client.alive() || self.pending_pings.iter().any(|(c, _, _, _, _)| c == &client) {
            return;
        }
        let Some(key) = window_key(window) else {
            return;
        };
        let (title_opt, app_id) = window_title_and_app_id(window);
        let title = crate::shell::resolve_focused_app_name(
            title_opt.as_deref().unwrap_or(""),
            app_id.as_deref(),
            &self.shell.apps,
        );
        let pid = self
            .display_handle
            .get_client(tl.wl_surface().id())
            .ok()
            .and_then(|c| c.get_credentials(&self.display_handle).ok())
            .map(|cred| cred.pid);
        let ping_serial = smithay::utils::SERIAL_COUNTER.next_serial();
        if client.send_ping(ping_serial).is_ok() {
            self.pending_pings
                .push((client, key, pid, title, Instant::now()));
        }
    }

    /// Services hot-corner triggers, deferred switcher/clipboard actions, and XDG ping timeouts.
    pub fn poll_wm_watchdog(&mut self, serial: Serial) {
        if let Some(corner) = self.shell.take_hot_corner_trigger() {
            match corner {
                HotCorner::TopLeft => self.toggle_overview(),
                HotCorner::BottomRight => self.toggle_show_desktop(serial),
            }
        }
        if let Some(key) = self.shell.pending_focus_window_key.take() {
            self.focus_window_by_key(key, serial);
        }
        if let Some(text) = self.shell.pending_clipboard_select.take() {
            self.set_compositor_clipboard(text);
        }

        self.pending_pings.retain(|(c, _, _, _, _)| c.alive());
        let now = Instant::now();
        if !self.session_locked
            && !self.greeter_mode
            && self.shell.overlay == ActiveOverlay::None
        {
            if let Some((_, key, pid, title, sent)) = self.pending_pings.first() {
                if now.duration_since(*sent) >= Duration::from_secs(5) {
                    self.shell.show_not_responding(NotRespondingState {
                        window_key: *key,
                        pid: *pid,
                        title: title.clone(),
                    });
                }
            }
        }
        if now.duration_since(self.last_ping_sweep) >= Duration::from_secs(4) {
            self.last_ping_sweep = now;
            if !self.session_locked && !self.greeter_mode {
                if let Some(w) = self.focused_window() {
                    self.ping_window(&w);
                }
            }
        }
    }

    pub fn force_quit_window_by_key(&mut self, key: u64) {
        if let Some(pos) = self.pending_pings.iter().position(|(_, k, _, _, _)| *k == key) {
            let (client, _, pid_opt, _, _) = self.pending_pings.remove(pos);
            let _ = client.unresponsive();
            if let Some(pid) = pid_opt {
                if pid > 1 && pid != std::process::id() as i32 {
                    unsafe {
                        libc::kill(pid, libc::SIGKILL);
                    }
                }
            }
        }
        self.shell.dismiss_not_responding_for(key);
    }

    /// Dispatches 3-finger touchpad swipe gestures into Workspace switches, Overview, or Show Desktop.
    pub fn handle_swipe_gesture(&mut self, fingers: u32, dx: f64, dy: f64, cancelled: bool, serial: Serial) {
        if cancelled || fingers != 3 || self.session_locked || self.greeter_mode {
            return;
        }
        if dx.abs() >= dy.abs() && dx.abs() >= 60.0 {
            let next = if dx < 0.0 {
                (self.active_workspace + 1) % WORKSPACE_COUNT
            } else {
                (self.active_workspace + WORKSPACE_COUNT - 1) % WORKSPACE_COUNT
            };
            self.switch_workspace(next, serial);
        } else if dy.abs() >= 60.0 {
            if dy < 0.0 {
                if self.shell.overlay != ActiveOverlay::Overview {
                    self.open_overview();
                }
            } else if self.shell.overlay == ActiveOverlay::Overview {
                self.shell.toggle_overlay(ActiveOverlay::Overview);
            } else {
                self.toggle_show_desktop(serial);
            }
        }
    }

    /// Cycles focus directly to the next mapped window.
    #[allow(dead_code)]
    pub fn cycle_next_window(&mut self, serial: Serial) {
        if self.session_locked {
            return;
        }
        let Some(bottom) = self.space.elements().next().cloned() else {
            return;
        };
        self.activate_window(&bottom, serial);
        self.sync_shell_windows();
    }

    /// Sends pending frame callbacks to all mapped windows.
    pub fn send_frame_callbacks(&self, output: &Output, elapsed_ms: u32) {
        for window in self.space.elements() {
            window.send_frame(
                output,
                std::time::Duration::from_millis(elapsed_ms as u64),
                None,
                |_, _| Some(output.clone()),
            );
        }
    }

    /// Collects pending `wp_presentation_feedback` callbacks across mapped windows for `output`.
    pub fn take_presentation_feedback(
        &self,
        output: &Output,
        render_element_states: &RenderElementStates,
    ) -> OutputPresentationFeedback {
        let mut feedback = OutputPresentationFeedback::new(output);
        for window in self.space.elements() {
            window.take_presentation_feedback(
                &mut feedback,
                |_, _| Some(output.clone()),
                |surface, _| {
                    surface_presentation_feedback_flags_from_states(surface, render_element_states)
                },
            );
        }
        feedback
    }
}

/// Clamps pointer coordinates inside a confined logical window rectangle.
pub fn clamp_point_to_rect(
    pos: Point<f64, Logical>,
    rect: Rectangle<f64, Logical>,
) -> Point<f64, Logical> {
    let max_x = (rect.loc.x + rect.size.w - 1.0).max(rect.loc.x);
    let max_y = (rect.loc.y + rect.size.h - 1.0).max(rect.loc.y);
    Point::from((pos.x.clamp(rect.loc.x, max_x), pos.y.clamp(rect.loc.y, max_y)))
}

/// Clamps pointer coordinates to a surface's `zwp_confined_pointer_v1` region (or fallback bounds)
/// accounting for subsurface origin offsets.
pub(crate) fn clamp_point_to_constraint_region(
    point: Point<f64, Logical>,
    origin: Point<i32, Logical>,
    fallback_size: Size<i32, Logical>,
    region: Option<&smithay::wayland::compositor::RegionAttributes>,
) -> Point<f64, Logical> {
    use smithay::wayland::compositor::RectangleKind;

    let local = Point::from((point.x - origin.x as f64, point.y - origin.y as f64));
    if let Some(r) = region {
        let add_rects: Vec<&Rectangle<i32, Logical>> = r
            .rects
            .iter()
            .filter_map(|(kind, rect)| matches!(kind, RectangleKind::Add).then_some(rect))
            .collect();
        if !add_rects.is_empty() {
            if r.contains((local.x.floor() as i32, local.y.floor() as i32)) {
                return point;
            }
            let mut best_local = local;
            let mut best_dist = f64::INFINITY;
            for rect in add_rects {
                let candidate = clamp_point_to_rect(
                    local,
                    Rectangle::new(
                        Point::from((rect.loc.x as f64, rect.loc.y as f64)),
                        Size::from((rect.size.w as f64, rect.size.h as f64)),
                    ),
                );
                let dx = candidate.x - local.x;
                let dy = candidate.y - local.y;
                let dist = dx * dx + dy * dy;
                if dist < best_dist {
                    best_dist = dist;
                    best_local = candidate;
                }
            }
            return Point::from((
                best_local.x + origin.x as f64,
                best_local.y + origin.y as f64,
            ));
        }
    }
    clamp_point_to_rect(
        point,
        Rectangle::new(
            Point::from((origin.x as f64, origin.y as f64)),
            Size::from((fallback_size.w as f64, fallback_size.h as f64)),
        ),
    )
}

fn close_window(w: &Window) {
    if let Some(tl) = w.toplevel() {
        tl.send_close();
    } else if let Some(x11) = w.x11_surface() {
        let _ = x11.close();
    }
}

pub(crate) fn window_title_and_app_id(w: &Window) -> (Option<String>, Option<String>) {
    let mut out = (None, None);
    if let Some(tl) = w.toplevel() {
        with_states(tl.wl_surface(), |states| {
            if let Some(data) = states.data_map.get::<XdgToplevelSurfaceData>() {
                if let Ok(guard) = data.lock() {
                    out = (
                        guard.title.clone().or_else(|| guard.app_id.clone()),
                        guard.app_id.clone(),
                    );
                }
            }
        });
    } else if let Some(x11) = w.x11_surface() {
        let title = x11.title();
        let class = x11.class();
        let title_opt = (!title.trim().is_empty()).then_some(title);
        let class_opt = (!class.trim().is_empty()).then_some(class).or_else(|| {
            let inst = x11.instance();
            (!inst.trim().is_empty()).then_some(inst)
        });
        out = (title_opt.or_else(|| class_opt.clone()), class_opt);
    }
    out
}

pub(crate) fn window_key(w: &Window) -> Option<u64> {
    crate::state::window_key(w)
}

pub(crate) fn canonical_app_token(s: &str) -> String {
    let base = s
        .trim()
        .trim_end_matches(".desktop")
        .rsplit('.')
        .next()
        .unwrap_or(s)
        .to_ascii_lowercase();
    let stripped = base
        .strip_prefix("rage-")
        .or_else(|| base.strip_prefix("rage_"))
        .unwrap_or(&base);
    match stripped {
        "calc" | "calculator" => "calculator".to_string(),
        "chrome" | "google-chrome" | "google-chrome-stable" | "google_chrome" => {
            "googlechrome".to_string()
        }
        other => other
            .chars()
            .filter(|c| *c != '-' && *c != '_' && !c.is_ascii_whitespace())
            .collect(),
    }
}

pub(crate) fn app_ids_match(a: &str, b: &str) -> bool {
    if a.trim().is_empty() || b.trim().is_empty() {
        return false;
    }
    if a.eq_ignore_ascii_case(b) {
        return true;
    }
    let ca = canonical_app_token(a);
    let cb = canonical_app_token(b);
    !ca.is_empty() && ca == cb
}

pub(crate) fn matches_app_id(actual: Option<&str>, target: &str) -> bool {
    actual.is_some_and(|a| app_ids_match(a, target))
}

impl IdleInhibitHandler for RageState {
    fn inhibit(&mut self, surface: WlSurface) {
        if !self.idle_inhibitors.contains(&surface) {
            self.idle_inhibitors.push(surface);
        }
    }

    fn uninhibit(&mut self, surface: WlSurface) {
        self.idle_inhibitors.retain(|s| s != &surface);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowSnap {
    Left,
    Right,
    Maximize,
    Restore,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompositorShortcut {
    ToggleTheme,
    ToggleLauncher,
    ToggleControlCenter,
    ToggleLock,
    CycleWindow,
    CycleWindowPrev,
    ToggleOverview,
    ToggleShowDesktop,
    WorkspacePrev,
    WorkspaceNext,
    WorkspaceSwitch(usize),
    MoveWindowToWorkspace(usize),
    ToggleClipboard,
    CycleLayout,
    VolumeUp,
    VolumeDown,
    VolumeMute,
    BrightnessUp,
    BrightnessDown,
    SnapLeft,
    SnapRight,
    SnapMaximize,
    SnapRestore,
    OpenScreenshot,
    ScreenshotRegion,
    ScreenshotWindow,
    ScreenshotFull,
    CloseWindow,
    MediaPlayPause,
    MediaNext,
    MediaPrev,
    SwitchVt(i32),
}

/// Tracks modifier-only `Alt+Shift` chords so layout switching fires cleanly once on release,
/// ignores auto-repeats, and aborts whenever another key or modifier (`Alt+Shift+Tab`, `Ctrl+Alt+Shift`) is pressed.
#[derive(Debug, Default, Clone)]
pub struct LayoutSwitchTracker {
    alt_shift_armed: bool,
    alt_shift_tainted: bool,
    pressed_keys: std::collections::HashSet<u32>,
}

fn is_alt_key(sym: Keysym, raw_syms: &[Keysym]) -> bool {
    let matches_alt = |k: u32| -> bool {
        let ks: Keysym = k.into();
        sym == ks || raw_syms.contains(&ks)
    };
    matches_alt(keysyms::KEY_Alt_L)
        || matches_alt(keysyms::KEY_Alt_R)
        || matches_alt(keysyms::KEY_Meta_L)
        || matches_alt(keysyms::KEY_Meta_R)
}

fn is_shift_key(sym: Keysym, raw_syms: &[Keysym]) -> bool {
    let matches_shift = |k: u32| -> bool {
        let ks: Keysym = k.into();
        sym == ks || raw_syms.contains(&ks)
    };
    matches_shift(keysyms::KEY_Shift_L) || matches_shift(keysyms::KEY_Shift_R)
}

impl LayoutSwitchTracker {
    /// Updates chord state for a key event and returns `(is_repeat, trigger_cycle)`.
    pub fn process_key(
        &mut self,
        raw_keycode: u32,
        pressed: bool,
        modifiers: &ModifiersState,
        sym: Keysym,
        raw_syms: &[Keysym],
    ) -> (bool, bool) {
        let is_mod = is_alt_key(sym, raw_syms) || is_shift_key(sym, raw_syms);
        if pressed {
            let is_repeat = !self.pressed_keys.insert(raw_keycode);
            if is_mod {
                if modifiers.alt
                    && modifiers.shift
                    && !modifiers.ctrl
                    && !modifiers.logo
                    && !self.alt_shift_tainted
                {
                    self.alt_shift_armed = true;
                } else if modifiers.ctrl || modifiers.logo {
                    self.alt_shift_armed = false;
                    self.alt_shift_tainted = true;
                }
            } else {
                self.alt_shift_armed = false;
                if modifiers.alt || modifiers.shift {
                    self.alt_shift_tainted = true;
                }
            }
            (is_repeat, false)
        } else {
            self.pressed_keys.remove(&raw_keycode);
            let mut trigger = false;
            if self.alt_shift_armed && is_mod && !(modifiers.alt && modifiers.shift) {
                self.alt_shift_armed = false;
                self.alt_shift_tainted = true;
                trigger = true;
            }
            if !modifiers.alt && !modifiers.shift {
                self.alt_shift_armed = false;
                self.alt_shift_tainted = false;
            }
            (false, trigger)
        }
    }
}

/// Returns `true` for global compositor shortcuts allowed to fire repeatedly while held.
pub fn allows_repeat(shortcut: CompositorShortcut) -> bool {
    matches!(
        shortcut,
        CompositorShortcut::VolumeUp
            | CompositorShortcut::VolumeDown
            | CompositorShortcut::BrightnessUp
            | CompositorShortcut::BrightnessDown
            | CompositorShortcut::CycleWindow
            | CompositorShortcut::CycleWindowPrev
    )
}

/// Classifies global compositor shortcuts uniformly for both winit and DRM backends.
/// Checks both `sym` and layout-independent `raw_syms` so shortcuts work on non-Latin (e.g. RU) layouts.
pub fn classify_shortcut(
    modifiers: &ModifiersState,
    sym: Keysym,
    raw_syms: &[Keysym],
) -> Option<CompositorShortcut> {
    let has = |k: u32| -> bool {
        let ks: Keysym = k.into();
        sym == ks || raw_syms.contains(&ks)
    };
    if modifiers.ctrl && modifiers.alt {
        let vt_keys = [
            (keysyms::KEY_XF86Switch_VT_1, keysyms::KEY_F1, 1),
            (keysyms::KEY_XF86Switch_VT_2, keysyms::KEY_F2, 2),
            (keysyms::KEY_XF86Switch_VT_3, keysyms::KEY_F3, 3),
            (keysyms::KEY_XF86Switch_VT_4, keysyms::KEY_F4, 4),
            (keysyms::KEY_XF86Switch_VT_5, keysyms::KEY_F5, 5),
            (keysyms::KEY_XF86Switch_VT_6, keysyms::KEY_F6, 6),
            (keysyms::KEY_XF86Switch_VT_7, keysyms::KEY_F7, 7),
            (keysyms::KEY_XF86Switch_VT_8, keysyms::KEY_F8, 8),
        ];
        for (vt_sym, f_sym, vt) in vt_keys {
            if has(vt_sym) || has(f_sym) {
                return Some(CompositorShortcut::SwitchVt(vt));
            }
        }
    }
    if has(keysyms::KEY_XF86AudioRaiseVolume) {
        return Some(CompositorShortcut::VolumeUp);
    }
    if has(keysyms::KEY_XF86AudioLowerVolume) {
        return Some(CompositorShortcut::VolumeDown);
    }
    if has(keysyms::KEY_XF86AudioMute) {
        return Some(CompositorShortcut::VolumeMute);
    }
    if has(keysyms::KEY_XF86AudioPlay) || has(keysyms::KEY_XF86AudioPause) {
        return Some(CompositorShortcut::MediaPlayPause);
    }
    if has(keysyms::KEY_XF86AudioNext) {
        return Some(CompositorShortcut::MediaNext);
    }
    if has(keysyms::KEY_XF86AudioPrev) {
        return Some(CompositorShortcut::MediaPrev);
    }
    if has(keysyms::KEY_XF86MonBrightnessUp) {
        return Some(CompositorShortcut::BrightnessUp);
    }
    if has(keysyms::KEY_XF86MonBrightnessDown) {
        return Some(CompositorShortcut::BrightnessDown);
    }
    if has(keysyms::KEY_Print) {
        if modifiers.shift {
            return Some(CompositorShortcut::ScreenshotRegion);
        }
        if modifiers.alt {
            return Some(CompositorShortcut::ScreenshotWindow);
        }
        if modifiers.ctrl {
            return Some(CompositorShortcut::ScreenshotFull);
        }
        return Some(CompositorShortcut::OpenScreenshot);
    }
    if modifiers.alt && has(keysyms::KEY_F4) {
        return Some(CompositorShortcut::CloseWindow);
    }
    if modifiers.logo {
        if modifiers.shift && (has(keysyms::KEY_s) || has(keysyms::KEY_S)) {
            return Some(CompositorShortcut::ScreenshotRegion);
        }
        if has(keysyms::KEY_q) || has(keysyms::KEY_Q) {
            return Some(CompositorShortcut::CloseWindow);
        }
        if modifiers.shift && (has(keysyms::KEY_t) || has(keysyms::KEY_T)) {
            return Some(CompositorShortcut::ToggleTheme);
        }
        if modifiers.shift && has(keysyms::KEY_space) {
            return Some(CompositorShortcut::CycleLayout);
        }
        if has(keysyms::KEY_space) {
            return Some(CompositorShortcut::ToggleLauncher);
        }
        if modifiers.shift && (has(keysyms::KEY_c) || has(keysyms::KEY_C)) {
            return Some(CompositorShortcut::ToggleControlCenter);
        }
        if has(keysyms::KEY_l) || has(keysyms::KEY_L) {
            return Some(CompositorShortcut::ToggleLock);
        }
        if has(keysyms::KEY_Tab) {
            return Some(CompositorShortcut::ToggleOverview);
        }
        if has(keysyms::KEY_w) || has(keysyms::KEY_W) {
            return Some(CompositorShortcut::ToggleOverview);
        }
        if has(keysyms::KEY_d) || has(keysyms::KEY_D) {
            return Some(CompositorShortcut::ToggleShowDesktop);
        }
        if has(keysyms::KEY_v) || has(keysyms::KEY_V) {
            return Some(CompositorShortcut::ToggleClipboard);
        }
        if modifiers.ctrl && has(keysyms::KEY_Left) {
            return Some(CompositorShortcut::WorkspacePrev);
        }
        if modifiers.ctrl && has(keysyms::KEY_Right) {
            return Some(CompositorShortcut::WorkspaceNext);
        }
        let ws_keys = [
            (keysyms::KEY_1, keysyms::KEY_exclam, 0usize),
            (keysyms::KEY_2, keysyms::KEY_at, 1usize),
            (keysyms::KEY_3, keysyms::KEY_numbersign, 2usize),
            (keysyms::KEY_4, keysyms::KEY_dollar, 3usize),
        ];
        for (k, sk, ws) in ws_keys {
            if has(k) || has(sk) {
                if modifiers.shift {
                    return Some(CompositorShortcut::MoveWindowToWorkspace(ws));
                }
                return Some(CompositorShortcut::WorkspaceSwitch(ws));
            }
        }
        if has(keysyms::KEY_Left) {
            return Some(CompositorShortcut::SnapLeft);
        }
        if has(keysyms::KEY_Right) {
            return Some(CompositorShortcut::SnapRight);
        }
        if has(keysyms::KEY_Up) {
            return Some(CompositorShortcut::SnapMaximize);
        }
        if has(keysyms::KEY_Down) {
            return Some(CompositorShortcut::SnapRestore);
        }
    }
    if modifiers.alt && (has(keysyms::KEY_ISO_Left_Tab) || (modifiers.shift && has(keysyms::KEY_Tab))) {
        return Some(CompositorShortcut::CycleWindowPrev);
    }
    if modifiers.alt && has(keysyms::KEY_Tab) {
        return Some(CompositorShortcut::CycleWindow);
    }
    if has(keysyms::KEY_ISO_Next_Group) {
        return Some(CompositorShortcut::CycleLayout);
    }
    None
}

impl smithay::wayland::dmabuf::DmabufHandler for RageState {
    fn dmabuf_state(&mut self) -> &mut smithay::wayland::dmabuf::DmabufState {
        &mut self.dmabuf_state
    }

    fn dmabuf_imported(
        &mut self,
        _global: &smithay::wayland::dmabuf::DmabufGlobal,
        dmabuf: smithay::backend::allocator::dmabuf::Dmabuf,
        notifier: smithay::wayland::dmabuf::ImportNotifier,
    ) {
        self.pending_dmabuf_imports.push((dmabuf, notifier));
    }
}

impl DrmSyncobjHandler for RageState {
    fn drm_syncobj_state(&mut self) -> Option<&mut DrmSyncobjState> {
        self.drm_syncobj_state.as_mut()
    }
}

impl PointerConstraintsHandler for RageState {
    fn new_constraint(&mut self, surface: &WlSurface, pointer: &PointerHandle<Self>) {
        if self.shell.overlay != ActiveOverlay::None || self.session_locked {
            return;
        }
        if pointer.current_focus().as_ref() == Some(surface) {
            with_pointer_constraint(surface, pointer, |constraint| {
                if let Some(c) = constraint {
                    c.activate();
                }
            });
        }
    }

    fn cursor_position_hint(
        &mut self,
        surface: &WlSurface,
        pointer: &PointerHandle<Self>,
        location: Point<f64, Logical>,
    ) {
        let active = with_pointer_constraint(surface, pointer, |c| c.is_some_and(|c| c.is_active()));
        if !active {
            return;
        }
        if let Some((origin, _)) = self.surface_global_origin(surface) {
            self.pointer_location =
                Point::from((origin.x as f64 + location.x, origin.y as f64 + location.y));
        }
    }
}

impl smithay::wayland::input_method::InputMethodHandler for RageState {
    fn new_popup(&mut self, _surface: smithay::wayland::input_method::PopupSurface) {}

    fn dismiss_popup(&mut self, _surface: smithay::wayland::input_method::PopupSurface) {}

    fn popup_repositioned(&mut self, _surface: smithay::wayland::input_method::PopupSurface) {}

    fn parent_geometry(&self, parent: &WlSurface) -> Rectangle<i32, Logical> {
        self.space
            .elements()
            .find(|w| w.wl_surface().is_some_and(|s| s.as_ref() == parent))
            .and_then(|w| self.space.element_geometry(w))
            .unwrap_or_default()
    }
}

delegate_compositor!(RageState);
smithay::delegate_dmabuf!(RageState);
delegate_drm_syncobj!(RageState);
delegate_presentation!(RageState);
delegate_pointer_constraints!(RageState);
delegate_relative_pointer!(RageState);
delegate_xdg_shell!(RageState);
delegate_xdg_decoration!(RageState);
delegate_layer_shell!(RageState);
delegate_fractional_scale!(RageState);
delegate_viewporter!(RageState);
delegate_xdg_activation!(RageState);
delegate_session_lock!(RageState);
delegate_shm!(RageState);
delegate_seat!(RageState);
delegate_data_device!(RageState);
delegate_primary_selection!(RageState);
delegate_cursor_shape!(RageState);
delegate_idle_inhibit!(RageState);
delegate_output!(RageState);
smithay::delegate_tablet_manager!(RageState);
smithay::delegate_pointer_gestures!(RageState);
smithay::delegate_text_input_manager!(RageState);
smithay::delegate_input_method_manager!(RageState);
smithay::delegate_virtual_keyboard_manager!(RageState);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_app_ids_across_desktop_prefixes_and_aliases() {
        assert!(matches_app_id(Some("org.rageos.Files"), "rage-files"));
        assert!(matches_app_id(Some("org.rageos.Terminal"), "rage-terminal"));
        assert!(matches_app_id(Some("org.rageos.Calculator"), "rage-calc"));
        assert!(matches_app_id(Some("Google-chrome"), "google-chrome"));
        assert!(matches_app_id(
            Some("google-chrome"),
            "google-chrome-stable.desktop"
        ));
        assert!(!matches_app_id(Some("org.rageos.Files"), "rage-terminal"));
        assert!(!matches_app_id(None, "rage-files"));
    }

    #[test]
    fn classifies_wm_switcher_workspace_overview_and_clipboard_shortcuts() {
        let mut mods = ModifiersState {
            alt: true,
            ..ModifiersState::default()
        };
        assert_eq!(
            classify_shortcut(&mods, keysyms::KEY_Tab.into(), &[]),
            Some(CompositorShortcut::CycleWindow)
        );
        mods.shift = true;
        assert_eq!(
            classify_shortcut(&mods, keysyms::KEY_Tab.into(), &[]),
            Some(CompositorShortcut::CycleWindowPrev)
        );

        mods = ModifiersState::default();
        mods.logo = true;
        assert_eq!(
            classify_shortcut(&mods, keysyms::KEY_Tab.into(), &[]),
            Some(CompositorShortcut::ToggleOverview)
        );
        assert_eq!(
            classify_shortcut(&mods, keysyms::KEY_d.into(), &[]),
            Some(CompositorShortcut::ToggleShowDesktop)
        );
        assert_eq!(
            classify_shortcut(&mods, keysyms::KEY_v.into(), &[]),
            Some(CompositorShortcut::ToggleClipboard)
        );
        assert_eq!(
            classify_shortcut(&mods, keysyms::KEY_Left.into(), &[]),
            Some(CompositorShortcut::SnapLeft)
        );
        assert_eq!(
            classify_shortcut(&mods, keysyms::KEY_2.into(), &[]),
            Some(CompositorShortcut::WorkspaceSwitch(1))
        );

        mods.shift = true;
        assert_eq!(
            classify_shortcut(&mods, keysyms::KEY_2.into(), &[]),
            Some(CompositorShortcut::MoveWindowToWorkspace(1))
        );

        mods.shift = false;
        mods.ctrl = true;
        assert_eq!(
            classify_shortcut(&mods, keysyms::KEY_Right.into(), &[]),
            Some(CompositorShortcut::WorkspaceNext)
        );
    }

    #[test]
    fn alt_shift_chord_switches_once_on_release_in_either_order() {
        let mut tracker = LayoutSwitchTracker::default();
        let alt_code = 64u32;
        let shift_code = 50u32;

        // 1) Alt down -> Shift down -> Shift repeat -> Shift up (trigger!) -> Alt up (no 2nd trigger)
        let mut mods = ModifiersState {
            alt: true,
            ..ModifiersState::default()
        };
        assert_eq!(
            tracker.process_key(alt_code, true, &mods, keysyms::KEY_Alt_L.into(), &[]),
            (false, false)
        );

        mods.shift = true;
        assert_eq!(
            tracker.process_key(
                shift_code,
                true,
                &mods,
                keysyms::KEY_Meta_L.into(),
                &[keysyms::KEY_Shift_L.into()]
            ),
            (false, false)
        );
        // Key auto-repeat on held Shift must not trigger and returns is_repeat=true.
        assert_eq!(
            tracker.process_key(shift_code, true, &mods, keysyms::KEY_Shift_L.into(), &[]),
            (true, false)
        );

        mods.shift = false;
        assert_eq!(
            tracker.process_key(shift_code, false, &mods, keysyms::KEY_Shift_L.into(), &[]),
            (false, true)
        );

        mods.alt = false;
        assert_eq!(
            tracker.process_key(alt_code, false, &mods, keysyms::KEY_Alt_L.into(), &[]),
            (false, false)
        );

        // 2) Reverse order: Shift down -> Alt down -> Alt up (trigger!) -> Shift up (no 2nd trigger)
        mods = ModifiersState {
            shift: true,
            ..ModifiersState::default()
        };
        assert_eq!(
            tracker.process_key(shift_code, true, &mods, keysyms::KEY_Shift_L.into(), &[]),
            (false, false)
        );
        mods.alt = true;
        assert_eq!(
            tracker.process_key(alt_code, true, &mods, keysyms::KEY_Meta_L.into(), &[keysyms::KEY_Alt_L.into()]),
            (false, false)
        );
        mods.alt = false;
        assert_eq!(
            tracker.process_key(alt_code, false, &mods, keysyms::KEY_Alt_L.into(), &[]),
            (false, true)
        );
        mods.shift = false;
        assert_eq!(
            tracker.process_key(shift_code, false, &mods, keysyms::KEY_Shift_L.into(), &[]),
            (false, false)
        );
    }

    #[test]
    fn alt_shift_chord_aborts_when_other_key_or_modifier_pressed() {
        let mut tracker = LayoutSwitchTracker::default();
        let alt_code = 64u32;
        let shift_code = 50u32;
        let tab_code = 23u32;

        // Alt+Shift+Tab (reverse window switcher) must never toggle layout on release.
        let mut mods = ModifiersState {
            alt: true,
            ..ModifiersState::default()
        };
        tracker.process_key(alt_code, true, &mods, keysyms::KEY_Alt_L.into(), &[]);
        mods.shift = true;
        tracker.process_key(shift_code, true, &mods, keysyms::KEY_Shift_L.into(), &[]);
        assert_eq!(
            tracker.process_key(tab_code, true, &mods, keysyms::KEY_ISO_Left_Tab.into(), &[]),
            (false, false)
        );
        tracker.process_key(tab_code, false, &mods, keysyms::KEY_ISO_Left_Tab.into(), &[]);
        mods.shift = false;
        assert_eq!(
            tracker.process_key(shift_code, false, &mods, keysyms::KEY_Shift_L.into(), &[]),
            (false, false)
        );
        mods.alt = false;
        assert_eq!(
            tracker.process_key(alt_code, false, &mods, keysyms::KEY_Alt_L.into(), &[]),
            (false, false)
        );

        // Ctrl+Alt+Shift or Super+Alt+Shift must abort cleanly.
        mods = ModifiersState {
            ctrl: true,
            alt: true,
            shift: true,
            ..ModifiersState::default()
        };
        tracker.process_key(alt_code, true, &mods, keysyms::KEY_Alt_L.into(), &[]);
        tracker.process_key(shift_code, true, &mods, keysyms::KEY_Shift_L.into(), &[]);
        mods.shift = false;
        assert_eq!(
            tracker.process_key(shift_code, false, &mods, keysyms::KEY_Shift_L.into(), &[]),
            (false, false)
        );
        mods.alt = false;
        mods.ctrl = false;
        assert_eq!(
            tracker.process_key(alt_code, false, &mods, keysyms::KEY_Alt_L.into(), &[]),
            (false, false)
        );

        // Super+Alt+Shift
        mods = ModifiersState {
            logo: true,
            alt: true,
            ..ModifiersState::default()
        };
        tracker.process_key(alt_code, true, &mods, keysyms::KEY_Alt_L.into(), &[]);
        mods.shift = true;
        tracker.process_key(shift_code, true, &mods, keysyms::KEY_Shift_L.into(), &[]);
        mods.shift = false;
        assert_eq!(
            tracker.process_key(shift_code, false, &mods, keysyms::KEY_Shift_L.into(), &[]),
            (false, false)
        );
    }

    #[test]
    fn super_shift_space_classifies_layout_and_blocks_repeat() {
        let mods = ModifiersState {
            logo: true,
            shift: true,
            ..ModifiersState::default()
        };
        assert_eq!(
            classify_shortcut(&mods, keysyms::KEY_space.into(), &[]),
            Some(CompositorShortcut::CycleLayout)
        );
        assert!(!allows_repeat(CompositorShortcut::CycleLayout));
        assert!(allows_repeat(CompositorShortcut::VolumeUp));

        // Pressing Alt+Shift itself no longer triggers on key press in classify_shortcut.
        let alt_shift = ModifiersState {
            alt: true,
            ..ModifiersState::default()
        };
        assert_eq!(
            classify_shortcut(&alt_shift, keysyms::KEY_Shift_L.into(), &[]),
            None
        );
    }

    #[test]
    fn new_toplevel_always_sends_initial_configure_and_active_click_is_noop() {
        use std::io::{Read, Write};
        use std::os::unix::net::UnixStream;
        use smithay::reexports::wayland_server::Display;

        fn push_msg(buf: &mut Vec<u8>, obj: u32, opcode: u16, words: &[u32]) {
            let size = ((2 + words.len()) * 4) as u32;
            buf.extend_from_slice(&obj.to_ne_bytes());
            buf.extend_from_slice(&((size << 16) | opcode as u32).to_ne_bytes());
            for w in words {
                buf.extend_from_slice(&w.to_ne_bytes());
            }
        }

        fn push_bind(buf: &mut Vec<u8>, registry: u32, name: u32, iface: &str, ver: u32, new_id: u32) {
            let bytes = iface.as_bytes();
            let str_len = (bytes.len() + 1) as u32;
            let pad_words = (str_len as usize).div_ceil(4);
            let size = ((2 + 4 + pad_words) * 4) as u32;
            buf.extend_from_slice(&registry.to_ne_bytes());
            buf.extend_from_slice(&(size << 16).to_ne_bytes());
            buf.extend_from_slice(&name.to_ne_bytes());
            buf.extend_from_slice(&str_len.to_ne_bytes());
            let mut sbuf = vec![0u8; pad_words * 4];
            sbuf[..bytes.len()].copy_from_slice(bytes);
            buf.extend_from_slice(&sbuf);
            buf.extend_from_slice(&ver.to_ne_bytes());
            buf.extend_from_slice(&new_id.to_ne_bytes());
        }

        fn read_packets(sock: &mut UnixStream) -> Vec<(u32, u16, Vec<u8>)> {
            sock.set_nonblocking(true).unwrap();
            let mut raw = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                match sock.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => raw.extend_from_slice(&chunk[..n]),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(e) => panic!("read error: {e}"),
                }
            }
            let mut packets = Vec::new();
            let mut off = 0;
            while off + 8 <= raw.len() {
                let obj = u32::from_ne_bytes(raw[off..off + 4].try_into().unwrap());
                let meta = u32::from_ne_bytes(raw[off + 4..off + 8].try_into().unwrap());
                let size = (meta >> 16) as usize;
                let opcode = (meta & 0xFFFF) as u16;
                assert!(size >= 8 && off + size <= raw.len());
                packets.push((obj, opcode, raw[off + 8..off + size].to_vec()));
                off += size;
            }
            packets
        }

        let mut display: Display<RageState> = Display::new().unwrap();
        let mut state = RageState::new(display.handle(), "test-seat");
        let _kbd = state.seat.add_keyboard(Default::default(), 200, 25).unwrap();
        let (server_sock, mut client_sock) = UnixStream::pair().unwrap();
        display
            .handle()
            .insert_client(server_sock, RageState::client_state_default())
            .unwrap();

        let mut req = Vec::new();
        push_msg(&mut req, 1, 1, &[2]); // wl_display.get_registry(2)
        push_msg(&mut req, 1, 0, &[3]); // wl_display.sync(3)
        client_sock.write_all(&req).unwrap();
        display.dispatch_clients(&mut state).unwrap();
        display.flush_clients().unwrap();

        let mut comp_global = None;
        let mut xdg_global = None;
        for (obj, op, payload) in read_packets(&mut client_sock) {
            if obj == 2 && op == 0 && payload.len() >= 12 {
                let name = u32::from_ne_bytes(payload[0..4].try_into().unwrap());
                let slen = u32::from_ne_bytes(payload[4..8].try_into().unwrap()) as usize;
                let iface = std::str::from_utf8(&payload[8..8 + slen - 1]).unwrap();
                let ver_off = 8 + ((slen + 3) & !3);
                let ver = u32::from_ne_bytes(payload[ver_off..ver_off + 4].try_into().unwrap());
                if iface == "wl_compositor" {
                    comp_global = Some((name, ver.min(5)));
                } else if iface == "xdg_wm_base" {
                    xdg_global = Some((name, ver.min(6)));
                }
            }
        }
        let (comp_name, comp_ver) = comp_global.expect("wl_compositor global");
        let (xdg_name, xdg_ver) = xdg_global.expect("xdg_wm_base global");

        // Bind globals & open Window 1
        req.clear();
        push_bind(&mut req, 2, comp_name, "wl_compositor", comp_ver, 4);
        push_bind(&mut req, 2, xdg_name, "xdg_wm_base", xdg_ver, 5);
        push_msg(&mut req, 4, 0, &[6]); // wl_compositor.create_surface(6)
        push_msg(&mut req, 5, 2, &[7, 6]); // xdg_wm_base.get_xdg_surface(7, 6)
        push_msg(&mut req, 7, 1, &[8]); // xdg_surface.get_toplevel(8)
        push_msg(&mut req, 6, 6, &[]); // wl_surface.commit()
        client_sock.write_all(&req).unwrap();
        display.dispatch_clients(&mut state).unwrap();
        display.flush_clients().unwrap();

        let pkts1 = read_packets(&mut client_sock);
        assert_eq!(state.space.elements().count(), 1, "pkts1={pkts1:?}");
        assert!(
            pkts1.iter().any(|(obj, op, _)| *obj == 7 && *op == 0),
            "expected initial xdg_surface#7.configure, got {pkts1:?}"
        );

        // Open Window 2
        req.clear();
        push_msg(&mut req, 4, 0, &[9]); // create_surface(9)
        push_msg(&mut req, 5, 2, &[10, 9]); // get_xdg_surface(10, 9)
        push_msg(&mut req, 10, 1, &[11]); // get_toplevel(11)
        push_msg(&mut req, 9, 6, &[]); // commit()
        client_sock.write_all(&req).unwrap();
        display.dispatch_clients(&mut state).unwrap();
        display.flush_clients().unwrap();

        assert_eq!(state.space.elements().count(), 2);
        let pkts2 = read_packets(&mut client_sock);
        assert!(
            pkts2.iter().any(|(obj, op, _)| *obj == 10 && *op == 0),
            "expected initial xdg_surface#10.configure, got {pkts2:?}"
        );
        assert!(
            pkts2.iter().any(|(obj, op, _)| *obj == 7 && *op == 0),
            "expected deactivation xdg_surface#7.configure, got {pkts2:?}"
        );

        // Re-activating already-active top window must not emit redundant configure
        let win2 = state.space.elements().last().unwrap().clone();
        state.activate_window(&win2, smithay::utils::SERIAL_COUNTER.next_serial());
        display.flush_clients().unwrap();
        let pkts_noop = read_packets(&mut client_sock);
        assert!(
            !pkts_noop.iter().any(|(obj, op, _)| (*obj == 7 || *obj == 10) && *op == 0),
            "unexpected configure on already-active window: {pkts_noop:?}"
        );
    }

    #[test]
    fn surface_under_accounts_for_nonzero_window_geometry_origin() {
        use std::io::Write;
        use std::os::unix::{
            io::AsRawFd,
            net::{SocketAddr, UnixStream},
        };
        use smithay::reexports::wayland_server::Display;

        fn push_msg(buf: &mut Vec<u8>, obj: u32, opcode: u16, words: &[u32]) {
            let size = ((2 + words.len()) * 4) as u32;
            buf.extend_from_slice(&obj.to_ne_bytes());
            buf.extend_from_slice(&((size << 16) | opcode as u32).to_ne_bytes());
            for w in words {
                buf.extend_from_slice(&w.to_ne_bytes());
            }
        }

        fn push_bind(buf: &mut Vec<u8>, registry: u32, name: u32, iface: &str, ver: u32, new_id: u32) {
            let bytes = iface.as_bytes();
            let str_len = (bytes.len() + 1) as u32;
            let pad_words = (str_len as usize).div_ceil(4);
            let size = ((2 + 4 + pad_words) * 4) as u32;
            buf.extend_from_slice(&registry.to_ne_bytes());
            buf.extend_from_slice(&(size << 16).to_ne_bytes());
            buf.extend_from_slice(&name.to_ne_bytes());
            buf.extend_from_slice(&str_len.to_ne_bytes());
            let mut sbuf = vec![0u8; pad_words * 4];
            sbuf[..bytes.len()].copy_from_slice(bytes);
            buf.extend_from_slice(&sbuf);
            buf.extend_from_slice(&ver.to_ne_bytes());
            buf.extend_from_slice(&new_id.to_ne_bytes());
        }

        fn send_with_fd(sock: &UnixStream, data: &[u8], fd: std::os::unix::io::RawFd) {
            let iov = [std::io::IoSlice::new(data)];
            let mut cbuf = [0u8; unsafe { libc::CMSG_SPACE(std::mem::size_of::<std::os::unix::io::RawFd>() as u32) } as usize];
            let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
            msg.msg_iov = iov.as_ptr() as *mut _;
            msg.msg_iovlen = 1;
            msg.msg_control = cbuf.as_mut_ptr() as *mut _;
            msg.msg_controllen = cbuf.len() as _;
            unsafe {
                let cmsg = libc::CMSG_FIRSTHDR(&msg);
                (*cmsg).cmsg_level = libc::SOL_SOCKET;
                (*cmsg).cmsg_type = libc::SCM_RIGHTS;
                (*cmsg).cmsg_len = libc::CMSG_LEN(std::mem::size_of::<std::os::unix::io::RawFd>() as u32) as _;
                std::ptr::copy_nonoverlapping(
                    &fd,
                    libc::CMSG_DATA(cmsg) as *mut std::os::unix::io::RawFd,
                    1,
                );
                assert!(libc::sendmsg(sock.as_raw_fd(), &msg, 0) > 0);
            }
        }

        fn read_packets(sock: &mut UnixStream) -> Vec<(u32, u16, Vec<u8>)> {
            use std::io::Read;
            sock.set_nonblocking(true).unwrap();
            let mut raw = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                match sock.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => raw.extend_from_slice(&chunk[..n]),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(e) => panic!("read error: {e}"),
                }
            }
            let mut packets = Vec::new();
            let mut off = 0;
            while off + 8 <= raw.len() {
                let obj = u32::from_ne_bytes(raw[off..off + 4].try_into().unwrap());
                let meta = u32::from_ne_bytes(raw[off + 4..off + 8].try_into().unwrap());
                let size = (meta >> 16) as usize;
                let opcode = (meta & 0xFFFF) as u16;
                packets.push((obj, opcode, raw[off + 8..off + size].to_vec()));
                off += size;
            }
            packets
        }
        let _ = std::mem::size_of::<SocketAddr>();

        let mut display: Display<RageState> = Display::new().unwrap();
        let mut state = RageState::new(display.handle(), "test-seat");
        let (server_sock, mut client_sock) = UnixStream::pair().unwrap();
        display
            .handle()
            .insert_client(server_sock, RageState::client_state_default())
            .unwrap();

        let mut req = Vec::new();
        push_msg(&mut req, 1, 1, &[2]); // get_registry(2)
        push_msg(&mut req, 1, 0, &[3]); // sync(3)
        client_sock.write_all(&req).unwrap();
        display.dispatch_clients(&mut state).unwrap();
        display.flush_clients().unwrap();

        let mut comp = None;
        let mut xdg = None;
        let mut shm = None;
        for (obj, op, payload) in read_packets(&mut client_sock) {
            if obj == 2 && op == 0 && payload.len() >= 12 {
                let name = u32::from_ne_bytes(payload[0..4].try_into().unwrap());
                let slen = u32::from_ne_bytes(payload[4..8].try_into().unwrap()) as usize;
                let iface = std::str::from_utf8(&payload[8..8 + slen - 1]).unwrap();
                let ver_off = 8 + ((slen + 3) & !3);
                let ver = u32::from_ne_bytes(payload[ver_off..ver_off + 4].try_into().unwrap());
                match iface {
                    "wl_compositor" => comp = Some((name, ver.min(5))),
                    "xdg_wm_base" => xdg = Some((name, ver.min(6))),
                    "wl_shm" => shm = Some((name, ver.min(1))),
                    _ => {}
                }
            }
        }
        let (cn, cv) = comp.unwrap();
        let (xn, xv) = xdg.unwrap();
        let (sn, sv) = shm.unwrap();

        req.clear();
        push_bind(&mut req, 2, cn, "wl_compositor", cv, 4);
        push_bind(&mut req, 2, xn, "xdg_wm_base", xv, 5);
        push_bind(&mut req, 2, sn, "wl_shm", sv, 6);
        push_msg(&mut req, 4, 0, &[7]); // create_surface(7)
        push_msg(&mut req, 5, 2, &[8, 7]); // get_xdg_surface(8, 7)
        push_msg(&mut req, 8, 1, &[9]); // get_toplevel(9)
        push_msg(&mut req, 7, 6, &[]); // commit()
        client_sock.write_all(&req).unwrap();
        display.dispatch_clients(&mut state).unwrap();
        display.flush_clients().unwrap();

        let mut cfg_serial = None;
        for (obj, op, payload) in read_packets(&mut client_sock) {
            if obj == 8 && op == 0 && payload.len() >= 4 {
                cfg_serial = Some(u32::from_ne_bytes(payload[0..4].try_into().unwrap()));
            }
        }
        let serial = cfg_serial.unwrap();

        // Create memfd-backed 200x120 shm buffer so surface has an active buffer & input region.
        let fd = unsafe { libc::memfd_create(c"rage-test-shm".as_ptr(), 0) };
        assert!(fd >= 0);
        let shm_size = 200 * 120 * 4;
        assert_eq!(unsafe { libc::ftruncate(fd, shm_size) }, 0);
        req.clear();
        // wl_shm.create_pool(10, fd, shm_size) -> opcode 0
        push_msg(&mut req, 6, 0, &[10, shm_size as u32]);
        send_with_fd(&client_sock, &req, fd);
        unsafe { libc::close(fd) };

        req.clear();
        // wl_shm_pool.create_buffer(11, offset=0, w=200, h=120, stride=800, format=0(argb8888)) -> opcode 0
        push_msg(&mut req, 10, 0, &[11, 0, 200, 120, 800, 0]);
        push_msg(&mut req, 8, 4, &[serial]); // ack_configure
        push_msg(&mut req, 8, 3, &[24, 18, 150, 90]); // set_window_geometry(24, 18, 150, 90)
        push_msg(&mut req, 7, 1, &[11, 0, 0]); // attach(11, 0, 0)
        push_msg(&mut req, 7, 6, &[]); // commit()
        client_sock.write_all(&req).unwrap();
        display.dispatch_clients(&mut state).unwrap();

        let win = state.space.elements().last().unwrap().clone();
        state.space.map_element(win.clone(), (100, 100), false);
        state.space.refresh();

        // Surface renders at render_loc = (100 - 24, 100 - 18) = (76, 82).
        // Clicking in the CSD shadow margin (80, 86) must hit the surface with origin (76, 82),
        // whereas old buggy code missed x < 100 / y < 100 completely!
        let (hit_surf, origin) = state
            .surface_under(Point::from((80.0, 86.0)))
            .expect("surface_under must hit CSD margin at render_loc");
        assert_eq!(hit_surf, win.wl_surface().unwrap().as_ref().clone());
        assert_eq!(origin, Point::from((76, 82)));
    }

    #[test]
    fn popup_constraint_keeps_popups_above_visible_dock_and_relaxes_when_hidden() {
        use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_positioner::{
            Anchor, ConstraintAdjustment, Gravity,
        };

        let win_loc = Point::from((120, 80));
        let out_sz = Size::from((1280, 800));
        let dock_y = 724;
        let topbar_h = 28;

        let visible_target =
            compute_popup_constraint_rect(win_loc, out_sz, topbar_h, dock_y, false, false);
        assert_eq!(visible_target.loc.y + win_loc.y, topbar_h);
        assert_eq!(
            visible_target.loc.y + visible_target.size.h + win_loc.y,
            dock_y - 4
        );

        let hidden_target =
            compute_popup_constraint_rect(win_loc, out_sz, topbar_h, dock_y, false, true);
        assert_eq!(
            hidden_target.loc.y + hidden_target.size.h + win_loc.y,
            out_sz.h - 4
        );

        let mut pos = PositionerState {
            rect_size: Size::from((220, 260)),
            anchor_rect: Rectangle::new((180, 560).into(), (1, 1).into()),
            anchor_edges: Anchor::TopLeft,
            gravity: Gravity::BottomRight,
            ..PositionerState::default()
        };
        pos.constraint_adjustment =
            ConstraintAdjustment::FlipY | ConstraintAdjustment::SlideY;

        let geo_flipped = constrain_popup_geometry(&pos, visible_target);
        let screen_top = geo_flipped.loc.y + win_loc.y;
        let screen_bottom = screen_top + geo_flipped.size.h;
        assert!(screen_top >= topbar_h, "popup top {screen_top} overlapped topbar");
        assert!(
            screen_bottom <= dock_y - 4,
            "popup bottom {screen_bottom} dropped under dock at {dock_y}"
        );

        // Even without SlideY/FlipY flags, safety clamp prevents slipping under Dock.
        pos.constraint_adjustment = ConstraintAdjustment::empty();
        let geo_clamped = constrain_popup_geometry(&pos, visible_target);
        let clamped_bottom = geo_clamped.loc.y + geo_clamped.size.h + win_loc.y;
        assert!(
            clamped_bottom <= dock_y - 4,
            "unconstrained popup bottom {clamped_bottom} still dropped under dock at {dock_y}"
        );
    }

    #[test]
    fn xdg_activation_blocks_background_unsolicited_focus_stealing() {
        // Background app calling QApplication::alert() (no serial, unfocused) is rejected.
        assert!(!allow_xdg_activation_token(false, false, false, false));
        // Background app replaying an old serial while another window is focused is rejected.
        assert!(!allow_xdg_activation_token(false, false, true, false));
        // Focused app without an input serial (programmatic self-alert) is rejected.
        assert!(!allow_xdg_activation_token(false, false, false, true));
        // Focused app launching or raising with a valid input serial is allowed.
        assert!(allow_xdg_activation_token(false, false, true, true));
        // Shell tray click / notification action grace allows external activation when unlocked,
        // but never while session is locked.
        assert!(allow_xdg_activation_token(false, true, false, false));
        assert!(!allow_xdg_activation_token(true, true, true, true));

        // Activation requests enforce lock state and token TTL.
        assert!(allow_xdg_activation_request(false, Duration::from_secs(2)));
        assert!(!allow_xdg_activation_request(false, Duration::from_secs(11)));
        assert!(!allow_xdg_activation_request(true, Duration::from_secs(1)));
    }

    #[test]
    fn clamps_confined_pointer_points_within_surface_bounds() {
        let rect = Rectangle::new(Point::from((100.0, 50.0)), Size::from((800.0, 600.0)));
        assert_eq!(
            clamp_point_to_rect(Point::from((500.0, 300.0)), rect),
            Point::from((500.0, 300.0))
        );
        assert_eq!(
            clamp_point_to_rect(Point::from((0.0, 10.0)), rect),
            Point::from((100.0, 50.0))
        );
        assert_eq!(
            clamp_point_to_rect(Point::from((1200.0, 900.0)), rect),
            Point::from((899.0, 649.0))
        );
    }

    #[test]
    fn xdg_decoration_prefers_ssd_except_explicit_csd_or_greeter() {
        use zxdg_toplevel_decoration_v1::Mode;
        assert_eq!(resolve_xdg_decoration_mode(None, false), Mode::ServerSide);
        assert_eq!(
            resolve_xdg_decoration_mode(Some(Mode::ServerSide), false),
            Mode::ServerSide
        );
        assert_eq!(
            resolve_xdg_decoration_mode(Some(Mode::ClientSide), false),
            Mode::ClientSide
        );
        assert_eq!(resolve_xdg_decoration_mode(None, true), Mode::ClientSide);
        assert_eq!(
            resolve_xdg_decoration_mode(Some(Mode::ServerSide), true),
            Mode::ClientSide
        );
    }

    #[test]
    fn workspace_slide_and_delayed_open_anim_tick_cleanly() {
        use smithay::reexports::wayland_server::Display;

        let display: Display<RageState> = Display::new().unwrap();
        let mut state = RageState::new(display.handle(), "rage-test-ws");
        state.switch_workspace(2, smithay::utils::SERIAL_COUNTER.next_serial());
        assert_eq!(state.active_workspace, 2);
        let slide = state.workspace_slide.as_ref().expect("slide must be active");
        assert_eq!(slide.direction, 1);

        assert!(state.tick_window_animations());
        assert!(state.shell.will_update_backdrop());

        if let Some(s) = &mut state.workspace_slide {
            s.started = Instant::now() - Duration::from_secs(1);
        }
        assert!(state.tick_window_animations());
        assert!(state.workspace_slide.is_none());
        assert!(!state.tick_window_animations());
    }

    #[test]
    fn multi_output_work_area_popup_bounds_and_shell_view_switching() {
        use smithay::{
            output::{Mode, Output, PhysicalProperties, Scale, Subpixel},
            reexports::wayland_server::Display,
        };

        let display: Display<RageState> = Display::new().unwrap();
        let mut state = RageState::new(display.handle(), "rage-test-multi");

        let out1 = Output::new(
            "DP-1".to_string(),
            PhysicalProperties {
                size: (600, 340).into(),
                subpixel: Subpixel::Unknown,
                make: "RageOS".into(),
                model: "Monitor 1".into(),
            },
        );
        out1.change_current_state(
            Some(Mode { size: (1920, 1080).into(), refresh: 60_000 }),
            None,
            Some(Scale::Fractional(1.0)),
            Some((0, 0).into()),
        );
        state.space.map_output(&out1, (0, 0));

        let out2 = Output::new(
            "HDMI-A-1".to_string(),
            PhysicalProperties {
                size: (600, 340).into(),
                subpixel: Subpixel::Unknown,
                make: "RageOS".into(),
                model: "Monitor 2".into(),
            },
        );
        out2.change_current_state(
            Some(Mode { size: (2560, 1440).into(), refresh: 60_000 }),
            None,
            Some(Scale::Fractional(1.0)),
            Some((1920, 0).into()),
        );
        state.space.map_output(&out2, (1920, 0));

        state.shell.sync_output("DP-1", (1920, 1080).into(), 1.0, true, 1, None, &state.theme);
        state.shell.sync_output("HDMI-A-1", (2560, 1440).into(), 1.0, false, 1, None, &state.theme);
        assert_eq!(state.shell.active_output, "DP-1");
        assert_eq!(state.shell.output_size, Size::from((1920, 1080)));

        let w1 = state.work_area_for_output(&out1);
        let w2 = state.work_area_for_output(&out2);
        assert_eq!(w1.loc.x, 0);
        assert_eq!(w1.size.w, 1920);
        assert_eq!(w2.loc.x, 1920);
        assert_eq!(w2.size.w, 2560);
        assert!(w2.size.h > w1.size.h);

        // Switching pointer/active output moves ShellState layout to HDMI-A-1 while preserving DP-1 view.
        assert!(state.shell.set_active_output("HDMI-A-1", &state.theme));
        assert_eq!(state.shell.output_size, Size::from((2560, 1440)));
        assert_eq!(state.shell.outputs.get("DP-1").map(|v| v.size), Some(Size::from((1920, 1080))));

        // Popup constraint for window on monitor 2 stays local to (0..2560) even when global win_loc >= 1920.
        let win_global_x = 1970;
        let rel_win_loc = Point::from((win_global_x - 1920, 80));
        let popup_rect = compute_popup_constraint_rect(
            rel_win_loc,
            (2560, 1440).into(),
            state.theme.shell.topbar_height,
            1440,
            false,
            true,
        );
        assert_eq!(popup_rect.size.w, 2560);
        assert_eq!(popup_rect.loc.x, -50);

        // Removing active HDMI-A-1 migrates active_output cleanly back to DP-1.
        state.shell.remove_output("HDMI-A-1", &state.theme);
        assert_eq!(state.shell.active_output, "DP-1");
        assert_eq!(state.shell.output_size, Size::from((1920, 1080)));
    }

    #[test]
    fn clamp_point_to_constraint_region_respects_custom_region_and_subsurface_origin() {
        use smithay::wayland::compositor::{RectangleKind, RegionAttributes};

        let origin = Point::from((200, 100));
        let fallback_size = Size::from((800, 600));
        let region = RegionAttributes {
            rects: vec![
                (RectangleKind::Add, Rectangle::new((50, 40).into(), (100, 80).into())),
                (RectangleKind::Add, Rectangle::new((300, 200).into(), (120, 90).into())),
            ],
        };

        // Inside first region rect in global coords (200 + 80 = 280, 100 + 60 = 160).
        let inside = Point::from((280.0, 160.0));
        assert_eq!(
            clamp_point_to_constraint_region(inside, origin, fallback_size, Some(&region)),
            inside
        );

        // Near second region rect -> clamps to nearest Add rect rather than outer window bounds.
        let outside_near_second = Point::from((490.0, 290.0));
        assert_eq!(
            clamp_point_to_constraint_region(outside_near_second, origin, fallback_size, Some(&region)),
            Point::from((500.0, 300.0))
        );

        // Empty region falls back to surface origin + size.
        assert_eq!(
            clamp_point_to_constraint_region(Point::from((10.0, 20.0)), origin, fallback_size, None),
            Point::from((200.0, 100.0))
        );
    }

    #[test]
    fn smart_window_placement_centers_cascades_and_centers_dialogs() {
        let work = Rectangle::new((0, 32).into(), (1920, 960).into());
        let sz = Size::from((800, 520));
        // Centered cleanly when no existing window overlaps.
        let p0 = compute_smart_window_placement(work, 36, sz, None, &[]);
        assert_eq!(p0, Point::from((560, 270)));

        // Cascades when an existing window already occupies that origin.
        let p1 = compute_smart_window_placement(work, 36, sz, None, &[p0]);
        assert_eq!(p1, Point::from((588, 296)));

        // Dialog with parent window centers over the parent and stays within work area.
        let parent = Rectangle::new((100, 100).into(), (1000, 600).into());
        let dlg = compute_smart_window_placement(work, 36, (400, 240).into(), Some(parent), &[p0]);
        assert_eq!(dlg, Point::from((400, 280)));
    }

    #[test]
    fn work_area_zero_bottom_reserve_when_dock_hidden() {
        use smithay::{
            output::{Mode, Output, PhysicalProperties, Scale, Subpixel},
            reexports::wayland_server::Display,
        };
        let display: Display<RageState> = Display::new().unwrap();
        let mut state = RageState::new(display.handle(), "rage-test-workarea");
        let out = Output::new(
            "DP-1".into(),
            PhysicalProperties {
                size: (600, 340).into(),
                subpixel: Subpixel::Unknown,
                make: "RageOS".into(),
                model: "Test".into(),
            },
        );
        out.change_current_state(
            Some(Mode { size: (1920, 1080).into(), refresh: 60_000 }),
            None,
            Some(Scale::Fractional(1.0)),
            Some((0, 0).into()),
        );
        state.space.map_output(&out, (0, 0));

        state.shell.dock_auto_hide = true;
        let work = state.work_area_for_output(&out);
        assert_eq!(work.loc.y, state.theme.shell.topbar_height);
        assert_eq!(work.size.h, 1080 - state.theme.shell.topbar_height);
    }

    #[test]
    fn decoration_mode_switch_refits_maximized_window_bounds() {
        use std::io::Write;
        use std::os::unix::net::UnixStream;
        use smithay::reexports::wayland_server::Display;

        fn push_msg(buf: &mut Vec<u8>, obj: u32, opcode: u16, words: &[u32]) {
            let size = ((2 + words.len()) * 4) as u32;
            buf.extend_from_slice(&obj.to_ne_bytes());
            buf.extend_from_slice(&((size << 16) | opcode as u32).to_ne_bytes());
            for w in words {
                buf.extend_from_slice(&w.to_ne_bytes());
            }
        }
        fn push_bind(buf: &mut Vec<u8>, registry: u32, name: u32, iface: &str, ver: u32, new_id: u32) {
            let bytes = iface.as_bytes();
            let str_len = (bytes.len() + 1) as u32;
            let pad_words = (str_len as usize).div_ceil(4);
            let size = ((2 + 4 + pad_words) * 4) as u32;
            buf.extend_from_slice(&registry.to_ne_bytes());
            buf.extend_from_slice(&(size << 16).to_ne_bytes());
            buf.extend_from_slice(&name.to_ne_bytes());
            buf.extend_from_slice(&str_len.to_ne_bytes());
            let mut sbuf = vec![0u8; pad_words * 4];
            sbuf[..bytes.len()].copy_from_slice(bytes);
            buf.extend_from_slice(&sbuf);
            buf.extend_from_slice(&ver.to_ne_bytes());
            buf.extend_from_slice(&new_id.to_ne_bytes());
        }

        let mut display: Display<RageState> = Display::new().unwrap();
        let mut state = RageState::new(display.handle(), "test-deco-fit");
        let _kbd = state.seat.add_keyboard(Default::default(), 200, 25).unwrap();
        let (server_sock, mut client_sock) = UnixStream::pair().unwrap();
        display
            .handle()
            .insert_client(server_sock, RageState::client_state_default())
            .unwrap();

        let mut req = Vec::new();
        push_msg(&mut req, 1, 1, &[2]);
        push_msg(&mut req, 1, 0, &[3]);
        client_sock.write_all(&req).unwrap();
        display.dispatch_clients(&mut state).unwrap();
        display.flush_clients().unwrap();

        let mut buf = vec![0u8; 8192];
        client_sock.set_nonblocking(true).unwrap();
        let n = std::io::Read::read(&mut client_sock, &mut buf).unwrap();
        let mut off = 0;
        let mut comp = None;
        let mut xdg = None;
        let mut deco = None;
        while off + 8 <= n {
            let obj = u32::from_ne_bytes(buf[off..off + 4].try_into().unwrap());
            let meta = u32::from_ne_bytes(buf[off + 4..off + 8].try_into().unwrap());
            let sz = (meta >> 16) as usize;
            let op = (meta & 0xFFFF) as u16;
            if obj == 2 && op == 0 && sz >= 20 {
                let p = &buf[off + 8..off + sz];
                let name = u32::from_ne_bytes(p[0..4].try_into().unwrap());
                let slen = u32::from_ne_bytes(p[4..8].try_into().unwrap()) as usize;
                let iface = std::str::from_utf8(&p[8..8 + slen - 1]).unwrap();
                let ver_off = 8 + ((slen + 3) & !3);
                let ver = u32::from_ne_bytes(p[ver_off..ver_off + 4].try_into().unwrap());
                match iface {
                    "wl_compositor" => comp = Some((name, ver.min(5))),
                    "xdg_wm_base" => xdg = Some((name, ver.min(6))),
                    "zxdg_decoration_manager_v1" => deco = Some((name, ver.min(1))),
                    _ => {}
                }
            }
            off += sz;
        }
        let (cn, cv) = comp.unwrap();
        let (xn, xv) = xdg.unwrap();
        let (dn, dv) = deco.unwrap();

        req.clear();
        push_bind(&mut req, 2, cn, "wl_compositor", cv, 4);
        push_bind(&mut req, 2, xn, "xdg_wm_base", xv, 5);
        push_bind(&mut req, 2, dn, "zxdg_decoration_manager_v1", dv, 6);
        push_msg(&mut req, 4, 0, &[7]); // surface(7)
        push_msg(&mut req, 5, 2, &[8, 7]); // get_xdg_surface(8, 7)
        push_msg(&mut req, 8, 1, &[9]); // get_toplevel(9)
        push_msg(&mut req, 9, 9, &[]); // xdg_toplevel.set_maximized()
        push_msg(&mut req, 6, 1, &[10, 9]); // get_toplevel_decoration(10, 9) -> ServerSide
        push_msg(&mut req, 7, 6, &[]); // commit
        client_sock.write_all(&req).unwrap();
        display.dispatch_clients(&mut state).unwrap();

        let win = state.space.elements().next().unwrap().clone();
        let work = state.work_area();
        let ssd_loc = state.space.element_location(&win).unwrap();
        assert_eq!(ssd_loc.y, work.loc.y + crate::ssd::SSD_TITLEBAR_H);
        let ssd_sz = win.toplevel().unwrap().with_pending_state(|s| s.size).unwrap();
        assert_eq!(ssd_sz.h, work.size.h - crate::ssd::SSD_TITLEBAR_H);

        // Switching to ClientSide re-fits maximized height/location immediately without 36px gap.
        req.clear();
        push_msg(&mut req, 10, 1, &[1]); // zxdg_toplevel_decoration_v1.set_mode(ClientSide=1)
        client_sock.write_all(&req).unwrap();
        display.dispatch_clients(&mut state).unwrap();
        let csd_loc = state.space.element_location(&win).unwrap();
        assert_eq!(csd_loc.y, work.loc.y);
        let csd_sz = win.toplevel().unwrap().with_pending_state(|s| s.size).unwrap();
        assert_eq!(csd_sz.h, work.size.h);
    }
}
