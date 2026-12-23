//! Reads and sets libinput device options (the `input` crate Smithay
//! re-exports) for `crate::input_config`, which decides what to set.

use bsp_ipc::command::{AccelProfile, ClickMethod, InputOption, InputOptionKind, ScrollMethod, SendEvents, TapButtonMap};
use smithay::reexports::input as li;
use smithay::reexports::input::{AsRaw, Device, DeviceCapability, DeviceConfigError};

use crate::input_config::{DeviceClass, DeviceInfo, Settings, Support};

/// The classes `dev` belongs to: a pointer with tap fingers
/// (`config_tap_finger_count() > 0`) is a touchpad, not a pointer.
pub fn classes(dev: &Device) -> Vec<DeviceClass> {
    let mut classes = Vec::new();
    if dev.has_capability(DeviceCapability::Keyboard) {
        classes.push(DeviceClass::Keyboard);
    }
    if dev.has_capability(DeviceCapability::Pointer) {
        classes.push(if dev.config_tap_finger_count() > 0 { DeviceClass::Touchpad } else { DeviceClass::Pointer });
    }
    if dev.has_capability(DeviceCapability::Touch) {
        classes.push(DeviceClass::Touch);
    }
    if dev.has_capability(DeviceCapability::TabletTool) || dev.has_capability(DeviceCapability::TabletPad) {
        classes.push(DeviceClass::Tablet);
    }
    classes
}

/// What `dev` can be set to, from libinput's `config_*_is_available`,
/// `config_*_methods`/`profiles`/`modes` and `config_tap_finger_count`.
fn support(dev: &Device) -> Support {
    use InputOptionKind as K;
    let tap = dev.config_tap_finger_count() > 0;
    let scroll_methods: Vec<ScrollMethod> = dev.config_scroll_methods().into_iter().filter_map(scroll_method_from).collect();
    let click_methods: Vec<ClickMethod> = dev.config_click_methods().into_iter().filter_map(click_method_from).collect();
    let accel_profiles: Vec<AccelProfile> = dev.config_accel_profiles().into_iter().filter_map(accel_profile_from).collect();
    let modes = dev.config_send_events_modes();
    let mut events = Vec::new();
    if modes.contains(li::SendEventsMode::DISABLED) {
        events.push(SendEvents::Disabled);
    }
    if modes.contains(li::SendEventsMode::DISABLED_ON_EXTERNAL_MOUSE) {
        events.push(SendEvents::DisabledOnExternalMouse);
    }
    let has = [
        (K::Accel, dev.config_accel_is_available()),
        (K::AccelProfile, !accel_profiles.is_empty()),
        (K::Tap, tap),
        (K::TapButtonMap, tap),
        (K::Drag, tap),
        (K::DragLock, tap),
        (K::NaturalScroll, dev.config_scroll_has_natural_scroll()),
        (K::Dwt, dev.config_dwt_is_available()),
        (K::ScrollMethod, !scroll_methods.is_empty()),
        (K::ScrollButton, scroll_methods.contains(&ScrollMethod::OnButtonDown)),
        (K::ClickMethod, !click_methods.is_empty()),
        (K::LeftHanded, dev.config_left_handed_is_available()),
        (K::MiddleEmulation, dev.config_middle_emulation_is_available()),
        (K::Events, true),
        // Ours, applied to axis events: anything that scrolls.
        (K::ScrollFactor, dev.has_capability(DeviceCapability::Pointer)),
    ];
    Support {
        kinds: has.into_iter().filter(|(_, ok)| *ok).map(|(k, _)| k).collect(),
        scroll_methods,
        click_methods,
        accel_profiles,
        events,
    }
}

/// `dev` as `crate::input_config` sees it. The key is `sysname()`, which
/// is what Smithay's `Device::id()` returns.
pub fn describe(dev: &Device) -> DeviceInfo {
    let support = support(dev);
    let current = current(dev, &support);
    let defaults = defaults(dev, &support);
    DeviceInfo {
        key: dev.sysname().to_string(),
        name: dev.name().to_string(),
        classes: classes(dev),
        support,
        current,
        defaults,
    }
}

