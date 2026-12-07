//! Additional Wayland compositor protocol implementations:
//! - `ext_foreign_toplevel_list_v1` (taskbar/overview/screencast window handle enumeration)
//! - `wp_tearing_control_manager_v1` (direct-scanout vsync/async presentation hints)
//! - `zwlr_output_manager_v1` (dynamic multi-output configuration & hotplug advertisement)

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use smithay::{
    delegate_foreign_toplevel_list,
    desktop::Window,
    output::{Mode, Output, Scale},
    reexports::wayland_server::{
        protocol::wl_output, Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New,
        Resource, WEnum,
    },
    utils::{Point, Size, Transform},
    wayland::{
        foreign_toplevel_list::{
            ForeignToplevelHandle, ForeignToplevelListHandler, ForeignToplevelListState,
        },
        seat::WaylandFocus,
    },
};
use wayland_protocols::wp::tearing_control::v1::server::{
    wp_tearing_control_manager_v1::{self, WpTearingControlManagerV1},
    wp_tearing_control_v1::{self, PresentationHint, WpTearingControlV1},
};
use wayland_protocols_wlr::output_management::v1::server::{
    zwlr_output_configuration_head_v1::{self, ZwlrOutputConfigurationHeadV1},
    zwlr_output_configuration_v1::{self, ZwlrOutputConfigurationV1},
    zwlr_output_head_v1::{self, AdaptiveSyncState, ZwlrOutputHeadV1},
    zwlr_output_manager_v1::{self, ZwlrOutputManagerV1},
    zwlr_output_mode_v1::{self, ZwlrOutputModeV1},
};

use crate::state::{surface_window_id, window_key, RageState};

/// Tracked per-manager advertised heads so output changes broadcast cleanly.
struct OutputHeadBinding {
    output: Output,
    head: ZwlrOutputHeadV1,
    modes: Vec<(Mode, ZwlrOutputModeV1)>,
}

/// Pending head configuration changes accumulated by a `zwlr_output_configuration_v1` object.
#[derive(Default, Clone)]
pub struct PendingHeadConfig {
    pub enabled: bool,
    pub mode: Option<Mode>,
    pub custom_size: Option<(Size<i32, smithay::utils::Physical>, i32)>,
    pub position: Option<Point<i32, smithay::utils::Logical>>,
    pub scale: Option<f64>,
    pub transform: Option<Transform>,
}

#[derive(Default)]
pub struct OutputConfigShared {
    serial: u32,
    heads: HashMap<u32, (String, PendingHeadConfig)>,
}

/// Shared compositor state for `zwlr_output_manager_v1` advertisement & atomic apply.
pub struct WlrOutputManagementState {
    pub serial: u32,
    managers: Vec<(ZwlrOutputManagerV1, Vec<OutputHeadBinding>)>,
}

impl Default for WlrOutputManagementState {
    fn default() -> Self {
        Self {
            serial: 1,
            managers: Vec::new(),
        }
    }
}

/// Tracks `ext_foreign_toplevel_handle_v1` instances alongside cached `(title, app_id)`.
pub type ForeignToplevelCache = HashMap<u64, (ForeignToplevelHandle, String, String)>;

impl ForeignToplevelListHandler for RageState {
    fn foreign_toplevel_list_state(&mut self) -> &mut ForeignToplevelListState {
        &mut self.foreign_toplevel_list_state
    }
}
delegate_foreign_toplevel_list!(RageState);

/// Validates an incoming output configuration request against current compositor constraints.
pub(crate) fn validate_output_head_config(cfg: &PendingHeadConfig) -> bool {
    if !cfg.enabled {
        return true;
    }
    if let Some(scale) = cfg.scale {
        if !scale.is_finite() || !(0.5..=4.0).contains(&scale) {
            return false;
        }
    }
    if let Some((sz, _)) = cfg.custom_size {
        if sz.w < 320 || sz.h < 240 {
            return false;
        }
    }
    true
}

impl RageState {
    /// Registers Stage 1.3 protocol globals (`wp_tearing_control_manager_v1` & `zwlr_output_manager_v1`).
    pub(crate) fn init_extra_protocol_globals(dh: &DisplayHandle) {
        dh.create_global::<Self, WpTearingControlManagerV1, ()>(1, ());
        dh.create_global::<Self, ZwlrOutputManagerV1, ()>(4, ());
    }

