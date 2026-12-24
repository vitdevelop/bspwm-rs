//! `wlr-output-management-unstable-v1`: `wlr-randr`, `kanshi` and
//! `nwg-displays` list outputs (name, modes, position, scale) and change
//! them.
//!
//! bspwm leaves this to `xrandr`/RandR; here it is the protocol form of
//! `bspc output` (`docs/design.md`, "Configuration beyond bspwm") and shares
//! its machinery: heads mirror `crate::hardware::HwModel`, and an applied
//! configuration becomes the same validated, queued changes `bspc output`
//! makes, applied by `crate::ipc::apply_hardware_now`.
//!
//! Supported: mode (including custom modes that match a real one), position,
//! scale, transform, adaptive sync (variable refresh rate, version 4: the
//! `bspc output --vrr` of a DRM output whose connector is `vrr_capable`), and
//! switching a virtual (`HEADLESS-N`) output off, which removes it.
//! Not supported, and reported as a failed configuration: turning a real
//! output off, adaptive sync on an output that cannot do it. A configuration
//! the backend refuses part-way through applying (a mode switch, adaptive
//! sync) is undone for the outputs it names before `failed` is sent.
//!
//! Heads are diffed after every event-loop turn ([`sync`]).

use std::collections::HashMap;
use std::sync::Mutex;

use bsp_ipc::command::{OutputAction, OutputMode};
use smithay::reexports::wayland_server::backend::ClientId;
use smithay::reexports::wayland_server::protocol::wl_output;
use smithay::reexports::wayland_server::{Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum};
use wayland_protocols_wlr::output_management::v1::server::{
    zwlr_output_configuration_head_v1::{self, ZwlrOutputConfigurationHeadV1},
    zwlr_output_configuration_v1::{self, ZwlrOutputConfigurationV1},
    zwlr_output_head_v1::{AdaptiveSyncState, ZwlrOutputHeadV1},
    zwlr_output_manager_v1::{self, ZwlrOutputManagerV1},
    zwlr_output_mode_v1::ZwlrOutputModeV1,
};

use crate::hardware::HwOutput;
use crate::state::{Backend, State};

/// User data of a mode object: which head and which mode it stands for.
pub struct ModeData {
    head: String,
    mode: OutputMode,
}

/// User data of a head object: the output's name.
pub struct HeadData(String);

/// A requested change to one head.
#[derive(Default, Clone)]
struct Change {
    mode: Option<OutputMode>,
    position: Option<(i32, i32)>,
    scale: Option<f64>,
    transform: Option<bsp_ipc::command::OutputTransform>,
    adaptive_sync: Option<bool>,
}

/// User data of a configuration object.
pub struct ConfigData(Mutex<Config>);

struct Config {
    serial: u32,
    /// `(head name, enabled, change)`.
    heads: Vec<(String, bool, Change)>,
    used: bool,
}

/// User data of a configuration-head object.
pub struct ConfigHeadData {
    config: ZwlrOutputConfigurationV1,
    head: String,
}

struct HeadEntry {
    head: ZwlrOutputHeadV1,
    modes: Vec<(OutputMode, ZwlrOutputModeV1)>,
    last: HwOutput,
}

struct ManagerEntry {
    manager: ZwlrOutputManagerV1,
    heads: HashMap<String, HeadEntry>,
}

/// Per-protocol state.
#[derive(Default)]
pub struct OutputManagement {
    managers: Vec<ManagerEntry>,
    /// Bumped whenever the set of heads or any head's state changes; a
    /// configuration made against an older serial is `cancelled`.
    serial: u32,
}

