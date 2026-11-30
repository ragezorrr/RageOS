use std::{os::unix::io::OwnedFd, time::Instant};

use smithay::{
    backend::input::{Axis, AxisSource, ButtonState, InputBackend, PointerAxisEvent},
    backend::renderer::utils::on_commit_buffer_handler,
    delegate_compositor, delegate_cursor_shape, delegate_data_control, delegate_data_device,
    delegate_fractional_scale, delegate_idle_inhibit, delegate_layer_shell, delegate_output,
    delegate_primary_selection, delegate_seat, delegate_session_lock, delegate_shm,
    delegate_viewporter, delegate_xdg_activation, delegate_xdg_decoration, delegate_xdg_shell,
    desktop::{
        find_popup_root_surface, layer_map_for_output, LayerSurface, PopupKind,
        PopupUngrabStrategy, Window, WindowSurfaceType,
    },
    input::{
        keyboard::{keysyms, Keysym, ModifiersState},
        pointer::{AxisFrame, ButtonEvent, CursorImageStatus, Focus, GrabStartData, MotionEvent, PointerHandle},
        Seat, SeatHandler, SeatState,
    },
    output::Output,
    reexports::wayland_server::{
        protocol::{wl_buffer, wl_output::WlOutput, wl_seat, wl_surface::WlSurface},
        Client, Resource,
    },
    utils::{Logical, Point, Serial},
    wayland::{
        buffer::BufferHandler,
        compositor::{with_states, CompositorClientState, CompositorHandler, CompositorState},
        fractional_scale::{self, FractionalScaleHandler},
        idle_inhibit::IdleInhibitHandler,
        output::OutputHandler,
        seat::WaylandFocus,
        selection::{
            data_device::{
                ClientDndGrabHandler, DataDeviceHandler, DataDeviceState, ServerDndGrabHandler,
            },
            primary_selection::{PrimarySelectionHandler, PrimarySelectionState},
            wlr_data_control::{DataControlHandler, DataControlState},
            SelectionHandler, SelectionSource, SelectionTarget,
        },
        session_lock::{LockSurface, SessionLockHandler, SessionLockManagerState, SessionLocker},
        shell::{
            wlr_layer::{Layer, WlrLayerShellHandler, WlrLayerShellState},
            xdg::{
                decoration::XdgDecorationHandler, PopupSurface, PositionerState, ToplevelSurface,
                XdgShellHandler, XdgShellState, XdgToplevelSurfaceData,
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
    state::{ClientState, RageState},
};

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
        panic!("client must have ClientState or XWaylandClientData");
    }

    fn commit(&mut self, surface: &WlSurface) {
        on_commit_buffer_handler::<Self>(surface);
        self.popups.commit(surface);
        self.surface_committed = true;
        if !self.has_fullscreen_window() {
            self.shell.mark_backdrop_dirty();
        }
        let found = self
            .space
            .elements()
            .find(|w| w.wl_surface().is_some_and(|s| s.as_ref() == surface))
            .cloned();
        if let Some(window) = found {
            window.on_commit();
            self.sync_shell_windows();
        }
    }
}

impl XdgShellHandler for RageState {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg_shell_state
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        let window = Window::new_wayland_window(surface.clone());
        if self.greeter_mode {
            let out_sz = self.shell.output_size;
            self.window_open_anims.clear();
            self.space.map_element(window.clone(), (0, 0), false);
            self.fullscreen_window = Some((window.clone(), (0, 0).into(), out_sz));
            surface.with_pending_state(|state| {
                state.states.set(xdg_toplevel::State::Fullscreen);
                state.size = Some(out_sz);
            });
            self.activate_window(&window, smithay::utils::SERIAL_COUNTER.next_serial());
            self.sync_shell_windows();
            return;
        }
        let idx = self.space.elements().count() as i32;
        let top_offset = self.theme.shell.topbar_height + 24 + (idx % 6) * 26;
        let left_offset = 48 + (idx % 6) * 28;
        let target: Point<i32, Logical> = (left_offset, top_offset).into();
        self.space
            .map_element(window.clone(), (target.x, target.y + 18), true);
        self.window_open_anims.push((window.clone(), target, Instant::now()));

        if !self.session_locked {
            self.activate_window(&window, smithay::utils::SERIAL_COUNTER.next_serial());
        } else {
            surface.send_configure();
        }
        self.sync_shell_windows();
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        let sid = surface.wl_surface().id().protocol_id();
        self.pre_maximize_geom.remove(&sid);
        self.pre_minimize_loc.remove(&sid);
        let found = self
            .space
            .elements()
            .find(|w| w.toplevel().is_some_and(|t| t == &surface))
            .cloned();
        let before_min = self.minimized_windows.len();
        self.minimized_windows
            .retain(|w| !w.toplevel().is_some_and(|t| t == &surface));
        self.window_open_anims
            .retain(|(w, _, _)| !w.toplevel().is_some_and(|t| t == &surface));
        if self
            .fullscreen_window
            .as_ref()
            .is_some_and(|(w, _, _)| w.toplevel().is_some_and(|t| t == &surface))
        {
            self.fullscreen_window = None;
        }
        if let Some(window) = found {
            self.space.unmap_elem(&window);
            self.focus_top_window(smithay::utils::SERIAL_COUNTER.next_serial());
            self.sync_shell_windows();
        } else if self.minimized_windows.len() != before_min {
            self.sync_shell_windows();
        }
    }

    fn new_popup(&mut self, surface: PopupSurface, _positioner: PositionerState) {
        if let Err(err) = self.popups.track_popup(PopupKind::Xdg(surface.clone())) {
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
        surface.with_pending_state(|state| {
            state.geometry = positioner.get_geometry();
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
        let initial_window_loc = self.space.element_location(&window).unwrap_or_default();
        let start_data = pointer.grab_start_data().unwrap_or(GrabStartData {
            focus: None,
            button: 0x110,
            location: self.pointer_location,
        });
        let grab = MoveSurfaceGrab {
            start_data,
            window,
            initial_window_loc,
        };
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
        let out_size = self.shell.output_size;
        let top = self.theme.shell.topbar_height;
        let bottom = if self.shell.dock_auto_hide {
            0
        } else {
            self.theme.shell.dock_height + self.theme.shell.dock_bottom_margin + 8
        };
        let max_h = (out_size.h - top - bottom).max(200);
        let found = self
            .space
            .elements()
            .find(|w| w.toplevel().is_some_and(|t| t == &surface))
            .cloned();
        if let Some(window) = found {
            self.window_open_anims.retain(|(w, _, _)| w != &window);
            let sid = surface.wl_surface().id().protocol_id();
            let cur_loc = self.space.element_location(&window).unwrap_or((72, top + 24).into());
            let cur_sz = window.geometry().size;
            if cur_sz.w > 0 && cur_sz.h > 0 {
                self.pre_maximize_geom.entry(sid).or_insert((cur_loc, cur_sz));
            }
            self.space.map_element(window, (0, top), true);
        }
        surface.with_pending_state(|state| {
            state.states.set(xdg_toplevel::State::Maximized);
            state.size = Some((out_size.w, max_h).into());
        });
        surface.send_configure();
    }

    fn unmaximize_request(&mut self, surface: ToplevelSurface) {
        let sid = surface.wl_surface().id().protocol_id();
        let restored = self.pre_maximize_geom.remove(&sid);
        let target_size = restored.map(|(_, s)| s).unwrap_or((760, 500).into());
        if let Some((loc, _)) = restored {
            let found = self
                .space
                .elements()
                .find(|w| w.toplevel().is_some_and(|t| t == &surface))
                .cloned();
            if let Some(window) = found {
                self.space.map_element(window, loc, true);
            }
        }
        surface.with_pending_state(|state| {
            state.states.unset(xdg_toplevel::State::Maximized);
            state.size = Some(target_size);
        });
        surface.send_configure();
    }

    fn fullscreen_request(
        &mut self,
        surface: ToplevelSurface,
        output: Option<WlOutput>,
    ) {
        let out_geom = output
            .as_ref()
            .and_then(Output::from_resource)
            .and_then(|o| self.space.output_geometry(&o))
            .unwrap_or_else(|| {
                smithay::utils::Rectangle::new((0, 0).into(), self.shell.output_size)
            });
        let found = self
            .space
            .elements()
            .find(|w| w.toplevel().is_some_and(|t| t == &surface))
            .cloned();
        if let Some(window) = found {
            self.window_open_anims.retain(|(w, _, _)| w != &window);
            let prev_loc = self.space.element_location(&window).unwrap_or((72, 56).into());
            let prev_sz = window.geometry().size;
            self.fullscreen_window = Some((window.clone(), prev_loc, prev_sz));
            self.space.map_element(window, out_geom.loc, true);
        }
        surface.with_pending_state(|state| {
            state.states.set(xdg_toplevel::State::Fullscreen);
            state.size = Some(out_geom.size);
        });
        surface.send_configure();
        self.shell.mark_backdrop_dirty();
    }

    fn unfullscreen_request(&mut self, surface: ToplevelSurface) {
        let prev = self
            .fullscreen_window
            .take()
            .filter(|(w, _, _)| w.toplevel().is_some_and(|t| t == &surface));
        let restore_size = if let Some((window, loc, sz)) = prev {
            self.space.map_element(window, loc, true);
            if sz.w > 100 && sz.h > 100 {
                sz
            } else {
                (820, 560).into()
            }
        } else {
            (820, 560).into()
        };
        surface.with_pending_state(|state| {
            state.states.unset(xdg_toplevel::State::Fullscreen);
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
            if self
                .fullscreen_window
                .as_ref()
                .is_some_and(|(w, _, _)| w == &window)
            {
                self.fullscreen_window = None;
            }
            if let Some(loc) = self.space.element_location(&window) {
                self.pre_minimize_loc
                    .insert(surface.wl_surface().id().protocol_id(), loc);
            }
            window.set_activated(false);
            surface.send_configure();
            self.space.unmap_elem(&window);
            self.window_open_anims.retain(|(w, _, _)| w != &window);
            self.minimized_windows.push(window);
            self.focus_top_window(smithay::utils::SERIAL_COUNTER.next_serial());
            self.sync_shell_windows();
        }
    }
}

impl XdgDecorationHandler for RageState {
    fn new_decoration(&mut self, toplevel: ToplevelSurface) {
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(zxdg_toplevel_decoration_v1::Mode::ClientSide);
        });
        toplevel.send_configure();
    }

    fn request_mode(&mut self, toplevel: ToplevelSurface, _mode: zxdg_toplevel_decoration_v1::Mode) {
        // Enforce ClientSide decorations until compositor-drawn SSD titlebars exist,
        // preventing Qt6/SDL/mpv windows from appearing completely undecorated.
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(zxdg_toplevel_decoration_v1::Mode::ClientSide);
        });
        toplevel.send_configure();
    }

    fn unset_mode(&mut self, toplevel: ToplevelSurface) {
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(zxdg_toplevel_decoration_v1::Mode::ClientSide);
        });
        toplevel.send_configure();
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
            .or_else(|| self.space.outputs().next().cloned());

        if let Some(output) = output {
            let mut map = layer_map_for_output(&output);
            map.map_layer(&LayerSurface::new(surface, namespace)).ok();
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
            }
        }
    }
}