/// libinput's defaults (`config_*_default_*`) for the options `support`
/// says `dev` has. `events` is `enabled`: the `input` crate has no safe
/// wrapper for `libinput_device_config_send_events_get_default_mode`, and
/// libinput's devices all default to `ENABLED`.
fn defaults(dev: &Device, support: &Support) -> Settings {
    use InputOptionKind as K;
    let mut s = Settings::new();
    for kind in &support.kinds {
        let value = match kind {
            K::Accel => Some(InputOption::Accel(dev.config_accel_default_speed())),
            K::AccelProfile => dev.config_accel_default_profile().and_then(accel_profile_from).map(InputOption::AccelProfile),
            K::Tap => Some(InputOption::Tap(dev.config_tap_default_enabled())),
            K::TapButtonMap => dev.config_tap_default_button_map().and_then(tap_button_map_from).map(InputOption::TapButtonMap),
            K::Drag => Some(InputOption::Drag(dev.config_tap_default_drag_enabled())),
            K::DragLock => Some(InputOption::DragLock(dev.config_tap_default_drag_lock_enabled() != li::DragLockState::Disabled)),
            K::NaturalScroll => Some(InputOption::NaturalScroll(dev.config_scroll_default_natural_scroll_enabled())),
            K::Dwt => Some(InputOption::Dwt(dev.config_dwt_default_enabled())),
            K::ScrollMethod => Some(InputOption::ScrollMethod(
                dev.config_scroll_default_method().and_then(scroll_method_from).unwrap_or(ScrollMethod::None),
            )),
            K::ScrollButton => Some(InputOption::ScrollButton(dev.config_scroll_default_button())),
            K::ClickMethod => Some(InputOption::ClickMethod(
                dev.config_click_default_method().and_then(click_method_from).unwrap_or(ClickMethod::None),
            )),
            K::LeftHanded => Some(InputOption::LeftHanded(dev.config_left_handed_default())),
            K::MiddleEmulation => Some(InputOption::MiddleEmulation(dev.config_middle_emulation_default_enabled())),
            K::Events => Some(InputOption::Events(SendEvents::Enabled)),
            K::ScrollFactor => None,
        };
        if let Some(value) = value {
            s.insert(*kind, value);
        }
    }
    s
}

/// `dev`'s current values of the options `support` says it has.
pub fn current(dev: &Device, support: &Support) -> Settings {
    use InputOptionKind as K;
    let mut s = Settings::new();
    for kind in &support.kinds {
        let value = match kind {
            K::Accel => Some(InputOption::Accel(dev.config_accel_speed())),
            K::AccelProfile => dev.config_accel_profile().and_then(accel_profile_from).map(InputOption::AccelProfile),
            K::Tap => Some(InputOption::Tap(dev.config_tap_enabled())),
            K::TapButtonMap => dev.config_tap_button_map().and_then(tap_button_map_from).map(InputOption::TapButtonMap),
            K::Drag => Some(InputOption::Drag(dev.config_tap_drag_enabled())),
            K::DragLock => Some(InputOption::DragLock(dev.config_tap_drag_lock_enabled())),
            K::NaturalScroll => Some(InputOption::NaturalScroll(dev.config_scroll_natural_scroll_enabled())),
            K::Dwt => Some(InputOption::Dwt(dev.config_dwt_enabled())),
            K::ScrollMethod => Some(InputOption::ScrollMethod(
                dev.config_scroll_method().and_then(scroll_method_from).unwrap_or(ScrollMethod::None),
            )),
            K::ScrollButton => Some(InputOption::ScrollButton(dev.config_scroll_button())),
            // `config_click_method()` is `None` for libinput's `NONE`.
            K::ClickMethod => Some(InputOption::ClickMethod(
                dev.config_click_method().and_then(click_method_from).unwrap_or(ClickMethod::None),
            )),
            K::LeftHanded => Some(InputOption::LeftHanded(dev.config_left_handed())),
            K::MiddleEmulation => Some(InputOption::MiddleEmulation(dev.config_middle_emulation_enabled())),
            K::Events => {
                let mode = dev.config_send_events_mode();
                Some(InputOption::Events(if mode.contains(li::SendEventsMode::DISABLED) {
                    SendEvents::Disabled
                } else if mode.contains(li::SendEventsMode::DISABLED_ON_EXTERNAL_MOUSE) {
                    SendEvents::DisabledOnExternalMouse
                } else {
                    SendEvents::Enabled
                }))
            }
            K::ScrollFactor => None,
        };
        if let Some(value) = value {
            s.insert(*kind, value);
        }
    }
    s
}

