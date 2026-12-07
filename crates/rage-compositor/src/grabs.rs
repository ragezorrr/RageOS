//! Interactive window move and resize pointer grabs for XDG toplevels.

use std::time::{Duration, Instant};

use smithay::{
    backend::input::ButtonState,
    desktop::Window,
    input::pointer::{
        AxisFrame, ButtonEvent, GestureHoldBeginEvent, GestureHoldEndEvent,
        GesturePinchBeginEvent, GesturePinchEndEvent, GesturePinchUpdateEvent,
        GestureSwipeBeginEvent, GestureSwipeEndEvent, GestureSwipeUpdateEvent, GrabStartData,
        MotionEvent, PointerGrab, PointerInnerHandle, RelativeMotionEvent,
    },
    utils::{Logical, Point, Size},
    wayland::seat::WaylandFocus,
};
use wayland_protocols::xdg::shell::server::xdg_toplevel;

use crate::state::RageState;

pub struct MoveSurfaceGrab {
    pub start_data: GrabStartData<RageState>,
    pub window: Window,
    pub initial_window_loc: Point<i32, Logical>,
    snap_zone: Option<crate::handlers::WindowSnap>,
    drag_threshold: f64,
    dragging: bool,
    unmax_checked: bool,
}

impl MoveSurfaceGrab {
    pub fn new(
        start_data: GrabStartData<RageState>,
        window: Window,
        initial_window_loc: Point<i32, Logical>,
    ) -> Self {
        Self::new_with_threshold(start_data, window, initial_window_loc, 0.0)
    }

    pub fn new_with_threshold(
        start_data: GrabStartData<RageState>,
        window: Window,
        initial_window_loc: Point<i32, Logical>,
        drag_threshold: f64,
    ) -> Self {
        Self {
            start_data,
            window,
            initial_window_loc,
            snap_zone: None,
            drag_threshold,
            dragging: drag_threshold <= 0.0,
            unmax_checked: false,
        }
    }
}