    /// Synchronizes `ext_foreign_toplevel_list_v1` handles with currently mapped windows.
    pub fn sync_foreign_toplevels(&mut self) {
        let mut live_keys = Vec::new();
        let windows: Vec<Window> = self.space.elements().cloned().collect();
        for w in windows {
            let Some(key) = window_key(&w) else {
                continue;
            };
            live_keys.push(key);
            let (title_opt, app_opt) = crate::handlers::window_title_and_app_id(&w);
            let title = title_opt.unwrap_or_else(|| "RageOS".to_string());
            let app_id = app_opt.unwrap_or_default();

            if let Some((handle, prev_title, prev_app_id)) = self.foreign_toplevel_handles.get_mut(&key)
            {
                let mut changed = false;
                if prev_title != &title {
                    *prev_title = title.clone();
                    handle.send_title(&title);
                    changed = true;
                }
                if prev_app_id != &app_id {
                    *prev_app_id = app_id.clone();
                    handle.send_app_id(&app_id);
                    changed = true;
                }
                if changed {
                    handle.send_done();
                }
            } else {
                let handle = self
                    .foreign_toplevel_list_state
                    .new_toplevel::<Self>(title.clone(), app_id.clone());
                self.foreign_toplevel_handles
                    .insert(key, (handle, title, app_id));
            }
        }

        let stale: Vec<u64> = self
            .foreign_toplevel_handles
            .keys()
            .filter(|k| !live_keys.contains(k))
            .copied()
            .collect();
        for key in stale {
            if let Some((handle, _, _)) = self.foreign_toplevel_handles.remove(&key) {
                handle.send_closed();
                self.foreign_toplevel_list_state.remove_toplevel(&handle);
            }
        }
    }

    /// Returns true if `window` requested `wp_tearing_control_v1::PresentationHint::Async`.
    pub fn window_requests_async_tearing(&self, window: &Window) -> bool {
        window
            .wl_surface()
            .and_then(|s| self.surface_tearing_async.get(&surface_window_id(&s)).copied())
            .unwrap_or(false)
    }

    /// Broadcasts current mapped output topology to all connected `zwlr_output_manager_v1` clients.
    pub fn broadcast_wlr_output_state(&mut self) {
        self.wlr_output_mgr.serial = self.wlr_output_mgr.serial.wrapping_add(1).max(1);
        let serial = self.wlr_output_mgr.serial;
        let outputs: Vec<Output> = self.space.outputs().cloned().collect();
        let geometries: HashMap<String, _> = outputs
            .iter()
            .filter_map(|o| self.space.output_geometry(o).map(|g| (o.name(), g)))
            .collect();

        self.wlr_output_mgr.managers.retain(|(mgr, _)| mgr.is_alive());
        let dh = self.display_handle.clone();
        for (mgr, bindings) in &mut self.wlr_output_mgr.managers {
            for old in bindings.drain(..) {
                for (_, m) in old.modes {
                    m.finished();
                }
                old.head.finished();
            }
            if let Some(client) = mgr.client() {
                for out in &outputs {
                    if let Some(binding) = emit_wlr_head(
                        &dh,
                        &client,
                        mgr,
                        out,
                        geometries.get(&out.name()).map(|g| g.loc),
                    ) {
                        bindings.push(binding);
                    }
                }
            }
            mgr.done(serial);
        }
    }
}

fn wl_transform_from_smithay(t: Transform) -> wl_output::Transform {
    match t {
        Transform::Normal => wl_output::Transform::Normal,
        Transform::_90 => wl_output::Transform::_90,
        Transform::_180 => wl_output::Transform::_180,
        Transform::_270 => wl_output::Transform::_270,
        Transform::Flipped => wl_output::Transform::Flipped,
        Transform::Flipped90 => wl_output::Transform::Flipped90,
        Transform::Flipped180 => wl_output::Transform::Flipped180,
        Transform::Flipped270 => wl_output::Transform::Flipped270,
    }
}