fn make_head<Bd: Backend + 'static>(
    dh: &DisplayHandle,
    entry: &mut ManagerEntry,
    client: &Client,
    hw: &HwOutput,
) {
    let version = entry.manager.version();
    let Ok(head) = client.create_resource::<ZwlrOutputHeadV1, HeadData, State<Bd>>(dh, version, HeadData(hw.name.clone())) else {
        return;
    };
    entry.manager.head(&head);
    head.name(hw.name.clone());
    let id = &hw.identity;
    head.description(if id.description.is_empty() { hw.name.clone() } else { id.description.clone() });
    if id.physical_size.0 > 0 && id.physical_size.1 > 0 {
        head.physical_size(id.physical_size.0, id.physical_size.1);
    }
    if version >= 2 && !id.make.is_empty() {
        head.make(id.make.clone());
        head.model(id.model.clone());
    }
    let mut modes = Vec::new();
    for (i, mode) in hw.modes.iter().enumerate() {
        let Ok(mode_obj) = client.create_resource::<ZwlrOutputModeV1, ModeData, State<Bd>>(
            dh,
            head.version(),
            ModeData { head: hw.name.clone(), mode: *mode },
        ) else {
            continue;
        };
        head.mode(&mode_obj);
        mode_obj.size(mode.width, mode.height);
        mode_obj.refresh(mode.refresh_mhz);
        if i == 0 {
            mode_obj.preferred();
        }
        modes.push((*mode, mode_obj));
    }
    send_state(&head, &modes, hw);
    entry.heads.insert(hw.name.clone(), HeadEntry { head, modes, last: hw.clone() });
}

/// Tells a client whether the head is on and, if so, everything about it: the
/// protocol has no mode, position, transform or scale for a disabled head.
fn send_state(head: &ZwlrOutputHeadV1, modes: &[(OutputMode, ZwlrOutputModeV1)], hw: &HwOutput) {
    head.enabled(i32::from(hw.enabled));
    if !hw.enabled {
        return;
    }
    if let Some((_, current)) = modes.iter().find(|(mode, _)| *mode == hw.mode) {
        head.current_mode(current);
    }
    head.position(hw.position.0, hw.position.1);
    head.transform(wl_transform_of(hw.transform));
    head.scale(hw.scale);
    if head.version() >= 4 {
        head.adaptive_sync(adaptive_sync_of(hw.vrr));
    }
}

fn adaptive_sync_of(vrr: bool) -> AdaptiveSyncState {
    if vrr {
        AdaptiveSyncState::Enabled
    } else {
        AdaptiveSyncState::Disabled
    }
}

fn wl_transform_of(t: bsp_ipc::command::OutputTransform) -> wl_output::Transform {
    use bsp_ipc::command::OutputTransform as T;
    match t {
        T::Normal => wl_output::Transform::Normal,
        T::Rotate90 => wl_output::Transform::_90,
        T::Rotate180 => wl_output::Transform::_180,
        T::Rotate270 => wl_output::Transform::_270,
        T::Flipped => wl_output::Transform::Flipped,
        T::Flipped90 => wl_output::Transform::Flipped90,
        T::Flipped180 => wl_output::Transform::Flipped180,
        T::Flipped270 => wl_output::Transform::Flipped270,
    }
}

fn transform_of_wl(t: wl_output::Transform) -> Option<bsp_ipc::command::OutputTransform> {
    use bsp_ipc::command::OutputTransform as T;
    Some(match t {
        wl_output::Transform::Normal => T::Normal,
        wl_output::Transform::_90 => T::Rotate90,
        wl_output::Transform::_180 => T::Rotate180,
        wl_output::Transform::_270 => T::Rotate270,
        wl_output::Transform::Flipped => T::Flipped,
        wl_output::Transform::Flipped90 => T::Flipped90,
        wl_output::Transform::Flipped180 => T::Flipped180,
        wl_output::Transform::Flipped270 => T::Flipped270,
        _ => return None,
    })
}