impl FractionalScaleHandler for RageState {
    fn new_fractional_scale(&mut self, surface: WlSurface) {
        with_states(&surface, |states| {
            fractional_scale::with_fractional_scale(states, |fs| {
                fs.set_preferred_scale(1.0);
            });
        });
    }
}

impl SessionLockHandler for RageState {
    fn lock_state(&mut self) -> &mut SessionLockManagerState {
        &mut self.session_lock_manager_state
    }

    fn lock(&mut self, confirmation: SessionLocker) {
        self.set_session_locked(true);
        confirmation.lock();
    }

    fn unlock(&mut self) {
        self.set_session_locked(false);
    }

    fn new_surface(&mut self, surface: LockSurface, output: WlOutput) {
        if let Some(out) = Output::from_resource(&output) {
            if let Some(mode) = out.current_mode() {
                let logical = mode.size.to_logical(1);
                surface.with_pending_state(|state| {
                    state.size = Some((logical.w.max(0) as u32, logical.h.max(0) as u32).into());
                });
                surface.send_configure();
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
        let dh = &self.display_handle;
        let client = focused.and_then(|s| dh.get_client(s.id()).ok());
        smithay::wayland::selection::data_device::set_data_device_focus(dh, seat, client.clone());
        smithay::wayland::selection::primary_selection::set_primary_focus(dh, seat, client);
    }

    fn cursor_image(&mut self, _seat: &Seat<Self>, image: CursorImageStatus) {
        self.cursor_status = image;
        self.cursor_dirty = true;
    }
}

impl SelectionHandler for RageState {
    type SelectionUserData = ();

    fn new_selection(&mut self, ty: SelectionTarget, source: Option<SelectionSource>, _seat: Seat<Self>) {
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

impl XdgActivationHandler for RageState {
    fn activation_state(&mut self) -> &mut XdgActivationState {
        &mut self.xdg_activation_state
    }

    fn request_activation(
        &mut self,
        _token: XdgActivationToken,
        _token_data: XdgActivationTokenData,
        surface: WlSurface,
    ) {
        if self.session_locked {
            return;
        }
        let target = self
            .space
            .elements()
            .find(|w| w.wl_surface().is_some_and(|s| s.as_ref() == &surface))
            .cloned();
        if let Some(window) = target {
            self.activate_window(&window, smithay::utils::SERIAL_COUNTER.next_serial());
            self.sync_shell_windows();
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
    fn send(&mut self, _mime_type: String, _fd: OwnedFd, _seat: Seat<Self>) {}
}

impl OutputHandler for RageState {}

impl RageState {
    /// Sets activation state uniformly for both Wayland and XWayland windows,
    /// raising `window` and directing keyboard focus to its underlying surface.
    pub fn activate_window(&mut self, window: &Window, serial: Serial) {
        self.space.raise_element(window, true);
        for w in self.space.elements() {
            let active = w == window;
            w.set_activated(active);
            if let Some(tl) = w.toplevel() {
                tl.send_configure();
            }
        }
        if let Some(surface) = window.wl_surface().map(|s| s.into_owned()) {
            if let Some(kbd) = self.seat.get_keyboard() {
                kbd.set_focus(self, Some(surface), serial);
            }
        }
        if !self.has_fullscreen_window() {
            self.shell.mark_backdrop_dirty();
        }
    }

    /// Focuses and raises the top-most window under the current pointer location.
    pub fn focus_window_at_pointer(&mut self, serial: Serial) {
        if self.session_locked {
            return;
        }
        let loc = self.pointer_location;
        if let Some((window, _)) = self.space.element_under(loc).map(|(w, p)| (w.clone(), p)) {
            self.activate_window(&window, serial);
            self.sync_shell_windows();
        }
    }

    /// Synchronizes TopBar app title and Dock running indicators with mapped windows.
    pub fn sync_shell_windows(&mut self) {
        let mut running_ids = Vec::new();
        for w in self.space.elements().chain(self.minimized_windows.iter()) {
            let (_, app_id) = window_title_and_app_id(w);
            if let Some(id) = app_id {
                running_ids.push(id);
            }
        }
        let (top_title, top_app_id) = self
            .focused_window()
            .map(|w| window_title_and_app_id(&w))
            .unwrap_or((None, None));
        let top_changed = self
            .shell
            .set_focused_app_info(top_title.as_deref().unwrap_or("RageOS"), top_app_id.as_deref());
        let dock_changed = self.shell.sync_dock_running_apps(&self.theme, &running_ids);
        if (top_changed || dock_changed) && !self.has_fullscreen_window() {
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

    /// Sends a graceful close request to the focused window.
    pub fn close_focused_window(&mut self) {
        if let Some(w) = self.focused_window() {
            close_window(&w);
        }
    }

    /// Minimizes the focused window into `minimized_windows`.
    pub fn minimize_focused_window(&mut self) {
        if let Some(w) = self.focused_window() {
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

    /// Toggles maximized state on the focused window.
    pub fn toggle_maximize_focused_window(&mut self) {
        if let Some(w) = self.focused_window() {
            if let Some(tl) = w.toplevel().cloned() {
                let is_max = tl.with_pending_state(|s| {
                    s.states.contains(xdg_toplevel::State::Maximized)
                });
                if is_max {
                    self.unmaximize_request(tl);
                } else {
                    self.maximize_request(tl);
                }
            } else if let Some(x11) = w.x11_surface().cloned() {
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
            self.space.map_element(w, restore_loc, true);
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
            if let Some(exec) = click.launch_exec {
                crate::shell::spawn_app_command(&exec, socket_name);
            }
        }
        if click.switch_keyboard_layout {
            self.cycle_keyboard_layout();
        }
        if let Some(power) = click.power_action {
            self.execute_power_action(power);
        }
        if click.logout {
            self.should_exit = true;
        }
        if let Some(tray_action) = click.tray_click {
            self.trigger_tray_click(tray_action);
        }
        if let Some((bus_name, menu_path, item_id)) = click.tray_menu_event {
            self.trigger_tray_menu_event(bus_name, menu_path, item_id);
        }
        self.flush_polkit_actions(serial);
        self.flush_screenshot_selection(serial);
        click.consumed
    }

    /// Routes pointer motion uniformly across backends while isolating overlays, panels, and LockScreen.
    pub fn dispatch_pointer_motion(
        &mut self,
        pointer: &PointerHandle<Self>,
        pos: Point<f64, Logical>,
        time: u32,
        serial: Serial,
    ) {
        self.pointer_location = pos;
        if self.shell.overlay == crate::shell::ActiveOverlay::ScreenshotSelect {
            let hovered = self.space.element_under(pos).and_then(|(w, _)| {
                let geo = self.space.element_geometry(w)?;
                let (title, app_id) = window_title_and_app_id(w);
                Some((
                    rage_ui::Rect::new(
                        geo.loc.x as f32,
                        geo.loc.y as f32,
                        geo.size.w as f32,
                        geo.size.h as f32,
                    ),
                    title.or(app_id),
                ))
            });
            match hovered {
                Some((rect, title)) => self.shell.update_screenshot_hovered_window(Some(rect), title),
                None => self.shell.update_screenshot_hovered_window(None, None),
            }
        }
        let panels_hidden = self.has_fullscreen_window();
        let captured = !pointer.is_grabbed()
            && (self
                .shell
                .handle_pointer_motion(pos.x as f32, pos.y as f32, &self.theme, panels_hidden)
                || self.session_locked);
        if captured {
            pointer.motion(
                self,
                None,
                &MotionEvent {
                    location: pos,
                    serial,
                    time,
                },
            );
            pointer.frame(self);
            return;
        }
        let under = self.space.element_under(pos).and_then(|(w, loc)| {
            w.surface_under(pos - loc.to_f64(), WindowSurfaceType::ALL)
                .map(|(s, s_loc)| (s, s_loc + loc))
        });
        pointer.motion(
            self,
            under.map(|(s, l)| (s, l.to_f64())),
            &MotionEvent {
                location: pos,
                serial,
                time,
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
            if self.greeter_mode
                && button == 0x110
                && rage_ui::AuthHitRegions::layout_pill_rect(self.shell.output_size.w as f32)
                    .contains(self.pointer_location.x as f32, self.pointer_location.y as f32)
            {
                self.cycle_keyboard_layout();
                self.shell_pointer_capture = true;
                return;
            }
            let is_right = button == 0x111;
            let panels_hidden = self.has_fullscreen_window();
            let click = self.shell.handle_pointer_press_masked(
                self.pointer_location.x as f32,
                self.pointer_location.y as f32,
                is_right,
                &mut self.theme,
                panels_hidden,
            );
            if self.apply_shell_click(click, serial, socket_name) || self.session_locked {
                self.shell_pointer_capture = true;
                return;
            }
            if is_right
                && self.shell.overlay == crate::shell::ActiveOverlay::None
                && !panels_hidden
                && self.space.element_under(self.pointer_location).is_none()
            {
                self.shell.open_desktop_context_menu(
                    self.pointer_location.x as f32,
                    self.pointer_location.y as f32,
                );
                self.shell_pointer_capture = true;
                return;
            }
            self.shell_pointer_capture = false;
            self.focus_window_at_pointer(serial);
        } else if state == ButtonState::Released {
            self.shell.handle_pointer_release();
            self.flush_screenshot_selection(serial);
            if self.session_locked || self.shell_pointer_capture {
                self.shell_pointer_capture = false;
                return;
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

    /// Advances smooth ease-out glide animations for newly mapped windows.
    pub fn tick_window_animations(&mut self) -> bool {
        if self.window_open_anims.is_empty() {
            return false;
        }
        let now = Instant::now();
        let mut still_running = Vec::new();
        for (win, target, started) in self.window_open_anims.drain(..) {
            if self.space.element_location(&win).is_none() {
                continue;
            }
            let t = (now.duration_since(started).as_secs_f32() / 0.16).clamp(0.0, 1.0);
            let ease = 1.0 - (1.0 - t).powi(3);
            let dy = ((1.0 - ease) * 18.0).round() as i32;
            self.space.map_element(win.clone(), (target.x, target.y + dy), false);
            if t < 1.0 {
                still_running.push((win, target, started));
            }
        }
        self.window_open_anims = still_running;
        self.shell.mark_backdrop_dirty();
        true
    }

    /// Focuses the top-most remaining mapped window (if any) when another window closes or minimizes.
    pub fn focus_top_window(&mut self, serial: Serial) {
        if self.session_locked {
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
        self.window_open_anims.retain(|(w, _, _)| w != &window);
        let work = self.work_area();
        let top = work.loc.y;
        let out_w = work.size.w;
        let work_h = work.size.h;
        let half_w = (out_w / 2).max(320);

        let (loc, size, max_flag, osd_label) = match snap {
            WindowSnap::Left => ((0, top), (half_w, work_h), false, "Snap Left"),
            WindowSnap::Right => ((half_w, top), (out_w - half_w, work_h), false, "Snap Right"),
            WindowSnap::Maximize => ((0, top), (out_w, work_h), true, "Maximize"),
            WindowSnap::Restore => {
                let rw = (out_w * 2 / 3).clamp(520, out_w - 64);
                let rh = (work_h * 4 / 5).clamp(360, work_h - 32);
                (
                    ((out_w - rw) / 2, top + (work_h - rh) / 2),
                    (rw, rh),
                    false,
                    "Restore",
                )
            }
        };

        self.space.map_element(window.clone(), loc, true);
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

    /// Cycles the active XKB keyboard layout (`US` <-> `RU`) and updates the TopBar pill.
    pub fn cycle_keyboard_layout(&mut self) {
        let mut active_idx = (self.keyboard_layout_idx + 1) % 2;
        if let Some(kbd) = self.seat.get_keyboard() {
            kbd.with_xkb_state(self, |mut xkb| {
                xkb.cycle_next_layout();
                if let Ok(guard) = xkb.xkb().lock() {
                    active_idx = (guard.active_layout().0 as usize) % 2;
                }
            });
        }
        self.keyboard_layout_idx = active_idx;
        let lbl = if self.keyboard_layout_idx == 0 { "US" } else { "RU" };
        self.shell.set_keyboard_layout(lbl);
    }

    /// Dispatches a system power action (`Sleep` / `Restart` / `PowerOff`) through `logind` D-Bus.
    pub fn execute_power_action(&mut self, action: crate::shell::PowerAction) {
        let label = match action {
            crate::shell::PowerAction::Sleep => "Suspending...",
            crate::shell::PowerAction::Restart => "Restarting...",
            crate::shell::PowerAction::PowerOff => "Shutting down...",
        };
        self.shell.show_osd(rage_ui::IconKind::Power, label, None);
        std::thread::spawn(move || {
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
                self.cycle_next_window(serial);
            }
            CompositorShortcut::CycleLayout => {
                self.cycle_keyboard_layout();
            }
            CompositorShortcut::VolumeUp => {
                self.shell.adjust_volume(0.05);
            }
            CompositorShortcut::VolumeDown => {
                self.shell.adjust_volume(-0.05);
            }
            CompositorShortcut::VolumeMute => {
                self.shell.toggle_volume_mute();
            }
            CompositorShortcut::BrightnessUp => {
                self.shell.adjust_brightness(0.08);
            }
            CompositorShortcut::BrightnessDown => {
                self.shell.adjust_brightness(-0.08);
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

    /// Cycles focus to the next mapped window (`Alt+Tab`).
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

fn window_key(w: &Window) -> Option<u32> {
    if let Some(tl) = w.toplevel() {
        Some(tl.wl_surface().id().protocol_id())
    } else {
        w.x11_surface().map(|x| x.window_id())
    }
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
    if modifiers.alt && has(keysyms::KEY_Tab) {
        return Some(CompositorShortcut::CycleWindow);
    }
    if (modifiers.alt
        && (has(keysyms::KEY_Shift_L)
            || has(keysyms::KEY_Shift_R)
            || has(keysyms::KEY_ISO_Next_Group)))
        || (modifiers.shift && (has(keysyms::KEY_Alt_L) || has(keysyms::KEY_Alt_R)))
    {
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
        _dmabuf: smithay::backend::allocator::dmabuf::Dmabuf,
        notifier: smithay::wayland::dmabuf::ImportNotifier,
    ) {
        let _ = notifier.successful::<Self>();
    }
}

delegate_compositor!(RageState);
smithay::delegate_dmabuf!(RageState);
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
}