fn smithay_transform_from_wl(t: WEnum<wl_output::Transform>) -> Option<Transform> {
    match t {
        WEnum::Value(wl_output::Transform::Normal) => Some(Transform::Normal),
        WEnum::Value(wl_output::Transform::_90) => Some(Transform::_90),
        WEnum::Value(wl_output::Transform::_180) => Some(Transform::_180),
        WEnum::Value(wl_output::Transform::_270) => Some(Transform::_270),
        WEnum::Value(wl_output::Transform::Flipped) => Some(Transform::Flipped),
        WEnum::Value(wl_output::Transform::Flipped90) => Some(Transform::Flipped90),
        WEnum::Value(wl_output::Transform::Flipped180) => Some(Transform::Flipped180),
        WEnum::Value(wl_output::Transform::Flipped270) => Some(Transform::Flipped270),
        _ => None,
    }
}

fn emit_wlr_head(
    dh: &DisplayHandle,
    client: &Client,
    mgr: &ZwlrOutputManagerV1,
    output: &Output,
    loc: Option<Point<i32, smithay::utils::Logical>>,
) -> Option<OutputHeadBinding> {
    let head = client
        .create_resource::<ZwlrOutputHeadV1, (), RageState>(dh, mgr.version(), ())
        .ok()?;
    mgr.head(&head);
    head.name(output.name());
    head.description(output.description());
    let phys = output.physical_properties().size;
    head.physical_size(phys.w, phys.h);

    let mut modes_out = Vec::new();
    let cur_mode = output.current_mode();
    let pref_mode = output.preferred_mode();
    let mut emitted_current: Option<ZwlrOutputModeV1> = None;

    for m in output.modes() {
        if let Ok(mode_res) =
            client.create_resource::<ZwlrOutputModeV1, (), RageState>(dh, mgr.version().min(3), ())
        {
            head.mode(&mode_res);
            mode_res.size(m.size.w, m.size.h);
            mode_res.refresh(m.refresh);
            if pref_mode == Some(m) {
                mode_res.preferred();
            }
            if cur_mode == Some(m) {
                emitted_current = Some(mode_res.clone());
            }
            modes_out.push((m, mode_res));
        }
    }
    if let (Some(cm), None) = (cur_mode, &emitted_current) {
        if let Ok(mode_res) =
            client.create_resource::<ZwlrOutputModeV1, (), RageState>(dh, mgr.version().min(3), ())
        {
            head.mode(&mode_res);
            mode_res.size(cm.size.w, cm.size.h);
            mode_res.refresh(cm.refresh);
            mode_res.preferred();
            emitted_current = Some(mode_res.clone());
            modes_out.push((cm, mode_res));
        }
    }

    head.enabled(1);
    if let Some(cm_res) = emitted_current {
        head.current_mode(&cm_res);
    }
    let pos = loc.unwrap_or_else(|| output.current_location());
    head.position(pos.x, pos.y);
    head.transform(wl_transform_from_smithay(output.current_transform()));
    head.scale(output.current_scale().fractional_scale());
    if head.version() >= 2 {
        let props = output.physical_properties();
        head.make(props.make);
        head.model(props.model);
        head.serial_number(String::new());
    }
    if head.version() >= 4 {
        head.adaptive_sync(AdaptiveSyncState::Disabled);
    }

    Some(OutputHeadBinding {
        output: output.clone(),
        head,
        modes: modes_out,
    })
}

impl GlobalDispatch<WpTearingControlManagerV1, ()> for RageState {
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<WpTearingControlManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<WpTearingControlManagerV1, ()> for RageState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &WpTearingControlManagerV1,
        request: wp_tearing_control_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let wp_tearing_control_manager_v1::Request::GetTearingControl { id, surface } = request {
            let sid = surface_window_id(&surface);
            data_init.init(id, sid);
        }
    }
}

impl Dispatch<WpTearingControlV1, u64> for RageState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &WpTearingControlV1,
        request: wp_tearing_control_v1::Request,
        data: &u64,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wp_tearing_control_v1::Request::SetPresentationHint { hint } => {
                let is_async = matches!(hint, WEnum::Value(PresentationHint::Async));
                state.surface_tearing_async.insert(*data, is_async);
            }
            wp_tearing_control_v1::Request::Destroy => {
                state.surface_tearing_async.remove(data);
            }
            _ => {}
        }
    }
}