impl PointerGrab<RageState> for MoveSurfaceGrab {
    fn motion(
        &mut self,
        data: &mut RageState,
        handle: &mut PointerInnerHandle<'_, RageState>,
        _focus: Option<(<RageState as smithay::input::SeatHandler>::PointerFocus, Point<f64, Logical>)>,
        event: &MotionEvent,
    ) {
        handle.motion(data, None, event);
        let delta = event.location - self.start_data.location;
        let dist = delta.x.hypot(delta.y);
        if !self.dragging {
            if dist < self.drag_threshold {
                return;
            }
            self.dragging = true;
        }
        if !self.unmax_checked && dist >= self.drag_threshold.max(6.0) {
            self.unmax_checked = true;
            let wkey = crate::handlers::window_key(&self.window);
            let is_wl_max = self
                .window
                .toplevel()
                .is_some_and(|tl| tl.current_state().states.contains(xdg_toplevel::State::Maximized));
            let is_x11_max = self
                .window
                .x11_surface()
                .is_some_and(|x11| x11.is_maximized());
            let has_pre_snap = wkey.is_some_and(|k| data.pre_maximize_geom.contains_key(&k));
            if is_wl_max || is_x11_max || has_pre_snap {
                let start_work = data
                    .output_at_point(self.start_data.location)
                    .map(|o| data.work_area_for_output(&o))
                    .unwrap_or_else(|| data.work_area());
                let restored_sz = wkey
                    .and_then(|k| data.pre_maximize_geom.remove(&k))
                    .map(|(_, s)| s)
                    .unwrap_or_else(|| {
                        Size::from((
                            (start_work.size.w * 2 / 3).clamp(520, (start_work.size.w - 64).max(520)),
                            (start_work.size.h * 4 / 5).clamp(360, (start_work.size.h - 32).max(360)),
                        ))
                    });
                let cur_geo = data
                    .space
                    .element_geometry(&self.window)
                    .unwrap_or_else(|| {
                        smithay::utils::Rectangle::new(self.initial_window_loc, start_work.size)
                    });
                let frac_x = ((self.start_data.location.x - cur_geo.loc.x as f64)
                    / cur_geo.size.w.max(1) as f64)
                    .clamp(0.15, 0.85);
                let new_w = restored_sz.w.max(320);
                self.initial_window_loc.x =
                    (self.start_data.location.x - frac_x * new_w as f64).round() as i32;
                self.initial_window_loc.y = self
                    .initial_window_loc
                    .y
                    .max(start_work.loc.y + data.ssd_top_inset(&self.window));
                if let Some(tl) = self.window.toplevel() {
                    tl.with_pending_state(|s| {
                        s.states.unset(xdg_toplevel::State::Maximized);
                        s.size = Some(restored_sz);
                    });
                    tl.send_configure();
                } else if let Some(x11) = self.window.x11_surface() {
                    let _ = x11.set_maximized(false);
                    let _ = x11.configure(Some(smithay::utils::Rectangle::new(
                        self.initial_window_loc,
                        restored_sz,
                    )));
                }
            }
        }

        let target_out = data.output_at_point(event.location);
        if let Some(out) = &target_out {
            let name = out.name();
            if !data.shell.active_output.is_empty() && data.shell.active_output != name {
                let _ = data.shell.set_active_output(&name, &data.theme);
            }
        }
        if let Some(surf) = self.window.wl_surface() {
            let pref = data.surface_preferred_scale(&surf);
            data.apply_scale_to_surface_tree(&surf, pref);
        }
        let work = target_out
            .as_ref()
            .map(|o| data.work_area_for_output(o))
            .unwrap_or_else(|| data.work_area());
        let out_origin = target_out
            .as_ref()
            .and_then(|o| data.space.output_geometry(o))
            .map(|g| g.loc)
            .unwrap_or_default();

        let min_y = work.loc.y + data.ssd_top_inset(&self.window);
        let new_loc = (
            self.initial_window_loc.x + delta.x.round() as i32,
            (self.initial_window_loc.y + delta.y.round() as i32).max(min_y),
        );
        data.space.map_element(self.window.clone(), new_loc, false);
        data.shell.mark_backdrop_dirty();

        let px = event.location.x as f32;
        let py = event.location.y as f32;
        let gx0 = work.loc.x as f32;
        let gx1 = (work.loc.x + work.size.w) as f32;
        let lx = (work.loc.x - out_origin.x) as f32;
        let ly = (work.loc.y - out_origin.y) as f32;
        let work_h = work.size.h.max(1) as f32;
        let half_w = (work.size.w / 2).max(320) as f32;
        let margin = 8.0_f32;

        let preview = if px <= gx0 + 14.0 {
            Some((
                crate::handlers::WindowSnap::Left,
                rage_ui::Rect::new(lx + margin, ly + margin, half_w - margin * 1.5, work_h - margin * 2.0),
            ))
        } else if px >= gx1 - 14.0 {
            Some((
                crate::handlers::WindowSnap::Right,
                rage_ui::Rect::new(
                    lx + half_w + margin * 0.5,
                    ly + margin,
                    (work.size.w as f32 - half_w) - margin * 1.5,
                    work_h - margin * 2.0,
                ),
            ))
        } else if py <= work.loc.y as f32 + 2.0 {
            Some((
                crate::handlers::WindowSnap::Maximize,
                rage_ui::Rect::new(lx + margin, ly + margin, work.size.w as f32 - margin * 2.0, work_h - margin * 2.0),
            ))
        } else {
            None
        };
        self.snap_zone = preview.map(|(z, _)| z);
        data.shell.set_snap_preview(preview);
    }

    fn relative_motion(
        &mut self,
        data: &mut RageState,
        handle: &mut PointerInnerHandle<'_, RageState>,
        focus: Option<(<RageState as smithay::input::SeatHandler>::PointerFocus, Point<f64, Logical>)>,
        event: &RelativeMotionEvent,
    ) {
        handle.relative_motion(data, focus, event);
    }

