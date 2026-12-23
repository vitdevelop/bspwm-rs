//! The input settings `bspc input` stores and which devices they reach.
//!
//! Plain data, no libinput: the DRM backend describes each device it is
//! given ([`DeviceInfo`], built in `crate::libinput_config`), and this
//! module decides what to set on it. A setting given to a class
//! (`touchpad`) is kept and reaches every matching device, now and when
//! one is plugged in later; a setting given to a device name is kept for
//! that name and wins over class settings. Validated changes are queued
//! in [`InputModel::pending`] for `ipc::apply_hardware_changes`.
//!
//! One `bspc input` command is validated all or nothing here
//! ([`InputModel::set_all`]): its actions are validated against a copy of
//! the model, which replaces the model only if every one is accepted.
//! libinput (or xkb, for the keymap) can still refuse a value when it is
//! applied: the command then fails, and what is kept is decided per
//! change by `ipc::apply_input_changes` ([`Pending`]); options already
//! applied stay.

use std::collections::BTreeMap;

use bsp_ipc::command::{
    AccelProfile, ClickMethod, InputAction, InputOption, InputOptionKind, LayoutSwitch, ScrollMethod, SendEvents, XkbField,
};

/// Option values by option, one per kind.
pub type Settings = BTreeMap<InputOptionKind, InputOption>;

/// The device classes `bspc input` accepts in place of a device name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DeviceClass {
    /// Has keys. Also the seat keyboard: repeat and keymap.
    Keyboard,
    /// A mouse or trackpoint: a pointer that is not a touchpad.
    Pointer,
    /// A pointer with tap support (`config_tap_finger_count() > 0`, what
    /// wlroots/sway use).
    Touchpad,
    /// A touchscreen.
    Touch,
    /// A tablet tool or pad.
    Tablet,
}

/// Every class, in the order class settings are merged (a later one wins
/// on a device in more than one class).
pub const CLASSES: [DeviceClass; 5] = [
    DeviceClass::Keyboard,
    DeviceClass::Pointer,
    DeviceClass::Touchpad,
    DeviceClass::Touch,
    DeviceClass::Tablet,
];

impl DeviceClass {
    /// `keyboard`, `pointer`, `touchpad`, `touch`, `tablet`.
    pub fn name(self) -> &'static str {
        match self {
            DeviceClass::Keyboard => "keyboard",
            DeviceClass::Pointer => "pointer",
            DeviceClass::Touchpad => "touchpad",
            DeviceClass::Touch => "touch",
            DeviceClass::Tablet => "tablet",
        }
    }

    /// The class named `s`, if it is one.
    pub fn parse(s: &str) -> Option<Self> {
        CLASSES.into_iter().find(|c| c.name() == s)
    }

    /// Whether this kind of device can have option `kind` at all: a class
    /// setting it never could (`keyboard --tap`) is refused.
    pub fn allows(self, kind: InputOptionKind) -> bool {
        use InputOptionKind as K;
        match self {
            DeviceClass::Keyboard | DeviceClass::Touch => kind == K::Events,
            DeviceClass::Tablet => matches!(kind, K::Events | K::LeftHanded),
            DeviceClass::Pointer => matches!(
                kind,
                K::Accel
                    | K::AccelProfile
                    | K::NaturalScroll
                    | K::LeftHanded
                    | K::MiddleEmulation
                    | K::ScrollMethod
                    | K::ScrollButton
                    | K::ScrollFactor
                    | K::Events
            ),
            DeviceClass::Touchpad => {
                DeviceClass::Pointer.allows(kind)
                    || matches!(kind, K::Tap | K::TapButtonMap | K::Drag | K::DragLock | K::Dwt | K::ClickMethod)
            }
        }
    }
}

/// What a device can be set to, as libinput reported when it was plugged in.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Support {
    /// Options the device has at all.
    pub kinds: Vec<InputOptionKind>,
    /// `config_scroll_methods()`.
    pub scroll_methods: Vec<ScrollMethod>,
    /// `config_click_methods()`.
    pub click_methods: Vec<ClickMethod>,
    /// `config_accel_profiles()`.
    pub accel_profiles: Vec<AccelProfile>,
    /// `config_send_events_modes()`, besides `enabled`.
    pub events: Vec<SendEvents>,
}

impl Support {
    /// Why `option` cannot be set on this device, if it cannot. `none`
    /// methods and `enabled` are always accepted where the option exists.
    pub fn check(&self, option: &InputOption) -> Result<(), String> {
        let kind = option.kind();
        if !self.kinds.contains(&kind) {
            return Err(format!("has no {} setting", kind.name()));
        }
        let ok = match option {
            InputOption::ScrollMethod(m) => *m == ScrollMethod::None || self.scroll_methods.contains(m),
            InputOption::ClickMethod(m) => *m == ClickMethod::None || self.click_methods.contains(m),
            InputOption::AccelProfile(p) => self.accel_profiles.contains(p),
            InputOption::Events(e) => *e == SendEvents::Enabled || self.events.contains(e),
            _ => true,
        };
        if ok {
            Ok(())
        } else {
            Err(format!("does not support {} {}", kind.name(), option.value_string()))
        }
    }
}

/// One plugged-in input device.
#[derive(Debug, Clone, PartialEq)]
pub struct DeviceInfo {
    /// libinput's sysname (`event5`), unique while plugged in; what
    /// Smithay's `Device::id()` returns for a libinput device.
    pub key: String,
    /// Human-readable name (`bspc input` lists and selects by it).
    pub name: String,
    /// The classes it belongs to; empty for e.g. a lid switch.
    pub classes: Vec<DeviceClass>,
    /// What it can be set to.
    pub support: Support,
    /// Current libinput values (not `scroll-factor`, which is ours).
    pub current: Settings,
    /// libinput's defaults (`config_*_default_*`) for the options it has
    /// (not `scroll-factor`): what a device gets back when no stored value
    /// applies to it any more.
    pub defaults: Settings,
}

/// The xkb rule names the seat keymap is built from. An empty field
/// means libxkbcommon's default.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct XkbNames {
    /// Rules file (`evdev`).
    pub rules: String,
    /// Keyboard model (`pc105`).
    pub model: String,
    /// Comma-separated layouts (`us,ro`).
    pub layout: String,
    /// Comma-separated variants, one per layout.
    pub variant: String,
    /// Comma-separated options (`grp:alt_shift_toggle`).
    pub options: String,
}

impl XkbNames {
    /// The names the seat keyboard starts with: `XKB_DEFAULT_RULES`,
    /// `_MODEL`, `_LAYOUT`, `_VARIANT`, `_OPTIONS`, which libxkbcommon
    /// itself reads for the keyboard `State::new` creates with
    /// `XkbConfig::default()`.
    pub fn from_env() -> Self {
        Self::from_lookup(|key| std::env::var(key).ok())
    }

    /// [`Self::from_env`] with the environment lookup passed in. A variant
    /// without a layout is left out, as libxkbcommon ignores it.
    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Self {
        let get = |key: &str| get(key).unwrap_or_default();
        let layout = get("XKB_DEFAULT_LAYOUT");
        XkbNames {
            rules: get("XKB_DEFAULT_RULES"),
            model: get("XKB_DEFAULT_MODEL"),
            variant: if layout.is_empty() { String::new() } else { get("XKB_DEFAULT_VARIANT") },
            layout,
            options: get("XKB_DEFAULT_OPTIONS"),
        }
    }

    /// The layout to build the keymap with. A variant belongs to a layout, and
    /// libxkbcommon ignores one it gets with an empty layout (it would keep
    /// QWERTY for `--variant dvorak` and report success), so the default
    /// layout is then named: `env_default` (`XKB_DEFAULT_LAYOUT`), or `us`,
    /// libxkbcommon's own.
    pub fn layout_to_build<'a>(&'a self, env_default: &'a str) -> &'a str {
        if !self.layout.is_empty() || self.variant.is_empty() {
            &self.layout
        } else if env_default.is_empty() {
            "us"
        } else {
            env_default
        }
    }