impl GlobalDispatch<ZwlrOutputManagerV1, ()> for RageState {
    fn bind(
        state: &mut Self,
        dh: &DisplayHandle,
        client: &Client,
        resource: New<ZwlrOutputManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let mgr = data_init.init(resource, ());
        let mut bindings = Vec::new();
        let outputs: Vec<Output> = state.space.outputs().cloned().collect();
        for out in outputs {
            let loc = state.space.output_geometry(&out).map(|g| g.loc);
            if let Some(binding) = emit_wlr_head(dh, client, &mgr, &out, loc) {
                bindings.push(binding);
            }
        }
        mgr.done(state.wlr_output_mgr.serial);
        state.wlr_output_mgr.managers.push((mgr, bindings));
    }
}

impl Dispatch<ZwlrOutputManagerV1, ()> for RageState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ZwlrOutputManagerV1,
        request: zwlr_output_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            zwlr_output_manager_v1::Request::CreateConfiguration { id, serial } => {
                let cfg = data_init.init(
                    id,
                    Arc::new(Mutex::new(OutputConfigShared {
                        serial,
                        heads: HashMap::new(),
                    })),
                );
                if serial != state.wlr_output_mgr.serial {
                    cfg.cancelled();
                }
            }
            zwlr_output_manager_v1::Request::Stop => {
                state.wlr_output_mgr.managers.retain(|(m, _)| m != resource);
                resource.finished();
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwlrOutputHeadV1, ()> for RageState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &ZwlrOutputHeadV1,
        _request: zwlr_output_head_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}

impl Dispatch<ZwlrOutputModeV1, ()> for RageState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &ZwlrOutputModeV1,
        _request: zwlr_output_mode_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}

