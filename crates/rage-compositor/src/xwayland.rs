//! XWayland lifecycle, `X11Wm` window management, and X11 <-> Wayland clipboard bridge.

use std::{os::unix::io::{AsFd, OwnedFd}, process::Stdio, time::Duration};

use calloop::EventLoop;
use smithay::{
    delegate_xwayland_shell,
    desktop::Window,
    input::pointer::GrabStartData,
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{Logical, Point, Rectangle, SERIAL_COUNTER},
    wayland::{
        selection::{
            data_device::{request_data_device_client_selection, set_data_device_selection},
            primary_selection::{request_primary_client_selection, set_primary_selection},
            SelectionTarget,
        },
        xwayland_shell::{XWaylandShellHandler, XWaylandShellState},
    },
    xwayland::{
        xwm::{Reorder, ResizeEdge as X11ResizeEdge, WmWindowProperty, X11Window, XwmId},
        X11Surface, X11Wm, XWayland, XWaylandEvent, XwmHandler,
    },
};
use tracing::{info, warn};
use wayland_protocols::xdg::shell::server::xdg_toplevel;

use crate::{
    grabs::{MoveSurfaceGrab, ResizeSurfaceGrab},
    state::RageState,
};

/// Owns the dedicated `calloop::EventLoop<RageState>` driving XWayland & X11Wm sources.
pub struct XWaylandRuntime {
    event_loop: EventLoop<'static, RageState>,
}

impl XWaylandRuntime {
    /// Spawns XWayland lazily and returns its event loop runtime, or `None` if unavailable.
    pub fn spawn(state: &mut RageState) -> Option<Self> {
        let event_loop = match EventLoop::<RageState>::try_new() {
            Ok(ev) => ev,
            Err(err) => {
                warn!(?err, "Failed to create XWayland calloop");
                return None;
            }
        };
        let handle = event_loop.handle();
        state.xwayland_loop_handle = Some(handle.clone());

        let (xwayland, client) = match XWayland::spawn(
            &state.display_handle,
            None,
            std::iter::empty::<(&str, &str)>(),
            true,
            Stdio::null(),
            Stdio::null(),
            |_| {},
        ) {
            Ok(pair) => pair,
            Err(err) => {
                warn!(?err, "XWayland unavailable or failed to spawn");
                return None;
            }
        };

        let loop_handle = handle.clone();
        if let Err(err) = handle.insert_source(xwayland, move |event, _, state| match event {
            XWaylandEvent::Ready {
                x11_socket,
                display_number,
            } => match X11Wm::start_wm(loop_handle.clone(), x11_socket, client.clone()) {
                Ok(wm) => {
                    info!(display = display_number, "XWayland X11Wm started");
                    state.xwm = Some(wm);
                    state.xwayland_display = Some(display_number);
                    std::env::set_var("DISPLAY", format!(":{display_number}"));
                }
                Err(err) => warn!(?err, "Failed to start XWayland X11Wm"),
            },
            XWaylandEvent::Error => {
                warn!("XWayland server reported error and stopped");
                state.xwm = None;
                state.xwayland_display = None;
            }
        }) {
            warn!(?err, "Failed to register XWayland event source");
            return None;
        }

        Some(Self { event_loop })
    }

    /// Dispatches pending XWayland and X11 WM events without blocking.
    pub fn dispatch(&mut self, state: &mut RageState) {
        let _ = self.event_loop.dispatch(Some(Duration::ZERO), state);
    }

    /// Clones the epoll file descriptor so DRM backends wake immediately on X11 events.
    pub fn try_clone_fd(&self) -> Option<OwnedFd> {
        self.event_loop.as_fd().try_clone_to_owned().ok()
    }
}

impl XWaylandShellHandler for RageState {
    fn xwayland_shell_state(&mut self) -> &mut XWaylandShellState {
        &mut self.xwayland_shell_state
    }

    fn surface_associated(&mut self, _xwm: XwmId, _wl_surface: WlSurface, surface: X11Surface) {
        self.map_x11_window_if_ready(&surface);
    }
}
delegate_xwayland_shell!(RageState);