/// Brings every output-management client up to date with the current outputs.
pub fn sync<Bd: Backend + 'static>(state: &mut State<Bd>) {
    if state.protocols.output_management.managers.is_empty() {
        return;
    }
    let outputs = state.adapter.hw.outputs.clone();
    let dh = state.display_handle.clone();
    let mut entries = std::mem::take(&mut state.protocols.output_management.managers);
    let mut changed = false;
    for entry in &mut entries {
        let Some(client) = entry.manager.client() else {
            continue;
        };
        let mut entry_changed = false;
        // Removed outputs.
        let gone: Vec<String> = entry
            .heads
            .keys()
            .filter(|n| !outputs.iter().any(|o| &o.name == *n))
            .cloned()
            .collect();
        for name in gone {
            if let Some(head) = entry.heads.remove(&name) {
                for (_, mode) in &head.modes {
                    mode.finished();
                }
                head.head.finished();
                entry_changed = true;
            }
        }
        for hw in &outputs {
            match entry.heads.get_mut(&hw.name) {
                None => {
                    make_head::<Bd>(&dh, entry, &client, hw);
                    entry_changed = true;
                }
                Some(head) if head.last.enabled != hw.enabled => {
                    send_state(&head.head, &head.modes, hw);
                    entry_changed = true;
                    head.last = hw.clone();
                }
                // Nothing to say about the settings of one that is off.
                Some(head) if !hw.enabled => head.last = hw.clone(),
                Some(head) => {
                    if head.last.mode != hw.mode {
                        if let Some((_, mode)) = head.modes.iter().find(|(m, _)| *m == hw.mode) {
                            head.head.current_mode(mode);
                        }
                        entry_changed = true;
                    }
                    if head.last.position != hw.position {
                        head.head.position(hw.position.0, hw.position.1);
                        entry_changed = true;
                    }
                    if head.last.transform != hw.transform {
                        head.head.transform(wl_transform_of(hw.transform));
                        entry_changed = true;
                    }
                    if head.last.scale != hw.scale {
                        head.head.scale(hw.scale);
                        entry_changed = true;
                    }
                    if head.last.vrr != hw.vrr && head.head.version() >= 4 {
                        head.head.adaptive_sync(adaptive_sync_of(hw.vrr));
                        entry_changed = true;
                    }
                    head.last = hw.clone();
                }
            }
        }
        changed |= entry_changed;
    }
    if changed {
        state.protocols.output_management.serial = state.protocols.output_management.serial.wrapping_add(1);
        let serial = state.protocols.output_management.serial;
        for entry in &entries {
            entry.manager.done(serial);
        }
    }
    state.protocols.output_management.managers = entries;
}

impl<Bd: Backend + 'static> GlobalDispatch<ZwlrOutputManagerV1, (), State<Bd>> for State<Bd> {
    fn can_view(client: Client, _: &()) -> bool {
        crate::state::is_privileged(&client)
    }

    fn bind(
        state: &mut State<Bd>,
        dh: &DisplayHandle,
        client: &Client,
        resource: New<ZwlrOutputManagerV1>,
        _: &(),
        data_init: &mut DataInit<'_, State<Bd>>,
    ) {
        let manager = data_init.init(resource, ());
        tracing::debug!("an output-management client bound wlr-output-management");
        let mut entry = ManagerEntry { manager, heads: HashMap::new() };
        for hw in state.adapter.hw.outputs.clone() {
            make_head::<Bd>(dh, &mut entry, client, &hw);
        }
        entry.manager.done(state.protocols.output_management.serial);
        state.protocols.output_management.managers.push(entry);
    }
}

impl<Bd: Backend + 'static> Dispatch<ZwlrOutputManagerV1, (), State<Bd>> for State<Bd> {
    fn request(
        state: &mut State<Bd>,
        _client: &Client,
        manager: &ZwlrOutputManagerV1,
        request: zwlr_output_manager_v1::Request,
        _: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, State<Bd>>,
    ) {
        match request {
            zwlr_output_manager_v1::Request::CreateConfiguration { id, serial } => {
                data_init.init(id, ConfigData(Mutex::new(Config { serial, heads: Vec::new(), used: false })));
            }
            zwlr_output_manager_v1::Request::Stop => {
                manager.finished();
                state.protocols.output_management.managers.retain(|e| &e.manager != manager);
            }
            _ => {}
        }
    }

    fn destroyed(state: &mut State<Bd>, _client: ClientId, manager: &ZwlrOutputManagerV1, _: &()) {
        state.protocols.output_management.managers.retain(|e| &e.manager != manager);
    }
}

impl<Bd: Backend + 'static> Dispatch<ZwlrOutputHeadV1, HeadData, State<Bd>> for State<Bd> {
    fn request(
        _: &mut State<Bd>,
        _: &Client,
        _: &ZwlrOutputHeadV1,
        _: <ZwlrOutputHeadV1 as Resource>::Request,
        _: &HeadData,
        _: &DisplayHandle,
        _: &mut DataInit<'_, State<Bd>>,
    ) {
        // Only `release`.
    }
}

impl<Bd: Backend + 'static> Dispatch<ZwlrOutputModeV1, ModeData, State<Bd>> for State<Bd> {
    fn request(
        _: &mut State<Bd>,
        _: &Client,
        _: &ZwlrOutputModeV1,
        _: <ZwlrOutputModeV1 as Resource>::Request,
        _: &ModeData,
        _: &DisplayHandle,
        _: &mut DataInit<'_, State<Bd>>,
    ) {
        // Only `release`.
    }
}

