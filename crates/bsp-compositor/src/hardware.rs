//! The compositor's view of real outputs and input devices, as
//! `bspc output`/`bspc input` (`docs/design.md`, "Configuration beyond
//! bspwm") see them.
//!
//! `bsp_ipc::exec` runs with only `&mut Wm`, the node registry and the
//! `Adapter` (`crate::adapter::WindowAdapter`) — no `Output`, DRM device
//! or libinput handle. So this module keeps a plain-data *model* of the
//! hardware (kept current by the backend on connector/device hotplug),
//! validates each requested change against it synchronously (so a bad
//! mode or an unknown device fails the command with a proper reply), and
//! queues the validated change; `crate::ipc::execute_and_broadcast`
//! then drains the queue and applies it for real on `State`.

use bsp_ipc::command::{InputAction, OutputAction, OutputMode};

/// Two refresh rates (millihertz) this close are the same mode: `bspc
/// output -m 1920x1080@60` must match a real 59.94 Hz mode.
const REFRESH_TOLERANCE_MHZ: i32 = 500;

/// Every virtual output is named this followed by a number (`HEADLESS-1`).
pub const HEADLESS_PREFIX: &str = "HEADLESS-";

/// What a screen says it is (EDID), kept here for one that is turned off and
/// so has no `Output`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct OutputIdentity {
    /// Manufacturer.
    pub make: String,
    /// Model name.
    pub model: String,
    /// The text `wl_output.description` gives.
    pub description: String,
    /// Size in millimetres, 0 when unknown.
    pub physical_size: (i32, i32),
}

impl OutputIdentity {
    /// The identity of `output`.
    pub fn of(output: &smithay::output::Output) -> Self {
        let props = output.physical_properties();
        Self { make: props.make, model: props.model, description: output.description(), physical_size: (props.size.w, props.size.h) }
    }
}

/// One known output.
#[derive(Debug, Clone, PartialEq)]
pub struct HwOutput {
    /// Connector-shaped name, e.g. `HDMI-A-1`.
    pub name: String,
    /// Every mode the output supports.
    pub modes: Vec<OutputMode>,
    /// The mode in use.
    pub mode: OutputMode,
    /// Fractional scale.
    pub scale: f64,
    /// Position in the global (logical) layout.
    pub position: (i32, i32),
    /// Rotation and flip.
    pub transform: bsp_ipc::command::OutputTransform,
    /// The connector can do variable refresh rate (`vrr_capable`, DRM only).
    pub vrr_capable: bool,
    /// Variable refresh rate is on.
    pub vrr: bool,
    /// The output is on. Off (`bspc output NAME --off`), it has no monitor and
    /// shows nothing; the other fields are what it gets when it is turned on.
    pub enabled: bool,
    /// Make, model and size.
    pub identity: OutputIdentity,
}

/// Outputs and input settings, plus queued changes.
#[derive(Debug, Clone, Default)]
pub struct HwModel {
    /// Known outputs, in creation order.
    pub outputs: Vec<HwOutput>,
    /// Input devices, stored `bspc input` settings, keyboard repeat and
    /// keymap names, and queued input changes.
    pub input: crate::input_config::InputModel,
    /// Validated, not yet applied output changes.
    pub pending_outputs: Vec<(String, OutputAction)>,
}

/// The mode of `modes` matching `wanted`: same size, nearest refresh
/// within [`REFRESH_TOLERANCE_MHZ`].
pub fn resolve_mode(modes: &[OutputMode], wanted: OutputMode) -> Option<OutputMode> {
    modes
        .iter()
        .filter(|m| m.width == wanted.width && m.height == wanted.height)
        .filter(|m| (m.refresh_mhz - wanted.refresh_mhz).abs() <= REFRESH_TOLERANCE_MHZ)
        .min_by_key(|m| (m.refresh_mhz - wanted.refresh_mhz).abs())
        .copied()
}

fn format_mode(m: OutputMode) -> String {
    format!("{}x{}@{:.2}", m.width, m.height, m.refresh_mhz as f64 / 1000.0)
}

impl HwModel {
    /// Every output name, in creation order.
    pub fn output_names(&self) -> Vec<String> {
        self.outputs.iter().map(|o| o.name.clone()).collect()
    }