impl XwmHandler for RageState {
    fn xwm_state(&mut self, _xwm: XwmId) -> &mut X11Wm {
        self.xwm.as_mut().expect("X11Wm must be active")
    }

    fn new_window(&mut self, _xwm: XwmId, _window: X11Surface) {}

    fn new_override_redirect_window(&mut self, _xwm: XwmId, _window: X11Surface) {}

    fn map_window_request(&mut self, _xwm: XwmId, window: X11Surface) {
        if window.is_override_redirect() {
            return;
        }
        let mut rect = window.geometry();
        let work = self.work_area();
        let tb_h = if !window.is_override_redirect() && window.is_decorated() {
            crate::ssd::SSD_TITLEBAR_H
        } else {
            0
        };
        if rect.size.w <= 0 || rect.size.h <= 0 {
            rect.size = (
                (work.size.w * 2 / 3).clamp(480, 960),
                ((work.size.h - tb_h) * 4 / 5).clamp(360, 720),
            )
                .into();
        }
        if rect.loc.x == 0 && rect.loc.y == 0 {
            let idx = self.space.elements().count() as i32;
            rect.loc = (48 + (idx % 6) * 28, work.loc.y + tb_h + 24 + (idx % 6) * 26).into();
        } else {
            rect.loc.y = rect.loc.y.max(work.loc.y + tb_h);
        }
        let _ = window.configure(Some(rect));
        let _ = window.set_mapped(true);
        self.map_x11_window_if_ready(&window);
    }

    fn map_window_notify(&mut self, _xwm: XwmId, window: X11Surface) {
        self.map_x11_window_if_ready(&window);
    }

    fn mapped_override_redirect_window(&mut self, _xwm: XwmId, window: X11Surface) {
        self.map_x11_window_if_ready(&window);
    }

    fn unmapped_window(&mut self, _xwm: XwmId, window: X11Surface) {
        self.unmap_x11_surface(&window, window.is_minimized(), false);
    }

    fn destroyed_window(&mut self, _xwm: XwmId, window: X11Surface) {
        self.unmap_x11_surface(&window, false, true);
    }

    fn configure_request(
        &mut self,
        _xwm: XwmId,
        window: X11Surface,
        x: Option<i32>,
        y: Option<i32>,
        w: Option<u32>,
        h: Option<u32>,
        _reorder: Option<Reorder>,
    ) {
        let mut geo = window.geometry();
        if let Some(nx) = x {
            geo.loc.x = nx;
        }
        let tb_h = if !window.is_override_redirect() && window.is_decorated() {
            crate::ssd::SSD_TITLEBAR_H
        } else {
            0
        };
        if let Some(ny) = y {
            geo.loc.y = if window.is_override_redirect() {
                ny
            } else {
                ny.max(self.theme.shell.topbar_height + tb_h)
            };
        }
        if let Some(nw) = w {
            geo.size.w = (nw as i32).max(64);
        }
        if let Some(nh) = h {
            geo.size.h = (nh as i32).max(64);
        }
        let _ = window.configure(Some(geo));
        if let Some(win) = self.find_x11_window(&window) {
            self.space.map_element(win, geo.loc, false);
            self.shell.mark_backdrop_dirty();
        }
    }

    fn configure_notify(
        &mut self,
        _xwm: XwmId,
        window: X11Surface,
        geometry: Rectangle<i32, Logical>,
        _above: Option<X11Window>,
    ) {
        if let Some(win) = self.find_x11_window(&window) {
            let moved = self.space.element_location(&win) != Some(geometry.loc);
            self.space.map_element(win, geometry.loc, false);
            if moved && !self.has_fullscreen_window() {
                if self.shell.rect_overlaps_frosted_panels(geometry, false) {
                    self.shell.mark_backdrop_dirty();
                } else {
                    self.shell.mark_backdrop_stale();
                }
            }
        }
    }

    fn property_notify(&mut self, _xwm: XwmId, _window: X11Surface, _property: WmWindowProperty) {
        self.sync_shell_windows();
    }