/// Checks (and, with `apply`, records and queues) every change in `config`,
/// as a whole: nothing is recorded unless all are accepted. `Err` is why the
/// configuration cannot be honoured.
fn evaluate<Bd: Backend + 'static>(state: &mut State<Bd>, config: &Config, apply: bool) -> Result<(), String> {
    let outputs = state.adapter.hw.outputs.clone();
    // Switching a virtual output off removes it (there is nothing to keep of it
    // once it is off). A real one the client did not mention is a mistake (the
    // protocol wants every head), not a wish to turn it off.
    let mut removals: Vec<(String, OutputAction)> = Vec::new();
    for hw in &outputs {
        let listed = config.heads.iter().find(|(name, _, _)| name == &hw.name);
        if !matches!(listed, Some((_, true, _))) {
            if hw.name.starts_with(crate::hardware::HEADLESS_PREFIX) {
                removals.push((hw.name.clone(), OutputAction::Remove));
            } else if listed.is_none() {
                return Err(format!("output '{}' is missing from the configuration", hw.name));
            } else {
                removals.push((hw.name.clone(), OutputAction::SetEnabled(false)));
            }
        }
    }
    let mut actions: Vec<(String, OutputAction)> = Vec::new();
    for (name, enabled, change) in &config.heads {
        if !enabled {
            continue;
        }
        let Some(hw) = outputs.iter().find(|o| &o.name == name) else {
            return Err(format!("unknown output '{name}'"));
        };
        // Before the ones to turn off, so that there is always one on.
        if !hw.enabled {
            actions.push((name.clone(), OutputAction::SetEnabled(true)));
        }
        if let Some(transform) = change.transform {
            if transform != hw.transform {
                actions.push((name.clone(), OutputAction::SetTransform(transform)));
            }
        }
        if let Some(mode) = change.mode {
            if mode != hw.mode {
                actions.push((name.clone(), OutputAction::SetMode(mode)));
            }
        }
        if let Some(position) = change.position {
            if position != hw.position {
                actions.push((name.clone(), OutputAction::SetPosition(position.0, position.1)));
            }
        }
        if let Some(scale) = change.scale {
            if (scale - hw.scale).abs() > f64::EPSILON {
                actions.push((name.clone(), OutputAction::SetScale(scale)));
            }
        }
        // After the mode: variable refresh rate is tested against the new one.
        if let Some(on) = change.adaptive_sync {
            if on != hw.vrr {
                actions.push((name.clone(), OutputAction::SetVrr(on)));
            }
        }
    }
    actions.extend(removals);
    // All or nothing: a rejected action must not leave the earlier ones in
    // the model.
    if apply {
        state.adapter.hw.set_outputs(&actions)
    } else {
        state.adapter.hw.check_outputs(&actions)
    }
}

/// A configuration failed part-way through being applied (a mode switch went
/// through, then the driver refused adaptive sync, or the mode switch itself
/// failed after a transform): puts every output it names back to how `before`
/// had it (`HwModel::restore_actions`), so `failed` leaves the outputs as they
/// were. A virtual output it removed stays removed.
fn restore<Bd: Backend + 'static>(state: &mut State<Bd>, before: &[HwOutput], config: &Config) {
    let names: Vec<String> = config.heads.iter().map(|(name, _, _)| name.clone()).collect();
    let actions = state.adapter.hw.restore_actions(before, &names);
    if actions.is_empty() {
        return;
    }
    tracing::debug!(changes = actions.len(), "undoing what the failed output configuration applied");
    if let Err(msg) = state.adapter.hw.set_outputs(&actions) {
        tracing::warn!("the outputs could not be put back after a failed configuration: {}", msg.trim());
        return;
    }
    if let Err(msg) = crate::ipc::apply_hardware_now(state) {
        tracing::warn!("the outputs could not all be put back after a failed configuration: {}", msg.trim());
    }
}