    /// The XKB name of layout number `index` (from 0), with its variant as in
    /// `us(dvorak)`. `env_default` as in [`Self::layout_to_build`]; `us`,
    /// libxkbcommon's default, where nothing is named.
    pub fn layout_label(&self, env_default: &str, index: u32) -> String {
        let nth = |list: &str| {
            let item = usize::try_from(index).ok().and_then(|i| list.split(',').nth(i));
            item.unwrap_or_default().trim().to_string()
        };
        let layout = match nth(self.layout_to_build(env_default)) {
            name if name.is_empty() => "us".to_string(),
            name => name,
        };
        match nth(&self.variant) {
            variant if variant.is_empty() => layout,
            variant => format!("{layout}({variant})"),
        }
    }

    /// The value of `field`.
    pub fn get(&self, field: XkbField) -> &str {
        match field {
            XkbField::Rules => &self.rules,
            XkbField::Model => &self.model,
            XkbField::Layout => &self.layout,
            XkbField::Variant => &self.variant,
            XkbField::Options => &self.options,
        }
    }

    fn get_mut(&mut self, field: XkbField) -> &mut String {
        match field {
            XkbField::Rules => &mut self.rules,
            XkbField::Model => &mut self.model,
            XkbField::Layout => &mut self.layout,
            XkbField::Variant => &mut self.variant,
            XkbField::Options => &mut self.options,
        }
    }
}

/// Where a `bspc input` option is stored: for a class or a device name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// `bspc input touchpad ...`.
    Class(DeviceClass),
    /// `bspc input 'SynPS/2 Synaptics TouchPad' ...`.
    Name(String),
}

impl Target {
    /// The devices it means, for messages: `touchpad devices`,
    /// `devices named 'X'`.
    pub fn describe(&self) -> String {
        match self {
            Target::Class(class) => format!("{} devices", class.name()),
            Target::Name(name) => format!("devices named '{name}'"),
        }
    }
}

/// A validated change waiting to be applied.
#[derive(Debug, Clone, PartialEq)]
pub enum Pending {
    /// `KeyboardHandle::change_repeat_info(rate, delay)`.
    Repeat {
        /// Repeats per second.
        rate: i32,
        /// Milliseconds before the first repeat.
        delay: i32,
    },
    /// Rebuild the keymap from [`InputModel::xkb`]; on failure put back
    /// `previous`, the names the current keymap was built from. Queued
    /// once however many fields one command changes.
    Keymap {
        /// What to restore if the new names do not compile.
        previous: XkbNames,
    },
    /// Make another layout of the keymap the active one.
    Layout(LayoutSwitch),
    /// Set one stored libinput option on the devices it now applies to.
    /// If `keys` is not empty and every one of them refuses the value,
    /// the stored value goes back to `previous` (if it is still this
    /// value: [`InputModel::restore`]) and the command fails, and
    /// `fallbacks` are not applied; a device that refuses while another
    /// takes it is only logged. (Nothing then has to be undone on a
    /// device: none took it.)
    Setting {
        /// Where the option is stored.
        target: Target,
        /// Never `ScrollFactor` (applied by the compositor, not libinput).
        option: InputOption,
        /// What was stored for `target` and this option before.
        previous: Option<InputOption>,
        /// [`DeviceInfo::key`] of every device to set it on.
        keys: Vec<String>,
        /// Devices of the class skipped before libinput was asked, because
        /// what they reported at plug-in time rules the value out: one
        /// message each, logged when the change is applied.
        skipped: Vec<String>,
        /// Devices that cannot take `option` and whose value from the
        /// model changes with it (the value it replaces was theirs), with
        /// [`DeviceInfo::key`] and what each gets instead: the next stored
        /// value it can take, else libinput's default. Applied, each on
        /// its own and only logged if refused, once some device of `keys`
        /// took `option`.
        fallbacks: Vec<(String, InputOption)>,
    },
}

/// Every input setting and device `bspc input` knows.
#[derive(Debug, Clone, Default)]
pub struct InputModel {
    /// Plugged-in devices, in plug order.
    pub devices: Vec<DeviceInfo>,
    /// Settings given to a class.
    class_settings: BTreeMap<DeviceClass, Settings>,
    /// Settings given to a device name.
    name_settings: BTreeMap<String, Settings>,
    /// Seat keyboard repeat `(rate, delay_ms)`.
    pub repeat: (i32, i32),
    /// The names the seat keymap is (being) built from.
    pub xkb: XkbNames,
    /// Validated, not yet applied changes.
    pub pending: Vec<Pending>,
    /// The fraction of a v120 wheel step `--scroll-factor` left over, per
    /// device key, as `(horizontal, vertical)` ([`Self::scale_axis`]).
    scroll_remainders: BTreeMap<String, (f64, f64)>,
}

fn print_settings(out: &mut String, settings: &Settings) {
    for kind in InputOptionKind::ALL {
        if let Some(option) = settings.get(&kind) {
            out.push_str(&format!("{} {}\n", kind.name(), option.value_string()));
        }
    }
}

impl InputModel {
    /// A model with no devices and nothing stored.
    pub fn new(repeat: (i32, i32), xkb: XkbNames) -> Self {
        InputModel { repeat, xkb, ..Default::default() }
    }

    /// One line per device: its classes (comma-separated, `other` if
    /// none), a space, its name.
    pub fn names(&self) -> Vec<String> {
        self.devices
            .iter()
            .map(|d| {
                let classes: Vec<&str> = d.classes.iter().map(|c| c.name()).collect();
                let classes = if classes.is_empty() { "other".to_string() } else { classes.join(",") };
                format!("{classes} {}", d.name)
            })
            .collect()
    }

    /// `device`'s settings: for a class, what is stored for it (and the
    /// repeat and xkb names for `keyboard`), which is the request, not what
    /// each device of the class took; for a device name, its class and the
    /// current values libinput reports, one block per device of that name,
    /// blocks separated by an empty line. `None` for an unknown name.
    pub fn settings(&self, device: &str) -> Option<String> {
        let mut out = String::new();
        if let Some(class) = DeviceClass::parse(device) {
            if class == DeviceClass::Keyboard {
                out.push_str(&format!("rate {}\ndelay {}\n", self.repeat.0, self.repeat.1));
                for field in [XkbField::Layout, XkbField::Variant, XkbField::Options, XkbField::Model, XkbField::Rules] {
                    out.push_str(&format!("{} {}\n", field.name(), self.xkb.get(field)));
                }
            }
            if let Some(stored) = self.class_settings.get(&class) {
                print_settings(&mut out, stored);
            }
            return Some(out);
        }
        let mut found = false;
        for d in self.devices.iter().filter(|d| d.name == device) {
            if found {
                out.push('\n');
            }
            found = true;
            let classes: Vec<&str> = d.classes.iter().map(|c| c.name()).collect();
            out.push_str(&format!("class {}\n", if classes.is_empty() { "other".to_string() } else { classes.join(",") }));
            let mut shown = d.current.clone();
            if d.support.kinds.contains(&InputOptionKind::ScrollFactor) {
                let factor = self.scroll_factor_of(d);
                shown.insert(InputOptionKind::ScrollFactor, InputOption::ScrollFactor(factor));
            }
            print_settings(&mut out, &shown);
        }
        found.then_some(out)
    }