    /// `name`'s settings: current mode, scale, position, variable refresh
    /// rate (`on`, `off`, or `unsupported`), whether it is on, then the
    /// available modes.
    pub fn output_settings(&self, name: &str) -> Option<String> {
        let o = self.outputs.iter().find(|o| o.name == name)?;
        let modes: Vec<String> = o.modes.iter().map(|m| format_mode(*m)).collect();
        let vrr = match (o.vrr_capable, o.vrr) {
            (_, true) => "on",
            (true, false) => "off",
            (false, false) => "unsupported",
        };
        Some(format!(
            "mode {}\nscale {}\ntransform {}\nposition {} {}\nvrr {}\nstate {}\nmodes {}\n",
            format_mode(o.mode),
            o.scale,
            o.transform.name(),
            o.position.0,
            o.position.1,
            vrr,
            if o.enabled { "on" } else { "off" },
            modes.join(" ")
        ))
    }

    /// Whether [`Self::set_outputs`] would accept `actions`, without
    /// recording or queueing anything (`zwlr_output_configuration_v1.test`).
    pub fn check_outputs(&self, actions: &[(String, OutputAction)]) -> Result<(), String> {
        self.clone().set_outputs(actions)
    }

    /// Validates every action of `actions` in turn, each against the model as
    /// the earlier ones leave it, and records and queues them all only if
    /// every one is accepted: one bad action leaves the model as it was.
    pub fn set_outputs(&mut self, actions: &[(String, OutputAction)]) -> Result<(), String> {
        let mut trial = self.clone();
        for (name, action) in actions {
            trial.set_output(name, action)?;
        }
        *self = trial;
        Ok(())
    }

    /// Validates `action` against output `name`, records it in the model
    /// and queues it for the backend to apply.
    pub fn set_output(&mut self, name: &str, action: &OutputAction) -> Result<(), String> {
        // Adding and removing virtual outputs change the list itself: queued for
        // `ipc::apply_hardware_changes`, which owns the `Output`s.
        match action {
            OutputAction::CreateHeadless(_) => {
                self.pending_outputs.push((String::new(), action.clone()));
                return Ok(());
            }
            OutputAction::Remove => {
                if !self.outputs.iter().any(|o| o.name == name) {
                    return Err(format!("output: unknown output '{name}'.\n"));
                }
                if !name.starts_with(HEADLESS_PREFIX) {
                    return Err(format!("output: '{name}' is a real output; only virtual ones can be removed.\n"));
                }
                self.pending_outputs.push((name.to_string(), action.clone()));
                return Ok(());
            }
            _ => {}
        }
        // A virtual output does not count: nobody could see the way back.
        let another_on = self.outputs.iter().any(|o| o.enabled && o.name != name && !o.name.starts_with(HEADLESS_PREFIX));
        let Some(o) = self.outputs.iter_mut().find(|o| o.name == name) else {
            return Err(format!("output: unknown output '{name}'.\n"));
        };
        if let OutputAction::SetEnabled(on) = action {
            if name.starts_with(HEADLESS_PREFIX) {
                return Err(format!("output: '{name}' is a virtual output; take it away with --remove.\n"));
            }
            if !on && !another_on {
                return Err(format!("output: '{name}' is the only screen that is on.\n"));
            }
            if o.enabled != *on {
                o.enabled = *on;
                self.pending_outputs.push((name.to_string(), action.clone()));
            }
            return Ok(());
        }
        let enabled = o.enabled;
        let action = match action {
            OutputAction::SetMode(wanted) => {
                let Some(mode) = resolve_mode(&o.modes, *wanted) else {
                    return Err(format!(
                        "output: '{name}' has no mode {}.\n",
                        format_mode(*wanted)
                    ));
                };
                o.mode = mode;
                OutputAction::SetMode(mode)
            }
            OutputAction::SetScale(s) => {
                if !s.is_finite() || *s <= 0.0 {
                    return Err("output: scale must be a positive number.\n".to_string());
                }
                o.scale = *s;
                action.clone()
            }
            OutputAction::SetPosition(x, y) => {
                o.position = (*x, *y);
                action.clone()
            }
            OutputAction::SetTransform(t) => {
                o.transform = *t;
                action.clone()
            }
            OutputAction::SetVrr(on) => {
                if *on && !o.vrr_capable {
                    return Err(if name.starts_with(HEADLESS_PREFIX) {
                        format!("output: '{name}' is a virtual output; it has no variable refresh rate.\n")
                    } else {
                        format!("output: '{name}' does not support variable refresh rate (the connector is not vrr_capable, or this is not the DRM backend).\n")
                    });
                }
                if name.starts_with(HEADLESS_PREFIX) {
                    // Off on a virtual output: nothing to do.
                    return Ok(());
                }
                // Queued even when unchanged: `off` also makes the backend
                // forget a wish remembered for this connector name.
                o.vrr = *on;
                action.clone()
            }
            OutputAction::CreateHeadless(_) | OutputAction::Remove | OutputAction::SetEnabled(_) => return Ok(()),
        };
        // An output that is off gets its settings when it is turned on.
        if enabled {
            self.pending_outputs.push((name.to_string(), action));
        }
        Ok(())
    }