    fn maximize_request(&mut self, _xwm: XwmId, window: X11Surface) {
        let work = self.work_area();
        let tb_h = if !window.is_override_redirect() && window.is_decorated() {
            crate::ssd::SSD_TITLEBAR_H
        } else {
            0
        };
        let max_rect = Rectangle::new(
            (work.loc.x, work.loc.y + tb_h).into(),
            (work.size.w, (work.size.h - tb_h).max(160)).into(),
        );
        if let Some(win) = self.find_x11_window(&window) {
            let sid = window.window_id();
            let cur_loc = self.space.element_location(&win).unwrap_or(max_rect.loc);
            let cur_sz = window.geometry().size;
            if cur_sz.w > 0 && cur_sz.h > 0 {
                self.pre_maximize_geom.entry(sid).or_insert((cur_loc, cur_sz));
                let from_geo = self
                    .window_client_visual_geometry(&win)
                    .unwrap_or_else(|| Rectangle::new(cur_loc, cur_sz));
                self.queue_window_geom_anim(&win, from_geo, max_rect);
            }
            self.space.map_element(win, max_rect.loc, true);
        }
        let _ = window.set_maximized(true);
        let _ = window.configure(Some(max_rect));
        self.shell.mark_backdrop_dirty();
    }

    fn unmaximize_request(&mut self, _xwm: XwmId, window: X11Surface) {
        let restored = self.pre_maximize_geom.remove(&window.window_id());
        let rect = restored
            .map(|(loc, sz)| Rectangle::new(loc, sz))
            .unwrap_or_else(|| Rectangle::new((72, self.theme.shell.topbar_height + 24).into(), (760, 500).into()));
        if let Some(win) = self.find_x11_window(&window) {
            if let Some(from_geo) = self.window_client_visual_geometry(&win) {
                self.queue_window_geom_anim(&win, from_geo, rect);
            }
            self.space.map_element(win, rect.loc, false);
        }
        let _ = window.set_maximized(false);
        let _ = window.configure(Some(rect));
        self.shell.mark_backdrop_dirty();
    }

    fn fullscreen_request(&mut self, _xwm: XwmId, window: X11Surface) {
        let out_size = self.shell.output_size;
        let full = Rectangle::from_size(out_size);
        if let Some(win) = self.find_x11_window(&window) {
            let loc = self.space.element_location(&win).unwrap_or((72, 64).into());
            let sz = window.geometry().size;
            self.fullscreen_window = Some((win.clone(), loc, sz));
            self.space.map_element(win, (0, 0), true);
        }
        let _ = window.set_fullscreen(true);
        let _ = window.configure(Some(full));
        self.shell.mark_backdrop_dirty();
    }

    fn unfullscreen_request(&mut self, _xwm: XwmId, window: X11Surface) {
        let restored = if self
            .fullscreen_window
            .as_ref()
            .is_some_and(|(w, _, _)| w.x11_surface() == Some(&window))
        {
            self.fullscreen_window.take().map(|(_, loc, sz)| (loc, sz))
        } else {
            None
        };
        let rect = restored
            .map(|(loc, sz)| Rectangle::new(loc, sz))
            .unwrap_or_else(|| Rectangle::new((72, self.theme.shell.topbar_height + 24).into(), (820, 560).into()));
        if let Some(win) = self.find_x11_window(&window) {
            if let Some(from_geo) = self.window_client_visual_geometry(&win) {
                self.queue_window_geom_anim(&win, from_geo, rect);
            }
            self.space.map_element(win, rect.loc, false);
        }
        let _ = window.set_fullscreen(false);
        let _ = window.configure(Some(rect));
        self.shell.mark_backdrop_dirty();
    }

    fn minimize_request(&mut self, _xwm: XwmId, window: X11Surface) {
        let _ = window.set_suspended(true);
        self.unmap_x11_surface(&window, true, false);
    }