    /// Validates every action of one `bspc input` command for `device`, in
    /// order, against a copy of the model, and keeps the copy (stored
    /// values and queued changes) only if all of them are accepted: one bad
    /// action leaves the model as it was. An option given more than once
    /// is validated each time but stored and queued once, with its last
    /// value: the earlier ones would have no effect, and a queued change
    /// for each would make a refused earlier one restore over the later
    /// one. A `--layout` without a `--variant` in the same command empties
    /// the variant, as `setxkbmap -layout` does.
    pub fn set_all(&mut self, device: &str, actions: &[InputAction]) -> Result<(), String> {
        let mut trial = self.clone();
        for action in actions {
            trial.set(device, action)?;
        }
        let kind_of = |a: &InputAction| match a {
            InputAction::Set(option) => Some(option.kind()),
            _ => None,
        };
        let superseded = |i: usize, a: &InputAction| {
            kind_of(a).is_some_and(|kind| actions.iter().skip(i + 1).any(|later| kind_of(later) == Some(kind)))
        };
        if actions.iter().enumerate().any(|(i, a)| superseded(i, a)) {
            trial = self.clone();
            for (i, action) in actions.iter().enumerate() {
                if !superseded(i, action) {
                    trial.set(device, action)?;
                }
            }
        }
        let sets = |field: XkbField| actions.iter().any(|a| matches!(a, InputAction::SetXkb(f, _) if *f == field));
        if sets(XkbField::Layout) && !sets(XkbField::Variant) {
            trial.xkb.variant.clear();
        }
        *self = trial;
        Ok(())
    }

    /// Validates `action` for `device` (a class or a device name), stores
    /// it and queues what has to change now. One action alone: a command
    /// goes through [`Self::set_all`].
    pub fn set(&mut self, device: &str, action: &InputAction) -> Result<(), String> {
        let class = DeviceClass::parse(device);
        match action {
            InputAction::SetRepeat { rate, delay } => {
                if class != Some(DeviceClass::Keyboard) {
                    return Err(format!("input: repeat is set on the seat keyboard: use 'keyboard', not '{device}'.\n"));
                }
                if *rate < 0 || *delay < 0 {
                    return Err("input: rate and delay must not be negative.\n".to_string());
                }
                self.repeat = (*rate, *delay);
                self.pending.push(Pending::Repeat { rate: *rate, delay: *delay });
                Ok(())
            }
            InputAction::SetXkb(field, value) => {
                if class != Some(DeviceClass::Keyboard) {
                    return Err(format!(
                        "input: {} is set on the seat keyboard: use 'keyboard', not '{device}'.\n",
                        field.name()
                    ));
                }
                if !self.pending.iter().any(|p| matches!(p, Pending::Keymap { .. })) {
                    self.pending.push(Pending::Keymap { previous: self.xkb.clone() });
                }
                *self.xkb.get_mut(*field) = value.clone();
                Ok(())
            }
            InputAction::SwitchLayout(switch) => {
                if class != Some(DeviceClass::Keyboard) {
                    return Err(format!(
                        "input: the active layout is set on the seat keyboard: use 'keyboard', not '{device}'.\n"
                    ));
                }
                self.pending.push(Pending::Layout(*switch));
                Ok(())
            }
            InputAction::Set(option) => match class {
                Some(class) => self.set_class(class, *option),
                None => self.set_name(device, *option),
            },
        }
    }

    fn set_class(&mut self, class: DeviceClass, option: InputOption) -> Result<(), String> {
        let kind = option.kind();
        if !class.allows(kind) {
            return Err(format!("input: {} devices have no {} setting.\n", class.name(), kind.name()));
        }
        let previous = self.class_settings.get(&class).and_then(|s| s.get(&kind)).copied();
        let before = self.effective_values(kind);
        self.class_settings.entry(class).or_default().insert(kind, option);
        // Every device of the class that has the option and that this class
        // setting is now the one for (no source above it the device can
        // take: a name setting, a later class setting): those that can take
        // the value get it, the others are skipped and get their next value
        // if it changed; if none can, the command fails.
        let mut keys = Vec::new();
        let mut refused = Vec::new();
        let mut fallbacks = Vec::new();
        let mut skipped = Vec::new();
        for (d, before) in self.devices.iter().zip(before) {
            if !d.support.kinds.contains(&kind) || !d.classes.contains(&class) {
                continue;
            }
            let top = self.sources(d, kind).find(|(c, o)| *c == Some(class) || d.support.check(o).is_ok());
            if top.map(|(c, _)| c) != Some(Some(class)) {
                continue;
            }
            match d.support.check(&option) {
                Ok(()) => keys.push(d.key.clone()),
                Err(why) => {
                    refused.push(format!("'{}' {why}", d.name));
                    self.fall_back(d, kind, before, &mut fallbacks, &mut skipped);
                }
            }
        }
        if let (true, Some(first)) = (keys.is_empty(), refused.first()) {
            self.restore(&Target::Class(class), &option, previous);
            return Err(format!(
                "input: no {} device can take {} {} ({first}).\n",
                class.name(),
                kind.name(),
                option.value_string()
            ));
        }
        skipped.splice(0..0, refused.into_iter().map(|why| format!("input: {why}: skipped")));
        self.queue(Target::Class(class), option, previous, keys, skipped, fallbacks);
        Ok(())
    }