    fn button(
        &mut self,
        data: &mut RageState,
        handle: &mut PointerInnerHandle<'_, RageState>,
        event: &ButtonEvent,
    ) {
        handle.button(data, event);
        if handle.current_pressed().is_empty() && event.state == ButtonState::Released {
            handle.unset_grab(self, data, event.serial, event.time, true);
        }
    }

    fn axis(&mut self, data: &mut RageState, handle: &mut PointerInnerHandle<'_, RageState>, details: AxisFrame) {
        handle.axis(data, details);
    }

    fn frame(&mut self, data: &mut RageState, handle: &mut PointerInnerHandle<'_, RageState>) {
        handle.frame(data);
    }

    fn gesture_swipe_begin(&mut self, data: &mut RageState, handle: &mut PointerInnerHandle<'_, RageState>, event: &GestureSwipeBeginEvent) {
        handle.gesture_swipe_begin(data, event);
    }
    fn gesture_swipe_update(&mut self, data: &mut RageState, handle: &mut PointerInnerHandle<'_, RageState>, event: &GestureSwipeUpdateEvent) {
        handle.gesture_swipe_update(data, event);
    }
    fn gesture_swipe_end(&mut self, data: &mut RageState, handle: &mut PointerInnerHandle<'_, RageState>, event: &GestureSwipeEndEvent) {
        handle.gesture_swipe_end(data, event);
    }
    fn gesture_pinch_begin(&mut self, data: &mut RageState, handle: &mut PointerInnerHandle<'_, RageState>, event: &GesturePinchBeginEvent) {
        handle.gesture_pinch_begin(data, event);
    }
    fn gesture_pinch_update(&mut self, data: &mut RageState, handle: &mut PointerInnerHandle<'_, RageState>, event: &GesturePinchUpdateEvent) {
        handle.gesture_pinch_update(data, event);
    }
    fn gesture_pinch_end(&mut self, data: &mut RageState, handle: &mut PointerInnerHandle<'_, RageState>, event: &GesturePinchEndEvent) {
        handle.gesture_pinch_end(data, event);
    }
    fn gesture_hold_begin(&mut self, data: &mut RageState, handle: &mut PointerInnerHandle<'_, RageState>, event: &GestureHoldBeginEvent) {
        handle.gesture_hold_begin(data, event);
    }
    fn gesture_hold_end(&mut self, data: &mut RageState, handle: &mut PointerInnerHandle<'_, RageState>, event: &GestureHoldEndEvent) {
        handle.gesture_hold_end(data, event);
    }

    fn start_data(&self) -> &GrabStartData<RageState> {
        &self.start_data
    }

    fn unset(&mut self, data: &mut RageState) {
        data.shell.set_snap_preview(None);
        if let Some(zone) = self.snap_zone.take() {
            data.snap_window(&self.window, zone);
        }
    }
}

pub struct ResizeSurfaceGrab {
    pub start_data: GrabStartData<RageState>,
    pub window: Window,
    pub edges: xdg_toplevel::ResizeEdge,
    pub initial_window_loc: Point<i32, Logical>,
    pub initial_window_size: Size<i32, Logical>,
    last_configured_size: Size<i32, Logical>,
    pending_target_size: Size<i32, Logical>,
    pending_target_loc: Point<i32, Logical>,
    last_configure_at: Option<Instant>,
}

impl ResizeSurfaceGrab {
    pub fn new(
        start_data: GrabStartData<RageState>,
        window: Window,
        edges: xdg_toplevel::ResizeEdge,
        initial_window_loc: Point<i32, Logical>,
        initial_window_size: Size<i32, Logical>,
    ) -> Self {
        Self {
            start_data,
            window,
            edges,
            initial_window_loc,
            initial_window_size,
            last_configured_size: initial_window_size,
            pending_target_size: initial_window_size,
            pending_target_loc: initial_window_loc,
            last_configure_at: None,
        }
    }