impl<Bd: Backend + 'static> Dispatch<ZwlrOutputConfigurationV1, ConfigData, State<Bd>> for State<Bd> {
    fn request(
        state: &mut State<Bd>,
        _client: &Client,
        resource: &ZwlrOutputConfigurationV1,
        request: zwlr_output_configuration_v1::Request,
        data: &ConfigData,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, State<Bd>>,
    ) {
        use zwlr_output_configuration_v1::Request;
        match request {
            Request::EnableHead { id, head } => {
                let Some(name) = head.data::<HeadData>().map(|h| h.0.clone()) else {
                    return;
                };
                if let Ok(mut config) = data.0.lock() {
                    config.heads.retain(|(n, _, _)| n != &name);
                    config.heads.push((name.clone(), true, Change::default()));
                }
                data_init.init(id, ConfigHeadData { config: resource.clone(), head: name });
            }
            Request::DisableHead { head } => {
                let Some(name) = head.data::<HeadData>().map(|h| h.0.clone()) else {
                    return;
                };
                if let Ok(mut config) = data.0.lock() {
                    config.heads.retain(|(n, _, _)| n != &name);
                    config.heads.push((name, false, Change::default()));
                }
            }
            Request::Apply | Request::Test => {
                let applying = matches!(request, Request::Apply);
                let (serial, snapshot) = match data.0.lock() {
                    Ok(mut config) => {
                        if config.used {
                            resource.post_error(zwlr_output_configuration_v1::Error::AlreadyUsed, "configuration already used");
                            return;
                        }
                        config.used = true;
                        (
                            config.serial,
                            Config { serial: config.serial, heads: config.heads.clone(), used: true },
                        )
                    }
                    Err(_) => return,
                };
                if serial != state.protocols.output_management.serial {
                    tracing::debug!("output configuration is stale; cancelled");
                    resource.cancelled();
                    return;
                }
                let before = state.adapter.hw.outputs.clone();
                match evaluate(state, &snapshot, applying) {
                    Ok(()) if applying => match crate::ipc::apply_hardware_now(state) {
                        Ok(()) => resource.succeeded(),
                        Err(msg) => {
                            tracing::debug!("output configuration failed while applying: {}", msg.trim());
                            restore(state, &before, &snapshot);
                            resource.failed();
                        }
                    },
                    Ok(()) => resource.succeeded(),
                    Err(msg) => {
                        tracing::debug!("output configuration rejected: {}", msg.trim());
                        state.adapter.hw.pending_outputs.clear();
                        resource.failed();
                    }
                }
            }
            _ => {}
        }
    }
}

impl<Bd: Backend + 'static> Dispatch<ZwlrOutputConfigurationHeadV1, ConfigHeadData, State<Bd>> for State<Bd> {
    fn request(
        _state: &mut State<Bd>,
        _client: &Client,
        resource: &ZwlrOutputConfigurationHeadV1,
        request: zwlr_output_configuration_head_v1::Request,
        data: &ConfigHeadData,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, State<Bd>>,
    ) {
        use zwlr_output_configuration_head_v1::Request;
        let Some(config) = data.config.data::<ConfigData>() else {
            return;
        };
        let Ok(mut config) = config.0.lock() else {
            return;
        };
        let Some((_, _, change)) = config.heads.iter_mut().find(|(n, _, _)| n == &data.head) else {
            return;
        };
        match request {
            Request::SetMode { mode } => {
                if let Some(mode) = mode.data::<ModeData>() {
                    if mode.head == data.head {
                        change.mode = Some(mode.mode);
                    }
                }
            }
            Request::SetCustomMode { width, height, refresh } => {
                // A refresh of 0 means "whatever suits": take the nearest
                // real mode of that size (`hardware::resolve_mode`).
                change.mode = Some(OutputMode { width, height, refresh_mhz: refresh.max(0) });
                if refresh <= 0 {
                    change.mode = Some(OutputMode { width, height, refresh_mhz: 60_000 });
                }
            }
            Request::SetPosition { x, y } => change.position = Some((x, y)),
            Request::SetTransform { transform: WEnum::Value(t) } => change.transform = transform_of_wl(t),
            Request::SetScale { scale } => change.scale = Some(scale),
            Request::SetAdaptiveSync { state } => match state {
                WEnum::Value(AdaptiveSyncState::Enabled) => change.adaptive_sync = Some(true),
                WEnum::Value(AdaptiveSyncState::Disabled) => change.adaptive_sync = Some(false),
                _ => resource.post_error(
                    zwlr_output_configuration_head_v1::Error::InvalidAdaptiveSyncState,
                    "invalid adaptive sync state",
                ),
            },
            _ => {}
        }
    }
}