    /// The stored values of `kind` that may apply to `d`, highest
    /// precedence first, each with the class it is stored for (`None`: its
    /// name setting): its name setting, then its classes', the last of
    /// [`CLASSES`] first. Whether `d` can take them is not looked at.
    fn sources<'a>(&'a self, d: &'a DeviceInfo, kind: InputOptionKind) -> impl Iterator<Item = (Option<DeviceClass>, &'a InputOption)> + 'a {
        let by_name = self.name_settings.get(&d.name).and_then(|s| s.get(&kind)).map(|o| (None, o));
        let by_class = CLASSES
            .iter()
            .rev()
            .filter(|c| d.classes.contains(c))
            .filter_map(move |c| self.class_settings.get(c).and_then(|s| s.get(&kind)).map(|o| (Some(*c), o)));
        by_name.into_iter().chain(by_class)
    }

    /// [`Self::effective_value`] of `kind` for every device, in order.
    fn effective_values(&self, kind: InputOptionKind) -> Vec<Option<InputOption>> {
        self.devices.iter().map(|d| self.effective_value(d, kind)).collect()
    }

    /// `d` cannot take a new stored value of `kind` that is now its first
    /// source: if its value from the model changed (it was `before`, the
    /// value replaced), queues what it gets now in `fallbacks`: the next
    /// stored value it can take, else libinput's default. Without either,
    /// it keeps what it has, and a message saying so goes in `skipped`.
    fn fall_back(
        &self,
        d: &DeviceInfo,
        kind: InputOptionKind,
        before: Option<InputOption>,
        fallbacks: &mut Vec<(String, InputOption)>,
        skipped: &mut Vec<String>,
    ) {
        let after = self.effective_value(d, kind);
        if kind == InputOptionKind::ScrollFactor || after == before {
            return;
        }
        match after.or_else(|| d.defaults.get(&kind).copied()) {
            Some(value) => fallbacks.push((d.key.clone(), value)),
            None => skipped.push(format!(
                "input: '{}' keeps its {} setting: no stored value it can take and no libinput default",
                d.name,
                kind.name()
            )),
        }
    }

    /// Puts back what was stored for `target` and the kind of `failed`
    /// before a change libinput refused on every device (`previous`, or
    /// nothing), if what is stored now is still `failed` (a later value
    /// stored meanwhile is left alone).
    pub fn restore(&mut self, target: &Target, failed: &InputOption, previous: Option<InputOption>) {
        let kind = failed.kind();
        let stored = match target {
            Target::Class(class) => self.class_settings.get_mut(class),
            Target::Name(name) => self.name_settings.get_mut(name),
        };
        let Some(stored) = stored else {
            return;
        };
        if stored.get(&kind) != Some(failed) {
            return;
        }
        match previous {
            Some(option) => {
                stored.insert(kind, option);
            }
            None => {
                stored.remove(&kind);
            }
        }
    }

    fn set_name(&mut self, name: &str, option: InputOption) -> Result<(), String> {
        let kind = option.kind();
        let mut first_error = None;
        let mut keys = Vec::new();
        for d in self.devices.iter().filter(|d| d.name == name) {
            match d.support.check(&option) {
                Ok(()) => keys.push(d.key.clone()),
                Err(why) => {
                    first_error.get_or_insert(why);
                }
            }
        }
        if keys.is_empty() {
            return Err(match first_error {
                Some(why) => format!("input: '{name}' {why}.\n"),
                None => format!("input: unknown device '{name}'.\n"),
            });
        }
        let previous = self.name_settings.get(name).and_then(|s| s.get(&kind)).copied();
        let before = self.effective_values(kind);
        self.name_settings.entry(name.to_string()).or_default().insert(kind, option);
        // A device of this name that cannot take the value falls through
        // to its class setting: it gets that (or libinput's default) if its
        // value changed.
        let mut fallbacks = Vec::new();
        let mut skipped = Vec::new();
        for (d, before) in self.devices.iter().zip(before) {
            if d.name == name && d.support.check(&option).is_err() {
                self.fall_back(d, kind, before, &mut fallbacks, &mut skipped);
            }
        }
        self.queue(Target::Name(name.to_string()), option, previous, keys, skipped, fallbacks);
        Ok(())
    }

    /// Queues `option` for the devices `keys`. Nothing is queued for
    /// `ScrollFactor`, which the compositor applies itself. The devices'
    /// current values are left alone: the backend re-reads them after
    /// applying.
    fn queue(
        &mut self,
        target: Target,
        option: InputOption,
        previous: Option<InputOption>,
        keys: Vec<String>,
        skipped: Vec<String>,
        fallbacks: Vec<(String, InputOption)>,
    ) {
        if option.kind() == InputOptionKind::ScrollFactor || keys.is_empty() {
            return;
        }
        self.pending.push(Pending::Setting { target, option, previous, keys, skipped, fallbacks });
    }

    /// The value of `kind` that applies to `d`: the first of its stored
    /// values ([`Self::sources`]: name setting, then class settings) it can
    /// take; `None` if there is none. A name setting this device cannot
    /// take (another device of the same name could) falls through to the
    /// class settings, and a class setting it cannot take to the next
    /// class's.
    fn effective_value(&self, d: &DeviceInfo, kind: InputOptionKind) -> Option<InputOption> {
        self.sources(d, kind).map(|(_, o)| o).find(|o| d.support.check(o).is_ok()).copied()
    }

    /// Every stored value that applies to `d`.
    pub fn effective(&self, d: &DeviceInfo) -> Settings {
        InputOptionKind::ALL
            .into_iter()
            .filter_map(|kind| self.effective_value(d, kind).map(|o| (kind, o)))
            .collect()
    }

    /// A device was plugged in: remembers it and returns the libinput
    /// options to set on it (stored class and name settings it supports).
    pub fn added(&mut self, mut info: DeviceInfo) -> Vec<InputOption> {
        let options: Vec<InputOption> = self
            .effective(&info)
            .into_values()
            .filter(|o| o.kind() != InputOptionKind::ScrollFactor)
            .collect();
        for option in &options {
            info.current.insert(option.kind(), *option);
        }
        self.devices.retain(|d| d.key != info.key);
        self.devices.push(info);
        options
    }

    /// A device was unplugged. Its name settings stay for when it is back;
    /// its scroll remainder goes.
    pub fn removed(&mut self, key: &str) {
        self.devices.retain(|d| d.key != key);
        self.scroll_remainders.remove(key);
    }

    /// Replaces `key`'s current values with what libinput reports.
    pub fn set_current(&mut self, key: &str, current: Settings) {
        if let Some(d) = self.devices.iter_mut().find(|d| d.key == key) {
            d.current = current;
        }
    }

    /// Whether any `scroll-factor` is stored: if not, every factor is 1
    /// and the axis path need not look the device up.
    pub fn has_scroll_factor(&self) -> bool {
        let k = InputOptionKind::ScrollFactor;
        self.class_settings.values().chain(self.name_settings.values()).any(|s| s.contains_key(&k))
    }

    /// The scroll multiplier for the device with this key (1 if unknown).
    pub fn scroll_factor(&self, key: &str) -> f64 {
        self.devices.iter().find(|d| d.key == key).map_or(1.0, |d| self.scroll_factor_of(d))
    }

    fn scroll_factor_of(&self, d: &DeviceInfo) -> f64 {
        match self.effective_value(d, InputOptionKind::ScrollFactor) {
            Some(InputOption::ScrollFactor(f)) => f,
            _ => 1.0,
        }
    }

    /// One axis of an axis event from the device `key`, scaled by its
    /// scroll factor ([`scale_scroll`]), carrying the device's leftover
    /// fraction of a v120 step for that axis from one event to the next.
    pub fn scale_axis(&mut self, key: &str, vertical: bool, value: f64, v120: Option<f64>) -> (f64, Option<f64>) {
        let factor = self.scroll_factor(key);
        if factor == 1.0 {
            return (value, v120);
        }
        let remainders = self.scroll_remainders.entry(key.to_string()).or_default();
        let remainder = if vertical { &mut remainders.1 } else { &mut remainders.0 };
        scale_scroll(value, v120, factor, remainder)
    }
}

/// Multiplies one axis event's amounts by `factor`: the continuous value,
/// and the v120 discrete steps, which are whole numbers on the wire: the
/// fraction rounding drops is kept in `remainder` and added to the next
/// event, so the steps add up to the exact scaled total over time (a
/// high-resolution wheel's 15-unit events at 0.1 give 2, 1, 2, 1 ..., not
/// 2 each, and at 0.03 mostly 0 with a 1 every few events, not 0 forever).
/// Returns them unchanged for a factor of 1.
pub fn scale_scroll(value: f64, v120: Option<f64>, factor: f64, remainder: &mut f64) -> (f64, Option<f64>) {
    if factor == 1.0 {
        return (value, v120);
    }
    let v120 = v120.map(|v| {
        let exact = v * factor + *remainder;
        let whole = exact.round();
        *remainder = exact - whole;
        whole
    });
    (value * factor, v120)
}

#[cfg(test)]
mod tests {
    use super::*;
    use bsp_ipc::command::TapButtonMap;

    fn touchpad(key: &str, name: &str) -> DeviceInfo {
        use InputOptionKind as K;
        DeviceInfo {
            key: key.into(),
            name: name.into(),
            classes: vec![DeviceClass::Touchpad],
            support: Support {
                kinds: vec![
                    K::Accel,
                    K::AccelProfile,
                    K::Tap,
                    K::TapButtonMap,
                    K::Drag,
                    K::DragLock,
                    K::NaturalScroll,
                    K::Dwt,
                    K::ScrollMethod,
                    K::ClickMethod,
                    K::LeftHanded,
                    K::MiddleEmulation,
                    K::Events,
                    K::ScrollFactor,
                ],
                scroll_methods: vec![ScrollMethod::TwoFinger, ScrollMethod::Edge],
                click_methods: vec![ClickMethod::ButtonAreas, ClickMethod::Clickfinger],
                accel_profiles: vec![AccelProfile::Flat, AccelProfile::Adaptive],
                events: vec![SendEvents::Disabled, SendEvents::DisabledOnExternalMouse],
            },
            current: Settings::from([(K::Tap, InputOption::Tap(false))]),
            defaults: Settings::from([
                (K::Tap, InputOption::Tap(false)),
                (K::Events, InputOption::Events(SendEvents::Enabled)),
                (K::AccelProfile, InputOption::AccelProfile(AccelProfile::Adaptive)),
            ]),
        }
    }

    fn mouse(key: &str, name: &str) -> DeviceInfo {
        use InputOptionKind as K;
        DeviceInfo {
            key: key.into(),
            name: name.into(),
            classes: vec![DeviceClass::Pointer],
            support: Support {
                kinds: vec![K::Accel, K::AccelProfile, K::NaturalScroll, K::LeftHanded, K::Events, K::ScrollFactor],
                accel_profiles: vec![AccelProfile::Flat, AccelProfile::Adaptive],
                events: vec![SendEvents::Disabled],
                ..Default::default()
            },
            current: Settings::new(),
            defaults: Settings::from([
                (K::Events, InputOption::Events(SendEvents::Enabled)),
                (K::AccelProfile, InputOption::AccelProfile(AccelProfile::Adaptive)),
            ]),
        }
    }