impl Dispatch<ZwlrOutputConfigurationV1, Arc<Mutex<OutputConfigShared>>> for RageState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ZwlrOutputConfigurationV1,
        request: zwlr_output_configuration_v1::Request,
        data: &Arc<Mutex<OutputConfigShared>>,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let resolve_head = |state: &RageState, head_res: &ZwlrOutputHeadV1| -> Option<Output> {
            state.wlr_output_mgr.managers.iter().find_map(|(_, bs)| {
                bs.iter()
                    .find(|b| &b.head == head_res)
                    .map(|b| b.output.clone())
            })
        };

        match request {
            zwlr_output_configuration_v1::Request::EnableHead { id, head } => {
                let out_name = resolve_head(state, &head)
                    .map(|o| o.name())
                    .unwrap_or_default();
                let key = head.id().protocol_id();
                if let Ok(mut g) = data.lock() {
                    g.heads.insert(
                        key,
                        (
                            out_name,
                            PendingHeadConfig {
                                enabled: true,
                                ..Default::default()
                            },
                        ),
                    );
                }
                data_init.init(id, (data.clone(), key));
            }
            zwlr_output_configuration_v1::Request::DisableHead { head } => {
                let out_name = resolve_head(state, &head)
                    .map(|o| o.name())
                    .unwrap_or_default();
                let key = head.id().protocol_id();
                if let Ok(mut g) = data.lock() {
                    g.heads.insert(
                        key,
                        (
                            out_name,
                            PendingHeadConfig {
                                enabled: false,
                                ..Default::default()
                            },
                        ),
                    );
                }
            }
            zwlr_output_configuration_v1::Request::Test => {
                let valid = data.lock().is_ok_and(|g| {
                    g.serial == state.wlr_output_mgr.serial
                        && !g.heads.is_empty()
                        && g.heads.values().all(|(n, c)| !n.is_empty() && validate_output_head_config(c))
                });
                if valid {
                    resource.succeeded();
                } else {
                    resource.failed();
                }
            }
            zwlr_output_configuration_v1::Request::Apply => {
                let snapshot = data.lock().ok().map(|g| (g.serial, g.heads.clone()));
                let Some((cfg_serial, heads)) = snapshot else {
                    resource.failed();
                    return;
                };
                if cfg_serial != state.wlr_output_mgr.serial
                    || heads.is_empty()
                    || !heads.values().all(|(n, c)| !n.is_empty() && validate_output_head_config(c))
                {
                    resource.failed();
                    return;
                }
                for (out_name, cfg) in heads.into_values() {
                    let Some(out) = state.space.outputs().find(|o| o.name() == out_name).cloned()
                    else {
                        continue;
                    };
                    if !cfg.enabled {
                        state.space.unmap_output(&out);
                        state.shell.remove_output(&out_name, &state.theme);
                        continue;
                    }
                    let next_mode = cfg.mode.or_else(|| {
                        cfg.custom_size.map(|(sz, refresh)| Mode {
                            size: sz,
                            refresh: if refresh > 0 { refresh } else { 60_000 },
                        })
                    });
                    let next_scale = cfg.scale.map(Scale::Fractional);
                    let next_loc = cfg.position;
                    out.change_current_state(next_mode, cfg.transform, next_scale, next_loc);
                    let mapped_loc = next_loc.unwrap_or_else(|| out.current_location());
                    state.space.map_output(&out, mapped_loc);

                    let eff_scale = out.current_scale().fractional_scale();
                    let phys = out
                        .current_mode()
                        .map(|m| m.size)
                        .unwrap_or_else(|| (1280, 800).into());
                    let logical = crate::state::scaled_logical_size(phys.w, phys.h, eff_scale);
                    let is_primary = mapped_loc == Point::from((0, 0));
                    state.shell.sync_output(
                        &out_name,
                        logical,
                        eff_scale,
                        is_primary,
                        0,
                        None,
                        &state.theme,
                    );
                    if is_primary {
                        if let Some(m) = next_mode {
                            state.pending_display_mode = Some((m.size.w, m.size.h));
                        }
                    }
                }
                state.sync_fullscreen_windows();
                state.sync_fractional_scales();
                state.broadcast_wlr_output_state();
                resource.succeeded();
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwlrOutputConfigurationHeadV1, (Arc<Mutex<OutputConfigShared>>, u32)> for RageState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &ZwlrOutputConfigurationHeadV1,
        request: zwlr_output_configuration_head_v1::Request,
        data: &(Arc<Mutex<OutputConfigShared>>, u32),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let (shared, key) = data;
        match request {
            zwlr_output_configuration_head_v1::Request::SetMode { mode } => {
                let resolved_mode = state.wlr_output_mgr.managers.iter().find_map(|(_, bs)| {
                    bs.iter()
                        .flat_map(|b| b.modes.iter())
                        .find(|(_, mr)| mr == &mode)
                        .map(|(m, _)| *m)
                });
                if let Ok(mut g) = shared.lock() {
                    if let Some((_, cfg)) = g.heads.get_mut(key) {
                        cfg.mode = resolved_mode;
                    }
                }
            }
            zwlr_output_configuration_head_v1::Request::SetCustomMode {
                width,
                height,
                refresh,
            } => {
                if let Ok(mut g) = shared.lock() {
                    if let Some((_, cfg)) = g.heads.get_mut(key) {
                        cfg.custom_size = Some((Size::from((width, height)), refresh));
                    }
                }
            }
            zwlr_output_configuration_head_v1::Request::SetPosition { x, y } => {
                if let Ok(mut g) = shared.lock() {
                    if let Some((_, cfg)) = g.heads.get_mut(key) {
                        cfg.position = Some(Point::from((x, y)));
                    }
                }
            }
            zwlr_output_configuration_head_v1::Request::SetTransform { transform } => {
                if let Some(t) = smithay_transform_from_wl(transform) {
                    if let Ok(mut g) = shared.lock() {
                        if let Some((_, cfg)) = g.heads.get_mut(key) {
                            cfg.transform = Some(t);
                        }
                    }
                }
            }
            zwlr_output_configuration_head_v1::Request::SetScale { scale } => {
                if let Ok(mut g) = shared.lock() {
                    if let Some((_, cfg)) = g.heads.get_mut(key) {
                        cfg.scale = Some(scale);
                    }
                }
            }
            zwlr_output_configuration_head_v1::Request::SetAdaptiveSync { .. } => {}
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_wlr_output_head_config_bounds() {
        assert!(validate_output_head_config(&PendingHeadConfig {
            enabled: false,
            ..Default::default()
        }));
        assert!(validate_output_head_config(&PendingHeadConfig {
            enabled: true,
            scale: Some(1.5),
            custom_size: Some(((1920, 1080).into(), 120_000)),
            ..Default::default()
        }));
        assert!(!validate_output_head_config(&PendingHeadConfig {
            enabled: true,
            scale: Some(0.1),
            ..Default::default()
        }));
        assert!(!validate_output_head_config(&PendingHeadConfig {
            enabled: true,
            custom_size: Some(((100, 100).into(), 60_000)),
            ..Default::default()
        }));
    }
}