    /// The actions that bring each output named in `names` back to how
    /// `before` had it, only where it differs now: transform, mode, position,
    /// scale, then variable refresh rate (after the mode, as
    /// `output_management::evaluate` orders them). One that was on is turned on
    /// before that, and those that were off are turned off last, so that there
    /// is always one on. For an output
    /// configuration whose apply failed half-way: queued with
    /// [`Self::set_outputs`], they undo what did get applied. An output missing
    /// from either side (a virtual one just removed) is skipped.
    pub fn restore_actions(&self, before: &[HwOutput], names: &[String]) -> Vec<(String, OutputAction)> {
        let mut actions = Vec::new();
        let mut off = Vec::new();
        for name in names {
            let (Some(was), Some(now)) = (before.iter().find(|o| &o.name == name), self.outputs.iter().find(|o| &o.name == name)) else {
                continue;
            };
            match (was.enabled, now.enabled) {
                (true, false) => actions.push((name.clone(), OutputAction::SetEnabled(true))),
                (false, true) => off.push((name.clone(), OutputAction::SetEnabled(false))),
                _ => {}
            }
            if was.transform != now.transform {
                actions.push((name.clone(), OutputAction::SetTransform(was.transform)));
            }
            if was.mode != now.mode {
                actions.push((name.clone(), OutputAction::SetMode(was.mode)));
            }
            if was.position != now.position {
                actions.push((name.clone(), OutputAction::SetPosition(was.position.0, was.position.1)));
            }
            if was.scale != now.scale {
                actions.push((name.clone(), OutputAction::SetScale(was.scale)));
            }
            if was.vrr != now.vrr {
                actions.push((name.clone(), OutputAction::SetVrr(was.vrr)));
            }
        }
        actions.extend(off);
        actions
    }

    /// One line per input device: its classes, then its name
    /// (`crate::input_config::InputModel::names`).
    pub fn input_names(&self) -> Vec<String> {
        self.input.names()
    }

    /// The settings of a device class or device name.
    pub fn input_settings(&self, device: &str) -> Option<String> {
        self.input.settings(device)
    }