    fn keyboard(key: &str) -> DeviceInfo {
        DeviceInfo {
            key: key.into(),
            name: "AT keyboard".into(),
            classes: vec![DeviceClass::Keyboard],
            support: Support { kinds: vec![InputOptionKind::Events], ..Default::default() },
            current: Settings::new(),
            defaults: Settings::new(),
        }
    }

    fn model() -> InputModel {
        let mut m = InputModel::new((25, 600), XkbNames::default());
        m.added(touchpad("event1", "Synaptics"));
        m.added(mouse("event2", "Logitech"));
        m.added(keyboard("event3"));
        m
    }

    fn set(m: &mut InputModel, device: &str, option: InputOption) -> Result<(), String> {
        m.set(device, &InputAction::Set(option))
    }

    fn queued(m: &InputModel) -> Vec<(String, InputOption)> {
        m.pending
            .iter()
            .filter_map(|p| match p {
                Pending::Setting { keys, option, .. } => Some(keys.iter().map(|k| (k.clone(), *option)).collect::<Vec<_>>()),
                _ => None,
            })
            .flatten()
            .collect()
    }

    #[test]
    fn class_names_and_listing() {
        assert_eq!(DeviceClass::parse("touchpad"), Some(DeviceClass::Touchpad));
        assert_eq!(DeviceClass::parse("Synaptics"), None);
        let mut m = model();
        m.added(DeviceInfo { classes: vec![], ..keyboard("event9") });
        assert_eq!(
            m.names(),
            vec!["touchpad Synaptics", "pointer Logitech", "keyboard AT keyboard", "other AT keyboard"]
        );
    }

    #[test]
    fn class_setting_reaches_only_matching_devices_that_support_it() {
        let mut m = model();
        set(&mut m, "touchpad", InputOption::Tap(true)).unwrap();
        assert_eq!(queued(&m), vec![("event1".to_string(), InputOption::Tap(true))]);
        m.pending.clear();
        // `pointer` excludes touchpads.
        set(&mut m, "pointer", InputOption::Accel(0.3)).unwrap();
        assert_eq!(queued(&m), vec![("event2".to_string(), InputOption::Accel(0.3))]);
        m.pending.clear();
        // A method the only touchpad lacks: refused, nothing stored.
        let err = set(&mut m, "touchpad", InputOption::ScrollMethod(ScrollMethod::OnButtonDown)).unwrap_err();
        assert_eq!(
            err,
            "input: no touchpad device can take scroll-method on_button_down ('Synaptics' does not support scroll-method on_button_down).\n"
        );
        assert!(m.pending.is_empty());
        assert_eq!(m.settings("touchpad").unwrap(), "tap on\n");
        // A second touchpad that has it: it gets it, the first is skipped (logged).
        let mut other = touchpad("event7", "Elan");
        other.support.scroll_methods.push(ScrollMethod::OnButtonDown);
        m.added(other);
        set(&mut m, "touchpad", InputOption::ScrollMethod(ScrollMethod::OnButtonDown)).unwrap();
        assert_eq!(queued(&m), vec![("event7".to_string(), InputOption::ScrollMethod(ScrollMethod::OnButtonDown))]);
        let Some(Pending::Setting { skipped, previous, .. }) = m.pending.first() else { panic!("{:?}", m.pending) };
        assert_eq!(skipped, &vec!["input: 'Synaptics' does not support scroll-method on_button_down: skipped".to_string()]);
        assert_eq!(previous, &None);
    }

    #[test]
    fn a_class_with_no_device_stores_the_setting_for_later() {
        let mut m = model();
        set(&mut m, "tablet", InputOption::LeftHanded(true)).unwrap();
        set(&mut m, "touch", InputOption::Events(SendEvents::Disabled)).unwrap();
        assert!(m.pending.is_empty());
        assert_eq!(m.settings("tablet").unwrap(), "left-handed on\n");
    }

    #[test]
    fn restore_puts_back_the_previous_stored_value() {
        let mut m = model();
        set(&mut m, "pointer", InputOption::Accel(0.3)).unwrap();
        set(&mut m, "pointer", InputOption::Accel(0.6)).unwrap();
        let Some(Pending::Setting { target, previous, option, .. }) = m.pending.last().cloned() else { panic!() };
        assert_eq!(previous, Some(InputOption::Accel(0.3)));
        m.restore(&target, &option, previous);
        assert_eq!(m.settings("pointer").unwrap(), "accel 0.3\n");
        m.restore(&target, &InputOption::Accel(0.3), None);
        assert_eq!(m.settings("pointer").unwrap(), "");
        set(&mut m, "Logitech", InputOption::Accel(0.1)).unwrap();
        m.restore(&Target::Name("Logitech".into()), &InputOption::Accel(0.1), None);
        let mouse_dev = m.devices.iter().find(|d| d.key == "event2").unwrap().clone();
        assert_eq!(m.effective(&mouse_dev).get(&InputOptionKind::Accel), None);
    }

    #[test]
    fn one_command_is_all_or_nothing() {
        let mut m = model();
        let actions = [
            InputAction::SetXkb(XkbField::Layout, "us,ru".into()),
            InputAction::SetRepeat { rate: 40, delay: 250 },
            InputAction::Set(InputOption::Tap(true)),
        ];
        let err = m.set_all("keyboard", &actions).unwrap_err();
        assert!(err.contains("keyboard devices have no tap"), "{err}");
        assert!(m.pending.is_empty(), "nothing queued: {:?}", m.pending);
        assert_eq!(m.xkb.layout, "");
        assert_eq!(m.repeat, (25, 600));
        // A failing action after a class setting leaves the class setting unstored.
        let err = m
            .set_all("touchpad", &[InputAction::Set(InputOption::Tap(true)), InputAction::Set(InputOption::Accel(0.5)), InputAction::SetRepeat { rate: 1, delay: 1 }])
            .unwrap_err();
        assert!(err.contains("repeat is set on the seat keyboard"), "{err}");
        assert_eq!(m.settings("touchpad").unwrap(), "");
        assert!(m.pending.is_empty());
        // All good: everything is kept.
        m.set_all("keyboard", &actions[..2]).unwrap();
        assert_eq!(m.xkb.layout, "us,ru");
        assert_eq!(m.repeat, (40, 250));
        assert_eq!(m.pending.len(), 2);
    }

    #[test]
    fn layout_without_variant_empties_the_variant() {
        let names = XkbNames { layout: "de".into(), variant: "nodeadkeys".into(), options: "caps:escape".into(), model: "pc105".into(), ..Default::default() };
        let mut m = InputModel::new((25, 200), names);
        m.set_all("keyboard", &[InputAction::SetXkb(XkbField::Layout, "us,de".into())]).unwrap();
        assert_eq!(m.xkb.layout, "us,de");
        assert_eq!(m.xkb.variant, "");
        assert_eq!(m.xkb.options, "caps:escape", "options are kept");
        assert_eq!(m.xkb.model, "pc105", "the model is kept");
        // Both in one command, in either order: the variant given is kept.
        m.set_all("keyboard", &[InputAction::SetXkb(XkbField::Variant, ",nodeadkeys".into()), InputAction::SetXkb(XkbField::Layout, "us,de".into())]).unwrap();
        assert_eq!(m.xkb.variant, ",nodeadkeys");
        // A variant alone keeps the layout.
        m.set_all("keyboard", &[InputAction::SetXkb(XkbField::Variant, "".into())]).unwrap();
        assert_eq!(m.xkb.layout, "us,de");
        // Options alone keep the variant.
        m.set_all("keyboard", &[InputAction::SetXkb(XkbField::Variant, ",nodeadkeys".into())]).unwrap();
        m.set_all("keyboard", &[InputAction::SetXkb(XkbField::Options, "".into())]).unwrap();
        assert_eq!(m.xkb.variant, ",nodeadkeys");
    }