    fn unminimize_request(&mut self, _xwm: XwmId, window: X11Surface) {
        let _ = window.set_suspended(false);
        if let Some(idx) = self
            .minimized_windows
            .iter()
            .position(|w| w.x11_surface() == Some(&window))
        {
            let win = self.minimized_windows.remove(idx);
            let top = self.theme.shell.topbar_height + 24;
            let restore_loc = self
                .pre_minimize_loc
                .remove(&window.window_id())
                .unwrap_or_else(|| {
                    if window.is_maximized() {
                        self.work_area().loc
                    } else {
                        (72, top).into()
                    }
                });
            self.space.map_element(win.clone(), restore_loc, false);
            let target_sz = win.geometry().size;
            if target_sz.w > 0 && target_sz.h > 0 {
                self.queue_window_minimize_anim(&win, Rectangle::new(restore_loc, target_sz), true);
            }
            self.activate_window(&win, SERIAL_COUNTER.next_serial());
            self.sync_shell_windows();
        }
    }

    fn resize_request(
        &mut self,
        _xwm: XwmId,
        window: X11Surface,
        button: u32,
        resize_edge: X11ResizeEdge,
    ) {
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        let Some(win) = self.find_x11_window(&window) else {
            return;
        };
        let serial = SERIAL_COUNTER.next_serial();
        let start_data = pointer.grab_start_data().unwrap_or(GrabStartData {
            focus: None,
            button,
            location: self.pointer_location,
        });
        let grab = ResizeSurfaceGrab::new(
            start_data,
            win,
            map_x11_resize_edge(resize_edge),
            window.geometry().loc,
            window.geometry().size,
        );
        pointer.set_grab(self, grab, serial, smithay::input::pointer::Focus::Clear);
    }

    fn move_request(&mut self, _xwm: XwmId, window: X11Surface, button: u32) {
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        let Some(win) = self.find_x11_window(&window) else {
            return;
        };
        let serial = SERIAL_COUNTER.next_serial();
        let initial_window_loc = self.space.element_location(&win).unwrap_or_default();
        let start_data = pointer.grab_start_data().unwrap_or(GrabStartData {
            focus: None,
            button,
            location: self.pointer_location,
        });
        let grab = MoveSurfaceGrab::new(start_data, win, initial_window_loc);
        pointer.set_grab(self, grab, serial, smithay::input::pointer::Focus::Clear);
    }

    fn allow_selection_access(&mut self, _xwm: XwmId, selection: SelectionTarget) -> bool {
        matches!(selection, SelectionTarget::Clipboard | SelectionTarget::Primary)
    }

    fn send_selection(
        &mut self,
        _xwm: XwmId,
        selection: SelectionTarget,
        mime_type: String,
        fd: OwnedFd,
    ) {
        match selection {
            SelectionTarget::Clipboard => {
                let _ = request_data_device_client_selection(&self.seat, mime_type, fd);
            }
            SelectionTarget::Primary => {
                let _ = request_primary_client_selection(&self.seat, mime_type, fd);
            }
        }
    }

    fn new_selection(&mut self, _xwm: XwmId, selection: SelectionTarget, mime_types: Vec<String>) {
        match selection {
            SelectionTarget::Clipboard => {
                set_data_device_selection(&self.display_handle, &self.seat, mime_types, ());
            }
            SelectionTarget::Primary => {
                set_primary_selection(&self.display_handle, &self.seat, mime_types, ());
            }
        }
    }
}

impl RageState {
    fn find_x11_window(&self, x11: &X11Surface) -> Option<Window> {
        self.space
            .elements()
            .find(|w| w.x11_surface() == Some(x11))
            .cloned()
    }

    /// Computes the usable desktop work area excluding TopBar and bottom Dock.
    pub fn work_area(&self) -> Rectangle<i32, Logical> {
        let out_w = self.shell.output_size.w.max(640);
        let out_h = self.shell.output_size.h.max(480);
        let top = self.theme.shell.topbar_height;
        let bottom_reserve = if self.shell.dock_auto_hide {
            8
        } else {
            self.theme.shell.dock_height + self.theme.shell.dock_bottom_margin + 8
        };
        let work_h = (out_h - top - bottom_reserve).max(240);
        Rectangle::new((0, top).into(), (out_w, work_h).into())
    }