    /// Validates every action of one `bspc input` command for a device
    /// class or name, and stores and queues them all only if every one is
    /// accepted (`crate::input_config::InputModel::set_all`).
    pub fn set_input(&mut self, device: &str, actions: &[InputAction]) -> Result<(), String> {
        self.input.set_all(device, actions)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(w: i32, h: i32, mhz: i32) -> OutputMode {
        OutputMode { width: w, height: h, refresh_mhz: mhz }
    }

    fn model() -> HwModel {
        let m = mode(1920, 1080, 59_940);
        HwModel {
            outputs: vec![HwOutput {
                name: "HDMI-A-1".into(),
                modes: vec![m, mode(1920, 1080, 30_000), mode(1280, 720, 60_000)],
                mode: m,
                scale: 1.0,
                position: (0, 0),
                transform: Default::default(),
                vrr_capable: false,
                vrr: false,
                enabled: true,
                identity: Default::default(),
            }],
            input: input_model(),
            ..Default::default()
        }
    }

    #[test]
    fn resolve_mode_picks_nearest_refresh_within_tolerance() {
        let m = model();
        let got = resolve_mode(&m.outputs[0].modes, mode(1920, 1080, 60_000));
        assert_eq!(got, Some(mode(1920, 1080, 59_940)));
        assert_eq!(resolve_mode(&m.outputs[0].modes, mode(1920, 1080, 50_000)), None);
        assert_eq!(resolve_mode(&m.outputs[0].modes, mode(800, 600, 60_000)), None);
    }

    #[test]
    fn set_output_mode_records_resolved_mode_and_queues() {
        let mut m = model();
        m.set_output("HDMI-A-1", &OutputAction::SetMode(mode(1280, 720, 60_000))).unwrap();
        assert_eq!(m.outputs[0].mode, mode(1280, 720, 60_000));
        assert_eq!(m.pending_outputs.len(), 1);
    }

    #[test]
    fn set_output_rejects_bad_input_without_queueing() {
        let mut m = model();
        assert!(m.set_output("nope", &OutputAction::SetScale(1.0)).is_err());
        assert!(m.set_output("HDMI-A-1", &OutputAction::SetScale(0.0)).is_err());
        assert!(m.set_output("HDMI-A-1", &OutputAction::SetMode(mode(1, 1, 60_000))).is_err());
        assert!(m.pending_outputs.is_empty());
    }

    #[test]
    fn set_outputs_applies_all_or_nothing() {
        let mut m = model();
        let name = "HDMI-A-1".to_string();
        let bad = [
            (name.clone(), OutputAction::SetMode(mode(1280, 720, 60_000))),
            (name.clone(), OutputAction::SetScale(0.0)),
        ];
        assert!(m.set_outputs(&bad).is_err());
        assert_eq!(m.outputs[0].mode, mode(1920, 1080, 59_940));
        assert!(m.pending_outputs.is_empty());
        let good = [
            (name.clone(), OutputAction::SetMode(mode(1280, 720, 60_000))),
            (name, OutputAction::SetScale(2.0)),
        ];
        m.set_outputs(&good).unwrap();
        assert_eq!(m.outputs[0].mode, mode(1280, 720, 60_000));
        assert_eq!(m.outputs[0].scale, 2.0);
        assert_eq!(m.pending_outputs.len(), 2);
    }

    #[test]
    fn creating_a_virtual_output_needs_no_name_and_removing_one_only_accepts_virtual_outputs() {
        let mut m = model();
        m.set_output("", &OutputAction::CreateHeadless(None)).unwrap();
        assert_eq!(m.pending_outputs.len(), 1);
        // A real output cannot be removed; an unknown one is unknown.
        assert!(m.set_output("HDMI-A-1", &OutputAction::Remove).unwrap_err().contains("real output"));
        assert!(m.set_output("HEADLESS-9", &OutputAction::Remove).unwrap_err().contains("unknown"));
        m.outputs.push(HwOutput {
            name: "HEADLESS-1".to_string(),
            modes: vec![mode(1920, 1080, 60_000)],
            mode: mode(1920, 1080, 60_000),
            scale: 1.0,
            position: (1920, 0),
            transform: Default::default(),
            vrr_capable: false,
            vrr: false,
            enabled: true,
            identity: Default::default(),
        });
        m.set_output("HEADLESS-1", &OutputAction::Remove).unwrap();
        assert_eq!(m.pending_outputs.len(), 2);
    }

    fn second(m: &mut HwModel) {
        let mut o = m.outputs[0].clone();
        o.name = "DP-1".to_string();
        o.position = (1920, 0);
        m.outputs.push(o);
    }

    #[test]
    fn the_only_output_that_is_on_stays_on() {
        let mut m = model();
        assert!(m.set_output("HDMI-A-1", &OutputAction::SetEnabled(false)).unwrap_err().contains("only screen"));
        second(&mut m);
        // A virtual one next to it does not count.
        m.outputs[1].name = "HEADLESS-1".to_string();
        assert!(m.set_output("HDMI-A-1", &OutputAction::SetEnabled(false)).unwrap_err().contains("only screen"));
        m.outputs[1].name = "DP-1".to_string();
        m.set_output("HDMI-A-1", &OutputAction::SetEnabled(false)).unwrap();
        assert!(m.set_output("DP-1", &OutputAction::SetEnabled(false)).unwrap_err().contains("only screen"));
        assert_eq!(m.pending_outputs, vec![("HDMI-A-1".to_string(), OutputAction::SetEnabled(false))]);
        assert!(m.output_settings("HDMI-A-1").unwrap().contains("state off\n"));
        assert!(m.output_settings("DP-1").unwrap().contains("state on\n"));
        // Both directions in one configuration, the new one first.
        let swap = [("HDMI-A-1".to_string(), OutputAction::SetEnabled(true)), ("DP-1".to_string(), OutputAction::SetEnabled(false))];
        m.set_outputs(&swap).unwrap();
        assert_eq!(m.outputs.iter().map(|o| o.enabled).collect::<Vec<_>>(), [true, false]);
    }

    #[test]
    fn settings_of_an_output_that_is_off_are_kept_for_later() {
        let mut m = model();
        second(&mut m);
        m.set_output("DP-1", &OutputAction::SetEnabled(false)).unwrap();
        m.pending_outputs.clear();
        m.set_output("DP-1", &OutputAction::SetScale(2.0)).unwrap();
        // Already off: nothing to do.
        m.set_output("DP-1", &OutputAction::SetEnabled(false)).unwrap();
        assert!(m.pending_outputs.is_empty());
        assert_eq!(m.outputs[1].scale, 2.0);
        // A virtual output is removed instead.
        m.outputs[1].name = "HEADLESS-1".to_string();
        assert!(m.set_output("HEADLESS-1", &OutputAction::SetEnabled(true)).unwrap_err().contains("--remove"));
    }

    #[test]
    fn restore_actions_turn_on_first_and_off_last() {
        let mut m = model();
        second(&mut m);
        m.outputs[1].enabled = false;
        let before = m.outputs.clone();
        m.outputs[0].enabled = false;
        m.outputs[1].enabled = true;
        m.outputs[0].scale = 2.0;
        let names = vec!["DP-1".to_string(), "HDMI-A-1".to_string()];
        assert_eq!(
            m.restore_actions(&before, &names),
            vec![
                ("HDMI-A-1".to_string(), OutputAction::SetEnabled(true)),
                ("HDMI-A-1".to_string(), OutputAction::SetScale(1.0)),
                ("DP-1".to_string(), OutputAction::SetEnabled(false)),
            ]
        );
    }

    #[test]
    fn vrr_needs_a_capable_output_and_off_is_always_queued() {
        let mut m = model();
        let err = m.set_output("HDMI-A-1", &OutputAction::SetVrr(true)).unwrap_err();
        assert!(err.contains("does not support variable refresh rate"), "{err}");
        assert!(m.pending_outputs.is_empty());
        assert!(m.output_settings("HDMI-A-1").unwrap().contains("vrr unsupported\n"));
        // Off is accepted (and queued, so a remembered wish is forgotten).
        m.set_output("HDMI-A-1", &OutputAction::SetVrr(false)).unwrap();
        assert_eq!(m.pending_outputs.len(), 1);
        m.pending_outputs.clear();
        m.outputs[0].vrr_capable = true;
        assert!(m.output_settings("HDMI-A-1").unwrap().contains("vrr off\n"));
        m.set_output("HDMI-A-1", &OutputAction::SetVrr(true)).unwrap();
        assert!(m.outputs[0].vrr);
        assert!(m.output_settings("HDMI-A-1").unwrap().contains("vrr on\n"));
        assert_eq!(m.pending_outputs, vec![("HDMI-A-1".to_string(), OutputAction::SetVrr(true))]);
    }

    #[test]
    fn vrr_in_a_mixed_configuration_is_all_or_nothing() {
        let mut m = model();
        let name = "HDMI-A-1".to_string();
        let actions = [
            (name.clone(), OutputAction::SetMode(mode(1280, 720, 60_000))),
            (name, OutputAction::SetVrr(true)),
        ];
        assert!(m.set_outputs(&actions).is_err());
        assert_eq!(m.outputs[0].mode, mode(1920, 1080, 59_940));
        assert!(m.pending_outputs.is_empty());
    }

    #[test]
    fn vrr_on_a_virtual_output_fails_and_off_does_nothing() {
        let mut m = model();
        m.outputs.push(HwOutput {
            name: "HEADLESS-1".to_string(),
            modes: vec![mode(1920, 1080, 60_000)],
            mode: mode(1920, 1080, 60_000),
            scale: 1.0,
            position: (1920, 0),
            transform: Default::default(),
            vrr_capable: false,
            vrr: false,
            enabled: true,
            identity: Default::default(),
        });
        assert!(m.set_output("HEADLESS-1", &OutputAction::SetVrr(true)).unwrap_err().contains("virtual output"));
        m.set_output("HEADLESS-1", &OutputAction::SetVrr(false)).unwrap();
        assert!(m.pending_outputs.is_empty());
    }

    #[test]
    fn restore_actions_undo_a_half_applied_configuration() {
        let mut m = model();
        m.outputs[0].vrr_capable = true;
        m.outputs.push(HwOutput {
            name: "DP-1".to_string(),
            modes: vec![mode(2560, 1440, 144_000)],
            mode: mode(2560, 1440, 144_000),
            scale: 1.0,
            position: (1920, 0),
            transform: Default::default(),
            vrr_capable: true,
            vrr: true,
            enabled: true,
            identity: Default::default(),
        });
        let before = m.outputs.clone();
        let names = vec!["HDMI-A-1".to_string(), "DP-1".to_string()];
        // The mode, scale and position went through; then VRR on was refused,
        // and the backend turned it off on DP-1 as well.
        m.set_outputs(&[
            ("HDMI-A-1".to_string(), OutputAction::SetMode(mode(1280, 720, 60_000))),
            ("HDMI-A-1".to_string(), OutputAction::SetScale(2.0)),
            ("DP-1".to_string(), OutputAction::SetPosition(1280, 0)),
        ])
        .unwrap();
        m.outputs[1].vrr = false;
        m.pending_outputs.clear();
        let restore = m.restore_actions(&before, &names);
        assert_eq!(
            restore,
            vec![
                ("HDMI-A-1".to_string(), OutputAction::SetMode(mode(1920, 1080, 59_940))),
                ("HDMI-A-1".to_string(), OutputAction::SetScale(1.0)),
                ("DP-1".to_string(), OutputAction::SetPosition(1920, 0)),
                ("DP-1".to_string(), OutputAction::SetVrr(true)),
            ]
        );
        // Queued like any change, they bring the model back to where it was.
        m.set_outputs(&restore).unwrap();
        assert_eq!(m.outputs, before);
        assert_eq!(m.pending_outputs, restore);
        // Nothing to undo once it is back; unknown names are skipped.
        assert!(m.restore_actions(&before, &names).is_empty());
        assert!(m.restore_actions(&before, &["HEADLESS-1".to_string()]).is_empty());
    }

    #[test]
    fn output_settings_lists_mode_scale_position() {
        let s = model().output_settings("HDMI-A-1").unwrap();
        assert!(s.contains("mode 1920x1080@59.94"));
        assert!(s.contains("scale 1"));
        assert!(s.contains("position 0 0"));
        assert!(model().output_settings("x").is_none());
    }

    fn input_model() -> crate::input_config::InputModel {
        use crate::input_config::{DeviceClass, DeviceInfo, InputModel, Settings, Support, XkbNames};
        use bsp_ipc::command::{InputOption, InputOptionKind};
        let mut input = InputModel::new((25, 600), XkbNames::default());
        input.added(DeviceInfo {
            key: "event2".into(),
            name: "mouse".into(),
            classes: vec![DeviceClass::Pointer],
            support: Support { kinds: vec![InputOptionKind::Accel], ..Default::default() },
            current: Settings::from([(InputOptionKind::Accel, InputOption::Accel(0.0))]),
            defaults: Settings::from([(InputOptionKind::Accel, InputOption::Accel(0.0))]),
        });
        input
    }

    #[test]
    fn input_names_list_each_device_with_its_class() {
        assert_eq!(model().input_names(), vec!["pointer mouse"]);
    }

    #[test]
    fn repeat_only_on_keyboard_accel_only_on_pointers() {
        use bsp_ipc::command::InputOption;
        let mut m = model();
        assert!(m.set_input("mouse", &[InputAction::SetRepeat { rate: 30, delay: 300 }]).is_err());
        assert!(m.set_input("keyboard", &[InputAction::Set(InputOption::Accel(0.5))]).is_err());
        m.set_input("keyboard", &[InputAction::SetRepeat { rate: 30, delay: 300 }]).unwrap();
        m.set_input("mouse", &[InputAction::Set(InputOption::Accel(0.5))]).unwrap();
        assert!(m.input_settings("keyboard").unwrap().starts_with("rate 30\ndelay 300\nlayout "));
        // The device's reading until the backend re-reads it after applying.
        assert_eq!(m.input_settings("mouse").unwrap(), "class pointer\naccel 0\n");
        assert_eq!(m.input.pending.len(), 2);
    }

    #[test]
    fn one_input_command_is_all_or_nothing() {
        use bsp_ipc::command::{InputOption, XkbField};
        let mut m = model();
        // `bspc input keyboard --layout us,ru --tap on`: the tap fails, so
        // the layout is neither stored nor queued.
        let err = m
            .set_input("keyboard", &[InputAction::SetXkb(XkbField::Layout, "us,ru".into()), InputAction::Set(InputOption::Tap(true))])
            .unwrap_err();
        assert!(err.contains("keyboard devices have no tap"), "{err}");
        assert!(m.input.pending.is_empty());
        assert_eq!(m.input.xkb.layout, "");
    }
}