    fn apply_resize_geometry(
        &self,
        data: &mut RageState,
        loc: Point<i32, Logical>,
        size: Size<i32, Logical>,
        anchor_moved: bool,
        resizing: bool,
    ) {
        if anchor_moved {
            data.space.map_element(self.window.clone(), loc, false);
        }
        if let Some(tl) = self.window.toplevel() {
            tl.with_pending_state(|state| {
                state.states.unset(xdg_toplevel::State::Maximized);
                if resizing {
                    state.states.set(xdg_toplevel::State::Resizing);
                } else {
                    state.states.unset(xdg_toplevel::State::Resizing);
                }
                state.size = Some(size);
            });
            tl.send_configure();
        } else if let Some(x11) = self.window.x11_surface() {
            let _ = x11.set_maximized(false);
            let cur_loc = data
                .space
                .element_location(&self.window)
                .unwrap_or(loc);
            let _ = x11.configure(Some(smithay::utils::Rectangle::new(cur_loc, size)));
        }
        data.shell.mark_backdrop_dirty();
    }
}

impl PointerGrab<RageState> for ResizeSurfaceGrab {
    fn motion(
        &mut self,
        data: &mut RageState,
        handle: &mut PointerInnerHandle<'_, RageState>,
        _focus: Option<(<RageState as smithay::input::SeatHandler>::PointerFocus, Point<f64, Logical>)>,
        event: &MotionEvent,
    ) {
        handle.motion(data, None, event);
        let delta = event.location - self.start_data.location;
        let dx = delta.x.round() as i32;
        let dy = delta.y.round() as i32;

        let mut new_w = self.initial_window_size.w;
        let mut new_h = self.initial_window_size.h;
        let mut anchor_left = false;
        let mut anchor_top = false;

        match self.edges {
            xdg_toplevel::ResizeEdge::Right
            | xdg_toplevel::ResizeEdge::TopRight
            | xdg_toplevel::ResizeEdge::BottomRight => new_w += dx,
            xdg_toplevel::ResizeEdge::Left
            | xdg_toplevel::ResizeEdge::TopLeft
            | xdg_toplevel::ResizeEdge::BottomLeft => {
                new_w -= dx;
                anchor_left = true;
            }
            _ => {}
        }
        match self.edges {
            xdg_toplevel::ResizeEdge::Bottom
            | xdg_toplevel::ResizeEdge::BottomLeft
            | xdg_toplevel::ResizeEdge::BottomRight => new_h += dy,
            xdg_toplevel::ResizeEdge::Top
            | xdg_toplevel::ResizeEdge::TopLeft
            | xdg_toplevel::ResizeEdge::TopRight => {
                new_h -= dy;
                anchor_top = true;
            }
            _ => {}
        }

        let (client_min, client_max) = data.window_size_limits(&self.window);
        let min_w = if client_min.w > 0 { client_min.w } else { 240 };
        let min_h = if client_min.h > 0 { client_min.h } else { 180 };
        let work = data
            .output_for_window(&self.window)
            .map(|o| data.work_area_for_output(&o))
            .unwrap_or_else(|| data.work_area());
        let top_min = work.loc.y + data.ssd_top_inset(&self.window);
        let initial_bottom = self.initial_window_loc.y + self.initial_window_size.h;

        let mut new_w = new_w.max(min_w);
        if client_max.w > 0 {
            new_w = new_w.min(client_max.w.max(min_w));
        }
        let mut new_h = new_h.max(min_h);
        if client_max.h > 0 {
            new_h = new_h.min(client_max.h.max(min_h));
        }
        if anchor_top {
            let max_h = (initial_bottom - top_min).max(min_h);
            new_h = new_h.min(max_h);
        }

        let new_x = if anchor_left {
            self.initial_window_loc.x + (self.initial_window_size.w - new_w)
        } else {
            self.initial_window_loc.x
        };
        let new_y = if anchor_top {
            initial_bottom - new_h
        } else {
            self.initial_window_loc.y
        };
        let target_size: Size<i32, Logical> = (new_w, new_h).into();
        let target_loc: Point<i32, Logical> = (new_x, new_y).into();
        self.pending_target_size = target_size;
        self.pending_target_loc = target_loc;

        if target_size == self.last_configured_size {
            return;
        }
        if self
            .last_configure_at
            .is_some_and(|t| t.elapsed() < Duration::from_millis(8))
        {
            return;
        }
        self.apply_resize_geometry(data, target_loc, target_size, anchor_left || anchor_top, true);
        self.last_configured_size = target_size;
        self.last_configure_at = Some(Instant::now());
    }