    #[test]
    fn class_setting_a_class_never_has_is_refused() {
        let mut m = model();
        assert!(set(&mut m, "keyboard", InputOption::Tap(true)).unwrap_err().contains("keyboard devices have no tap"));
        assert!(set(&mut m, "pointer", InputOption::Dwt(true)).is_err());
        assert!(set(&mut m, "keyboard", InputOption::Accel(0.5)).is_err());
        set(&mut m, "keyboard", InputOption::Events(SendEvents::Enabled)).unwrap();
        set(&mut m, "tablet", InputOption::LeftHanded(true)).unwrap();
        assert_eq!(queued(&m), vec![("event3".to_string(), InputOption::Events(SendEvents::Enabled))]);
    }

    #[test]
    fn name_setting_needs_a_known_device_that_supports_it() {
        let mut m = model();
        assert!(set(&mut m, "Nope", InputOption::Tap(true)).unwrap_err().contains("unknown device 'Nope'"));
        let err = set(&mut m, "Logitech", InputOption::Tap(true)).unwrap_err();
        assert_eq!(err, "input: 'Logitech' has no tap setting.\n");
        let err = set(&mut m, "Synaptics", InputOption::ScrollMethod(ScrollMethod::OnButtonDown)).unwrap_err();
        assert!(err.contains("does not support scroll-method on_button_down"), "{err}");
        assert!(m.pending.is_empty());
        set(&mut m, "Synaptics", InputOption::Tap(true)).unwrap();
        assert_eq!(queued(&m), vec![("event1".to_string(), InputOption::Tap(true))]);
    }

    #[test]
    fn name_settings_win_over_class_settings() {
        let mut m = model();
        set(&mut m, "Synaptics", InputOption::NaturalScroll(false)).unwrap();
        m.pending.clear();
        set(&mut m, "touchpad", InputOption::NaturalScroll(true)).unwrap();
        assert!(queued(&m).is_empty(), "the name setting overrides it");
        // Another touchpad without a name setting gets the class value.
        let applied = m.added(touchpad("event7", "Elan"));
        assert!(applied.contains(&InputOption::NaturalScroll(true)));
        let d = m.devices.iter().find(|d| d.key == "event1").unwrap().clone();
        assert_eq!(m.effective(&d).get(&InputOptionKind::NaturalScroll), Some(&InputOption::NaturalScroll(false)));
    }

    #[test]
    fn a_name_setting_one_same_named_device_cannot_take_leaves_it_the_class_setting() {
        let mut m = model();
        // A receiver showing up as a touchpad and a mouse under one name.
        m.added(mouse("event8", "Synaptics"));
        set(&mut m, "pointer", InputOption::ScrollMethod(ScrollMethod::None)).unwrap();
        set(&mut m, "Synaptics", InputOption::ScrollMethod(ScrollMethod::Edge)).unwrap();
        let touch = m.devices.iter().find(|d| d.key == "event1").unwrap().clone();
        assert_eq!(touch.support.check(&InputOption::ScrollMethod(ScrollMethod::Edge)), Ok(()));
        assert_eq!(
            m.effective(&touch).get(&InputOptionKind::ScrollMethod),
            Some(&InputOption::ScrollMethod(ScrollMethod::Edge))
        );
        // The mouse has no scroll methods at all: neither applies to it.
        let mouse_dev = m.devices.iter().find(|d| d.key == "event8").unwrap().clone();
        assert_eq!(m.effective(&mouse_dev).get(&InputOptionKind::ScrollMethod), None);
        // But it keeps the class accel profile when the name one is not for it.
        set(&mut m, "pointer", InputOption::AccelProfile(AccelProfile::Flat)).unwrap();
        set(&mut m, "Synaptics", InputOption::Events(SendEvents::DisabledOnExternalMouse)).unwrap();
        set(&mut m, "pointer", InputOption::Events(SendEvents::Disabled)).unwrap();
        assert_eq!(
            m.effective(&mouse_dev).get(&InputOptionKind::Events),
            Some(&InputOption::Events(SendEvents::Disabled)),
            "the mouse cannot take disabled_on_external_mouse, so the class value applies"
        );
    }

    #[test]
    fn settings_are_reapplied_to_devices_plugged_in_later() {
        let mut m = model();
        set(&mut m, "touchpad", InputOption::Tap(true)).unwrap();
        set(&mut m, "touchpad", InputOption::TapButtonMap(TapButtonMap::LeftMiddleRight)).unwrap();
        set(&mut m, "touchpad", InputOption::ScrollFactor(0.5)).unwrap();
        set(&mut m, "Synaptics", InputOption::Accel(-0.5)).unwrap();
        m.removed("event1");
        assert_eq!(m.scroll_factor("event1"), 1.0);
        let applied = m.added(touchpad("event4", "Synaptics"));
        assert_eq!(
            applied,
            vec![
                InputOption::Accel(-0.5),
                InputOption::Tap(true),
                InputOption::TapButtonMap(TapButtonMap::LeftMiddleRight),
            ],
            "name and class settings, not the compositor-side scroll factor"
        );
        assert_eq!(m.scroll_factor("event4"), 0.5);
        // A mouse plugged in later gets nothing from touchpad settings.
        assert!(m.added(mouse("event5", "Other mouse")).is_empty());
        assert_eq!(m.scroll_factor("event5"), 1.0);
    }

    #[test]
    fn scroll_factor_is_stored_but_never_queued_for_libinput() {
        let mut m = model();
        assert!(!m.has_scroll_factor());
        set(&mut m, "Logitech", InputOption::ScrollFactor(2.0)).unwrap();
        assert!(m.has_scroll_factor());
        assert!(m.pending.is_empty());
        assert_eq!(m.scroll_factor("event2"), 2.0);
        assert_eq!(m.scroll_factor("event1"), 1.0);
        assert!(m.settings("Logitech").unwrap().contains("scroll-factor 2\n"));
        assert!(set(&mut m, "AT keyboard", InputOption::ScrollFactor(2.0)).is_err());
    }

    #[test]
    fn scale_scroll_scales_value_and_rounds_discrete_steps() {
        let mut r = 0.0;
        assert_eq!(scale_scroll(15.0, Some(120.0), 1.0, &mut r), (15.0, Some(120.0)));
        assert_eq!(scale_scroll(15.0, Some(120.0), 0.5, &mut r), (7.5, Some(60.0)));
        assert_eq!(scale_scroll(10.0, Some(120.0), 0.25, &mut r), (2.5, Some(30.0)));
        // Steps are whole v120 units after scaling.
        assert_eq!(scale_scroll(15.0, Some(120.0), 0.7, &mut r), (15.0 * 0.7, Some(84.0)));
        assert_eq!(scale_scroll(-4.0, None, 2.0, &mut r), (-8.0, None));
        assert_eq!(r, 0.0);
    }

    #[test]
    fn scale_scroll_keeps_the_fraction_so_the_total_is_exact() {
        // A high-resolution wheel: 8 events of 15 make one 120 notch.
        let mut r = 0.0;
        let steps: Vec<f64> = (0..8).filter_map(|_| scale_scroll(1.875, Some(15.0), 0.1, &mut r).1).collect();
        assert_eq!(steps, vec![2.0, 1.0, 2.0, 1.0, 2.0, 1.0, 2.0, 1.0]);
        assert_eq!(steps.iter().sum::<f64>(), 12.0, "120 * 0.1");
        // A factor that rounds every single event to 0 still scrolls.
        let mut r = 0.0;
        let total: f64 = (0..80).filter_map(|_| scale_scroll(1.875, Some(15.0), 0.03, &mut r).1).sum();
        assert_eq!(total, 36.0, "10 notches * 120 * 0.03");
        // Upscaling a classic wheel stays exact too.
        let mut r = 0.0;
        let total: f64 = (0..3).filter_map(|_| scale_scroll(15.0, Some(120.0), 1.3, &mut r).1).sum();
        assert_eq!(total, 468.0);
    }