/// Sets one option on `dev` through its `config_*_set_*` call. A
/// libinput `ConfigStatus` failure comes back as the reply text;
/// `ScrollFactor` is not libinput's and does nothing here.
pub fn apply(dev: &mut Device, option: &InputOption) -> Result<(), String> {
    let result = match *option {
        InputOption::Accel(speed) => dev.config_accel_set_speed(speed),
        InputOption::AccelProfile(p) => dev.config_accel_set_profile(match p {
            AccelProfile::Flat => li::AccelProfile::Flat,
            AccelProfile::Adaptive => li::AccelProfile::Adaptive,
        }),
        InputOption::Tap(on) => dev.config_tap_set_enabled(on),
        InputOption::TapButtonMap(m) => dev.config_tap_set_button_map(match m {
            TapButtonMap::LeftRightMiddle => li::TapButtonMap::LeftRightMiddle,
            TapButtonMap::LeftMiddleRight => li::TapButtonMap::LeftMiddleRight,
        }),
        InputOption::Drag(on) => dev.config_tap_set_drag_enabled(on),
        InputOption::DragLock(on) => dev.config_tap_set_drag_lock_enabled(if on { li::DragLockState::EnabledTimeout } else { li::DragLockState::Disabled }),
        InputOption::NaturalScroll(on) => dev.config_scroll_set_natural_scroll_enabled(on),
        InputOption::Dwt(on) => dev.config_dwt_set_enabled(on),
        InputOption::ScrollMethod(m) => dev.config_scroll_set_method(match m {
            ScrollMethod::None => li::ScrollMethod::NoScroll,
            ScrollMethod::TwoFinger => li::ScrollMethod::TwoFinger,
            ScrollMethod::Edge => li::ScrollMethod::Edge,
            ScrollMethod::OnButtonDown => li::ScrollMethod::OnButtonDown,
        }),
        InputOption::ScrollButton(code) => dev.config_scroll_set_button(code),
        InputOption::ClickMethod(ClickMethod::ButtonAreas) => dev.config_click_set_method(li::ClickMethod::ButtonAreas),
        InputOption::ClickMethod(ClickMethod::Clickfinger) => dev.config_click_set_method(li::ClickMethod::Clickfinger),
        InputOption::ClickMethod(ClickMethod::None) => set_click_method_none(dev),
        InputOption::LeftHanded(on) => dev.config_left_handed_set(on),
        InputOption::MiddleEmulation(on) => dev.config_middle_emulation_set_enabled(on),
        InputOption::Events(e) => dev.config_send_events_set_mode(match e {
            SendEvents::Enabled => li::SendEventsMode::ENABLED,
            SendEvents::Disabled => li::SendEventsMode::DISABLED,
            SendEvents::DisabledOnExternalMouse => li::SendEventsMode::DISABLED_ON_EXTERNAL_MOUSE,
        }),
        InputOption::ScrollFactor(_) => Ok(()),
    };
    result.map_err(|err| {
        let why = match err {
            DeviceConfigError::Unsupported => "not supported by the device",
            DeviceConfigError::Invalid => "invalid value for the device",
        };
        format!(
            "input: '{}': {} {}: {why}.\n",
            dev.name(),
            option.kind().name(),
            option.value_string()
        )
    })
}

/// `libinput_device_config_click_set_method(LIBINPUT_CONFIG_CLICK_METHOD_NONE)`:
/// the `input` crate's `ClickMethod` has no `None` to pass.
fn set_click_method_none(dev: &mut Device) -> Result<(), DeviceConfigError> {
    // SAFETY: `dev` holds a reference on its `libinput_device`, so the
    // pointer from `as_raw_mut` is valid for this call; the call takes
    // no other pointers and keeps none.
    let status = unsafe {
        li::ffi::libinput_device_config_click_set_method(
            dev.as_raw_mut(),
            li::ffi::libinput_config_click_method_LIBINPUT_CONFIG_CLICK_METHOD_NONE,
        )
    };
    match status {
        li::ffi::libinput_config_status_LIBINPUT_CONFIG_STATUS_SUCCESS => Ok(()),
        li::ffi::libinput_config_status_LIBINPUT_CONFIG_STATUS_INVALID => Err(DeviceConfigError::Invalid),
        _ => Err(DeviceConfigError::Unsupported),
    }
}

fn scroll_method_from(m: li::ScrollMethod) -> Option<ScrollMethod> {
    match m {
        li::ScrollMethod::NoScroll => Some(ScrollMethod::None),
        li::ScrollMethod::TwoFinger => Some(ScrollMethod::TwoFinger),
        li::ScrollMethod::Edge => Some(ScrollMethod::Edge),
        li::ScrollMethod::OnButtonDown => Some(ScrollMethod::OnButtonDown),
        _ => None,
    }
}

fn tap_button_map_from(m: li::TapButtonMap) -> Option<TapButtonMap> {
    match m {
        li::TapButtonMap::LeftRightMiddle => Some(TapButtonMap::LeftRightMiddle),
        li::TapButtonMap::LeftMiddleRight => Some(TapButtonMap::LeftMiddleRight),
        _ => None,
    }
}

fn click_method_from(m: li::ClickMethod) -> Option<ClickMethod> {
    match m {
        li::ClickMethod::ButtonAreas => Some(ClickMethod::ButtonAreas),
        li::ClickMethod::Clickfinger => Some(ClickMethod::Clickfinger),
        _ => None,
    }
}

fn accel_profile_from(p: li::AccelProfile) -> Option<AccelProfile> {
    match p {
        li::AccelProfile::Flat => Some(AccelProfile::Flat),
        li::AccelProfile::Adaptive => Some(AccelProfile::Adaptive),
        _ => None,
    }
}