    fn relative_motion(
        &mut self,
        data: &mut RageState,
        handle: &mut PointerInnerHandle<'_, RageState>,
        focus: Option<(<RageState as smithay::input::SeatHandler>::PointerFocus, Point<f64, Logical>)>,
        event: &RelativeMotionEvent,
    ) {
        handle.relative_motion(data, focus, event);
    }

    fn button(
        &mut self,
        data: &mut RageState,
        handle: &mut PointerInnerHandle<'_, RageState>,
        event: &ButtonEvent,
    ) {
        handle.button(data, event);
        if handle.current_pressed().is_empty() && event.state == ButtonState::Released {
            handle.unset_grab(self, data, event.serial, event.time, true);
        }
    }

    fn axis(&mut self, data: &mut RageState, handle: &mut PointerInnerHandle<'_, RageState>, details: AxisFrame) {
        handle.axis(data, details);
    }

    fn frame(&mut self, data: &mut RageState, handle: &mut PointerInnerHandle<'_, RageState>) {
        handle.frame(data);
    }

    fn gesture_swipe_begin(&mut self, data: &mut RageState, handle: &mut PointerInnerHandle<'_, RageState>, event: &GestureSwipeBeginEvent) {
        handle.gesture_swipe_begin(data, event);
    }
    fn gesture_swipe_update(&mut self, data: &mut RageState, handle: &mut PointerInnerHandle<'_, RageState>, event: &GestureSwipeUpdateEvent) {
        handle.gesture_swipe_update(data, event);
    }
    fn gesture_swipe_end(&mut self, data: &mut RageState, handle: &mut PointerInnerHandle<'_, RageState>, event: &GestureSwipeEndEvent) {
        handle.gesture_swipe_end(data, event);
    }
    fn gesture_pinch_begin(&mut self, data: &mut RageState, handle: &mut PointerInnerHandle<'_, RageState>, event: &GesturePinchBeginEvent) {
        handle.gesture_pinch_begin(data, event);
    }
    fn gesture_pinch_update(&mut self, data: &mut RageState, handle: &mut PointerInnerHandle<'_, RageState>, event: &GesturePinchUpdateEvent) {
        handle.gesture_pinch_update(data, event);
    }
    fn gesture_pinch_end(&mut self, data: &mut RageState, handle: &mut PointerInnerHandle<'_, RageState>, event: &GesturePinchEndEvent) {
        handle.gesture_pinch_end(data, event);
    }
    fn gesture_hold_begin(&mut self, data: &mut RageState, handle: &mut PointerInnerHandle<'_, RageState>, event: &GestureHoldBeginEvent) {
        handle.gesture_hold_begin(data, event);
    }
    fn gesture_hold_end(&mut self, data: &mut RageState, handle: &mut PointerInnerHandle<'_, RageState>, event: &GestureHoldEndEvent) {
        handle.gesture_hold_end(data, event);
    }

    fn start_data(&self) -> &GrabStartData<RageState> {
        &self.start_data
    }

    fn unset(&mut self, data: &mut RageState) {
        let size_changed = self.pending_target_size != self.last_configured_size;
        let anchor_moved = matches!(
            self.edges,
            xdg_toplevel::ResizeEdge::Left
                | xdg_toplevel::ResizeEdge::Top
                | xdg_toplevel::ResizeEdge::TopLeft
                | xdg_toplevel::ResizeEdge::TopRight
                | xdg_toplevel::ResizeEdge::BottomLeft
        );
        if size_changed {
            self.apply_resize_geometry(
                data,
                self.pending_target_loc,
                self.pending_target_size,
                anchor_moved,
                false,
            );
            self.last_configured_size = self.pending_target_size;
        } else if let Some(tl) = self.window.toplevel() {
            tl.with_pending_state(|state| {
                state.states.unset(xdg_toplevel::State::Resizing);
            });
            tl.send_configure();
        }
    }
}