    #[test]
    fn scroll_remainders_are_kept_per_device_and_axis_and_dropped_on_unplug() {
        let mut m = model();
        set(&mut m, "pointer", InputOption::ScrollFactor(0.1)).unwrap();
        // Logitech (a pointer) is scaled; the touchpad is not.
        assert_eq!(m.scale_axis("event1", true, 1.875, Some(15.0)), (1.875, Some(15.0)));
        assert_eq!(m.scale_axis("event2", true, 1.875, Some(15.0)).1, Some(2.0));
        // The horizontal axis has a remainder of its own.
        assert_eq!(m.scale_axis("event2", false, 1.875, Some(15.0)).1, Some(2.0));
        assert_eq!(m.scale_axis("event2", true, 1.875, Some(15.0)).1, Some(1.0));
        assert_eq!(m.scale_axis("event2", false, 1.875, Some(15.0)).1, Some(1.0));
        m.scale_axis("event2", true, 1.875, Some(15.0));
        m.removed("event2");
        assert!(m.scroll_remainders.is_empty());
        m.added(mouse("event2", "Logitech"));
        assert_eq!(m.scale_axis("event2", true, 1.875, Some(15.0)).1, Some(2.0), "starts afresh");
    }

    #[test]
    fn same_named_devices_are_all_shown() {
        let mut m = model();
        m.added(mouse("event8", "Synaptics"));
        assert_eq!(
            m.settings("Synaptics").unwrap(),
            "class touchpad\ntap off\nscroll-factor 1\n\nclass pointer\nscroll-factor 1\n"
        );
    }

    #[test]
    fn repeat_and_xkb_only_on_keyboard_class() {
        let mut m = model();
        assert!(m.set("AT keyboard", &InputAction::SetRepeat { rate: 30, delay: 300 }).is_err());
        assert!(m.set("pointer", &InputAction::SetXkb(XkbField::Layout, "us".into())).is_err());
        m.set("keyboard", &InputAction::SetRepeat { rate: 30, delay: 300 }).unwrap();
        assert_eq!(m.pending, vec![Pending::Repeat { rate: 30, delay: 300 }]);
    }

    #[test]
    fn xkb_changes_in_one_command_queue_one_rebuild_with_the_old_names() {
        let mut m = InputModel::new((25, 200), XkbNames { layout: "us".into(), ..Default::default() });
        m.set("keyboard", &InputAction::SetXkb(XkbField::Layout, "us,ro".into())).unwrap();
        m.set("keyboard", &InputAction::SetXkb(XkbField::Options, "grp:alt_shift_toggle".into())).unwrap();
        assert_eq!(
            m.pending,
            vec![Pending::Keymap { previous: XkbNames { layout: "us".into(), ..Default::default() } }]
        );
        assert_eq!(m.xkb.layout, "us,ro");
        assert_eq!(m.xkb.options, "grp:alt_shift_toggle");
        let s = m.settings("keyboard").unwrap();
        assert!(s.starts_with("rate 25\ndelay 200\nlayout us,ro\nvariant \noptions grp:alt_shift_toggle\n"), "{s}");
    }

    #[test]
    fn xkb_names_come_from_the_environment() {
        let names = XkbNames::from_lookup(|k| match k {
            "XKB_DEFAULT_LAYOUT" => Some("us,ro".into()),
            "XKB_DEFAULT_OPTIONS" => Some("caps:escape".into()),
            _ => None,
        });
        assert_eq!(names, XkbNames { layout: "us,ro".into(), options: "caps:escape".into(), ..Default::default() });
    }

    #[test]
    fn a_variant_without_a_layout_in_the_environment_is_left_out() {
        let names = XkbNames::from_lookup(|k| (k == "XKB_DEFAULT_VARIANT").then(|| "dvorak".into()));
        assert_eq!(names, XkbNames::default());
    }

    #[test]
    fn the_active_layout_is_switched_on_the_keyboard_class_only() {
        let mut m = model();
        let next = InputAction::SwitchLayout(LayoutSwitch::Next);
        assert!(m.set_all("touchpad", std::slice::from_ref(&next)).is_err());
        assert!(m.pending.is_empty());
        m.set_all("keyboard", &[InputAction::SetXkb(XkbField::Layout, "us,de".into()), next]).unwrap();
        // After the new keymap, so it switches within that one.
        assert!(matches!(m.pending[..], [Pending::Keymap { .. }, Pending::Layout(LayoutSwitch::Next)]));
    }

    #[test]
    fn a_layout_is_labelled_with_its_name_and_variant() {
        let names = XkbNames { layout: "us,ru".into(), variant: ",phonetic".into(), ..Default::default() };
        assert_eq!(names.layout_label("", 0), "us");
        assert_eq!(names.layout_label("", 1), "ru(phonetic)");
        assert_eq!(XkbNames::default().layout_label("", 0), "us");
        let dvorak = XkbNames { variant: "dvorak".into(), ..Default::default() };
        assert_eq!(dvorak.layout_label("de", 0), "de(dvorak)");
    }

    #[test]
    fn a_variant_alone_is_built_with_the_default_layout() {
        let dvorak = XkbNames { variant: "dvorak".into(), ..Default::default() };
        assert_eq!(dvorak.layout_to_build(""), "us");
        assert_eq!(dvorak.layout_to_build("de"), "de");
        let french = XkbNames { layout: "fr".into(), ..dvorak.clone() };
        assert_eq!(french.layout_to_build("de"), "fr");
        // Nothing set: libxkbcommon's default, as before.
        assert_eq!(XkbNames::default().layout_to_build("de"), "");

        // What libxkbcommon makes of it.
        let layout_name = |layout: &str| {
            let context = xkbcommon::xkb::Context::new(xkbcommon::xkb::CONTEXT_NO_ENVIRONMENT_NAMES);
            xkbcommon::xkb::Keymap::new_from_names(&context, "", "", layout, "dvorak", None, xkbcommon::xkb::KEYMAP_COMPILE_NO_FLAGS)
                .map(|keymap| keymap.layout_get_name(0).to_string())
        };
        assert_eq!(layout_name("").as_deref(), Some("English (US)"), "the variant is ignored");
        assert_eq!(layout_name(dvorak.layout_to_build("")).as_deref(), Some("English (Dvorak)"));
    }

    #[test]
    fn device_settings_show_class_and_current_values() {
        let mut m = model();
        assert_eq!(m.settings("Synaptics").unwrap(), "class touchpad\ntap off\nscroll-factor 1\n");
        set(&mut m, "Synaptics", InputOption::Tap(true)).unwrap();
        // What libinput reports, not what was asked, until it is re-read.
        assert!(m.settings("Synaptics").unwrap().contains("tap off\n"));
        m.set_current("event1", Settings::from([(InputOptionKind::Tap, InputOption::Tap(true))]));
        assert!(m.settings("Synaptics").unwrap().contains("tap on\n"));
        assert_eq!(m.settings("touchpad").unwrap(), "");
        set(&mut m, "touchpad", InputOption::Dwt(true)).unwrap();
        assert_eq!(m.settings("touchpad").unwrap(), "dwt on\n");
        assert!(m.settings("Nope").is_none());
    }

    #[test]
    fn support_check_accepts_none_and_enabled_wherever_the_option_exists() {
        let d = mouse("e", "m");
        assert!(d.support.check(&InputOption::Events(SendEvents::Enabled)).is_ok());
        assert!(d.support.check(&InputOption::Events(SendEvents::DisabledOnExternalMouse)).is_err());
        assert!(d.support.check(&InputOption::ScrollMethod(ScrollMethod::None)).is_err(), "no scroll methods at all");
        let t = touchpad("e", "t");
        assert!(t.support.check(&InputOption::ScrollMethod(ScrollMethod::None)).is_ok());
        assert!(t.support.check(&InputOption::ClickMethod(ClickMethod::None)).is_ok());
    }