    /// Maps an `X11Surface` into the compositor space once mapped and paired with a `WlSurface`.
    fn map_x11_window_if_ready(&mut self, x11: &X11Surface) {
        if (!x11.is_mapped() && !x11.is_override_redirect()) || x11.wl_surface().is_none() {
            return;
        }
        if self.find_x11_window(x11).is_some() {
            return;
        }
        let window = Window::new_x11_window(x11.clone());
        let loc: Point<i32, Logical> = x11.geometry().loc;
        let map_loc = if x11.is_override_redirect() {
            loc
        } else {
            (loc.x, loc.y.max(self.theme.shell.topbar_height)).into()
        };
        self.space.map_element(window.clone(), map_loc, false);
        if !x11.is_override_redirect() {
            self.queue_window_open_anim(&window, map_loc);
            if !self.session_locked {
                self.activate_window(&window, SERIAL_COUNTER.next_serial());
            }
        }
        self.sync_shell_windows();
    }

    fn unmap_x11_surface(&mut self, x11: &X11Surface, add_to_minimized: bool, destroyed: bool) {
        let found = self.find_x11_window(x11);
        let before_min = self.minimized_windows.len();
        if destroyed {
            self.pre_maximize_geom.remove(&x11.window_id());
            self.pre_minimize_loc.remove(&x11.window_id());
            self.minimized_windows
                .retain(|w| w.x11_surface() != Some(x11));
        }
        if self
            .fullscreen_window
            .as_ref()
            .is_some_and(|(w, _, _)| w.x11_surface() == Some(x11))
        {
            self.fullscreen_window = None;
        }
        if let Some(win) = found {
            self.window_open_anims.retain(|a| a.window != win);
            self.geom_anims.retain(|a| a.window != win);
            if add_to_minimized && !destroyed && !x11.is_override_redirect() {
                let from_geo = self.window_client_visual_geometry(&win);
                if let Some(loc) = self.space.element_location(&win) {
                    self.pre_minimize_loc.insert(x11.window_id(), loc);
                }
                if !self.minimized_windows.contains(&win) {
                    self.minimized_windows.push(win.clone());
                }
                if let Some(fg) = from_geo {
                    self.queue_window_minimize_anim(&win, fg, false);
                }
            } else if destroyed {
                self.minimize_anims.retain(|m| m.window != win);
                if !x11.is_override_redirect() {
                    if let Some(skey) = crate::shell::shadow_window_key(&win) {
                        self.queue_window_close_by_shadow_key(skey);
                    }
                }
            }
            self.space.unmap_elem(&win);
            self.focus_top_window(SERIAL_COUNTER.next_serial());
            self.sync_shell_windows();
        } else if self.minimized_windows.len() != before_min {
            self.sync_shell_windows();
        }
    }
}

fn map_x11_resize_edge(edge: X11ResizeEdge) -> xdg_toplevel::ResizeEdge {
    match edge {
        X11ResizeEdge::Top => xdg_toplevel::ResizeEdge::Top,
        X11ResizeEdge::Bottom => xdg_toplevel::ResizeEdge::Bottom,
        X11ResizeEdge::Left => xdg_toplevel::ResizeEdge::Left,
        X11ResizeEdge::TopLeft => xdg_toplevel::ResizeEdge::TopLeft,
        X11ResizeEdge::BottomLeft => xdg_toplevel::ResizeEdge::BottomLeft,
        X11ResizeEdge::Right => xdg_toplevel::ResizeEdge::Right,
        X11ResizeEdge::TopRight => xdg_toplevel::ResizeEdge::TopRight,
        X11ResizeEdge::BottomRight => xdg_toplevel::ResizeEdge::BottomRight,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_all_x11_resize_edges_consistently() {
        assert!(matches!(
            map_x11_resize_edge(X11ResizeEdge::TopLeft),
            xdg_toplevel::ResizeEdge::TopLeft
        ));
        assert!(matches!(
            map_x11_resize_edge(X11ResizeEdge::BottomRight),
            xdg_toplevel::ResizeEdge::BottomRight
        ));
    }
}