    #[test]
    fn restore_leaves_a_value_stored_since_alone() {
        let mut m = model();
        set(&mut m, "pointer", InputOption::Accel(0.3)).unwrap();
        let target = Target::Class(DeviceClass::Pointer);
        // 0.6 failed, but 0.3 is stored now: kept.
        m.restore(&target, &InputOption::Accel(0.6), None);
        assert_eq!(m.settings("pointer").unwrap(), "accel 0.3\n");
        m.restore(&target, &InputOption::Accel(0.3), Some(InputOption::Accel(0.1)));
        assert_eq!(m.settings("pointer").unwrap(), "accel 0.1\n");
    }

    #[test]
    fn an_option_repeated_in_one_command_is_queued_once_with_its_last_value() {
        let mut m = model();
        let flat = InputAction::Set(InputOption::AccelProfile(AccelProfile::Flat));
        let adaptive = InputAction::Set(InputOption::AccelProfile(AccelProfile::Adaptive));
        m.set_all("touchpad", &[flat.clone(), InputAction::Set(InputOption::Tap(true)), adaptive.clone()]).unwrap();
        let settings: Vec<(Target, InputOption, Option<InputOption>)> = m
            .pending
            .iter()
            .filter_map(|p| match p {
                Pending::Setting { target, option, previous, .. } => Some((target.clone(), *option, *previous)),
                _ => None,
            })
            .collect();
        let class = Target::Class(DeviceClass::Touchpad);
        assert_eq!(
            settings,
            vec![
                (class.clone(), InputOption::Tap(true), None),
                (class.clone(), InputOption::AccelProfile(AccelProfile::Adaptive), None),
            ]
        );
        // libinput refusing the (only) queued value puts back what was there
        // before the command, not the dropped `flat`.
        m.restore(&class, &InputOption::AccelProfile(AccelProfile::Adaptive), None);
        assert_eq!(m.settings("touchpad").unwrap(), "tap on\n");
        // An earlier invalid one still fails the whole command.
        let bad = InputAction::Set(InputOption::ScrollMethod(ScrollMethod::OnButtonDown));
        let edge = InputAction::Set(InputOption::ScrollMethod(ScrollMethod::Edge));
        assert!(m.set_all("touchpad", &[bad, edge]).is_err());
        // By name too.
        m.pending.clear();
        m.set_all("Logitech", &[flat, adaptive]).unwrap();
        assert_eq!(queued(&m), vec![("event2".to_string(), InputOption::AccelProfile(AccelProfile::Adaptive))]);
    }

    fn fallbacks(m: &InputModel) -> Vec<(String, InputOption)> {
        m.pending
            .iter()
            .filter_map(|p| match p {
                Pending::Setting { fallbacks, .. } => Some(fallbacks.clone()),
                _ => None,
            })
            .flatten()
            .collect()
    }

    #[test]
    fn a_device_that_cannot_take_the_new_value_gets_its_next_one() {
        let mut m = model();
        // A touchpad and a mouse under one name.
        m.added(mouse("event8", "Synaptics"));
        set(&mut m, "Synaptics", InputOption::Events(SendEvents::Disabled)).unwrap();
        assert_eq!(queued(&m), vec![("event1".to_string(), InputOption::Events(SendEvents::Disabled)), ("event8".to_string(), InputOption::Events(SendEvents::Disabled))]);
        m.pending.clear();
        // The mouse cannot be `disabled_on_external_mouse`: it gets libinput's
        // default back, not left disabled.
        set(&mut m, "Synaptics", InputOption::Events(SendEvents::DisabledOnExternalMouse)).unwrap();
        assert_eq!(queued(&m), vec![("event1".to_string(), InputOption::Events(SendEvents::DisabledOnExternalMouse))]);
        assert_eq!(fallbacks(&m), vec![("event8".to_string(), InputOption::Events(SendEvents::Enabled))]);
        m.pending.clear();
        // With a class value it can take, it gets that instead.
        set(&mut m, "pointer", InputOption::Events(SendEvents::Disabled)).unwrap();
        m.pending.clear();
        set(&mut m, "Synaptics", InputOption::Events(SendEvents::Enabled)).unwrap();
        m.pending.clear();
        set(&mut m, "Synaptics", InputOption::Events(SendEvents::DisabledOnExternalMouse)).unwrap();
        assert_eq!(fallbacks(&m), vec![("event8".to_string(), InputOption::Events(SendEvents::Disabled))]);
        m.pending.clear();
        // Nothing changed for it: nothing queued.
        set(&mut m, "Synaptics", InputOption::Events(SendEvents::DisabledOnExternalMouse)).unwrap();
        assert_eq!(fallbacks(&m), vec![]);
    }

    #[test]
    fn a_class_device_that_cannot_take_the_new_value_gets_its_next_one() {
        let mut m = model();
        let mut other = touchpad("event7", "Elan");
        other.support.events = vec![SendEvents::Disabled];
        m.added(other);
        set(&mut m, "touchpad", InputOption::Events(SendEvents::Disabled)).unwrap();
        m.pending.clear();
        set(&mut m, "touchpad", InputOption::Events(SendEvents::DisabledOnExternalMouse)).unwrap();
        assert_eq!(queued(&m), vec![("event1".to_string(), InputOption::Events(SendEvents::DisabledOnExternalMouse))]);
        assert_eq!(fallbacks(&m), vec![("event7".to_string(), InputOption::Events(SendEvents::Enabled))]);
        let Some(Pending::Setting { skipped, .. }) = m.pending.first() else { panic!() };
        assert_eq!(skipped.len(), 1, "{skipped:?}");
        // A device with no default for the option keeps it, and says so.
        m.pending.clear();
        let mut bare = touchpad("event9", "Bare");
        bare.support.accel_profiles = vec![AccelProfile::Flat];
        bare.defaults.clear();
        m.added(bare);
        set(&mut m, "touchpad", InputOption::AccelProfile(AccelProfile::Flat)).unwrap();
        m.pending.clear();
        set(&mut m, "touchpad", InputOption::AccelProfile(AccelProfile::Adaptive)).unwrap();
        assert_eq!(fallbacks(&m), vec![]);
        let Some(Pending::Setting { skipped, .. }) = m.pending.first() else { panic!() };
        assert!(skipped.iter().any(|s| s.contains("'Bare' keeps its accel-profile setting")), "{skipped:?}");
    }

    #[test]
    fn a_class_setting_a_device_cannot_take_falls_through_to_its_other_class() {
        let mut m = InputModel::new((25, 600), XkbNames::default());
        // A keyboard with a pointing stick, one device.
        let mut combo = mouse("event4", "Combo");
        combo.classes = vec![DeviceClass::Keyboard, DeviceClass::Pointer];
        m.added(combo);
        set(&mut m, "keyboard", InputOption::Events(SendEvents::Disabled)).unwrap();
        m.added(mouse("event5", "Mouse"));
        m.pending.clear();
        // `pointer` wins over `keyboard`, but the combo cannot take it:
        // the keyboard value still applies to it, so nothing changes for it.
        set(&mut m, "pointer", InputOption::Events(SendEvents::DisabledOnExternalMouse)).unwrap_err();
        let mut ext = mouse("event6", "Ext");
        ext.support.events.push(SendEvents::DisabledOnExternalMouse);
        m.added(ext);
        set(&mut m, "pointer", InputOption::Events(SendEvents::DisabledOnExternalMouse)).unwrap();
        assert_eq!(queued(&m), vec![("event6".to_string(), InputOption::Events(SendEvents::DisabledOnExternalMouse))]);
        assert_eq!(fallbacks(&m), vec![], "neither the combo's nor the plain mouse's value changed");
        let d = m.devices.iter().find(|d| d.key == "event4").unwrap().clone();
        assert_eq!(m.effective(&d).get(&InputOptionKind::Events), Some(&InputOption::Events(SendEvents::Disabled)));
    }
}
