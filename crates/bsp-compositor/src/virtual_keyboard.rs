//! `zwp_virtual_keyboard_v1`: programs that type (`wtype`, on-screen
//! keyboards, input methods sending back the keys they do not use).
//!
//! What a virtual keyboard types goes straight to the focused client: it
//! never runs an sxhkdrc binding, and it passes an input method's keyboard
//! grab, or a key the input method sends back would reach it again, for ever.
//!
//! A virtual keyboard brings its own keymap and its keycodes mean nothing in
//! another one, so the seat switches to it when the keyboard is used. The
//! seat's own keymap, with the modifiers held, the locks and the layout, comes
//! back with the next key of a real keyboard ([`restore_seat_keymap`]), before
//! that key is looked at: a client must not see the keymap change between the
//! last typed key and the moment it looks that key up (X11 clients do so late).
//! The modifiers alone come back as soon as the virtual keyboard is gone.
//! What needs the seat's own modifiers or keymap in between (a pointer button,
//! an sxhkdrc reload) asks [`seat_modifiers`] and [`seat_hyper_meta`].

use bsp_hotkeys::binding::Modifier;
use smithay::backend::input::{InputEvent, KeyboardKeyEvent};
use smithay::input::keyboard::{KeyboardHandle, KeymapFile, ModifiersState};
use smithay::utils::SERIAL_COUNTER;
use smithay::wayland::virtual_keyboard::{
    VirtualKeyboardBackend, VirtualKeyboardDevice, VirtualKeyboardHandler, VirtualKeyboardSpecialEvent,
};

use crate::state::{Backend, State};

/// Raw xkb masks as the `modifiers` request carries them: depressed, latched,
/// locked and the layout group.
type Masks = (u32, u32, u32, u32);

/// Per-protocol state.
#[derive(Default)]
pub struct VirtualKeyboards {
    /// Every virtual keyboard and the modifiers it last set.
    devices: Vec<(VirtualKeyboardDevice, Masks)>,
    /// The one whose keymap and modifiers the seat has now, if any.
    active: Option<VirtualKeyboardDevice>,
    /// The seat's own, while a virtual keyboard's keymap is in use.
    seat: Option<SeatKeyboard>,
}

/// What the seat's keyboard had when a virtual keyboard took over.
struct SeatKeyboard {
    keymap: KeymapFile,
    mods: ModifiersState,
    /// What `Hyper` and `Meta` are in `keymap` ([`seat_hyper_meta`]).
    hyper_meta: (Option<Modifier>, Option<Modifier>),
}

impl VirtualKeyboards {
    /// Whether the seat has a virtual keyboard's keymap now.
    pub fn is_active(&self) -> bool {
        self.seat.is_some()
    }

    fn masks(&self, device: &VirtualKeyboardDevice) -> Masks {
        self.devices.iter().find(|(d, _)| d == device).map_or((0, 0, 0, 0), |(_, m)| *m)
    }
}

impl<Bd: Backend + 'static> VirtualKeyboardHandler for State<Bd> {
    fn process_virtual_keyboard_event(&mut self, event: InputEvent<VirtualKeyboardBackend>) {
        match event {
            InputEvent::DeviceAdded { device } => self.protocols.virtual_keyboards.devices.push((device, (0, 0, 0, 0))),
            InputEvent::DeviceRemoved { device } => {
                let keyboards = &mut self.protocols.virtual_keyboards;
                keyboards.devices.retain(|(d, _)| *d != device);
                // Its keymap stays until a real key is pressed (see the module), but
                // not the modifiers it may have died with: the focused client would
                // take every click for a Ctrl+click until then.
                if keyboards.active.as_ref() == Some(&device) {
                    keyboards.active = None;
                }
                if keyboards.active.is_some() {
                    return;
                }
                let Some(mods) = keyboards.seat.as_ref().map(|seat| seat.mods.serialized) else { return };
                let Some(keyboard) = self.seat.get_keyboard() else { return };
                // The eight real modifiers are the same in every keymap.
                let real = |mask: u32| mask & 0xff;
                set_masks(self, &keyboard, (real(mods.depressed), real(mods.latched), real(mods.locked), mods.layout_effective));
            }
            // Taken up with its next key.
            InputEvent::Special(VirtualKeyboardSpecialEvent::KeymapChanged { device }) => {
                let keyboards = &mut self.protocols.virtual_keyboards;
                if keyboards.active.as_ref() == Some(&device) {
                    keyboards.active = None;
                }
            }
            InputEvent::Special(VirtualKeyboardSpecialEvent::Modifiers { device, mods_depressed, mods_latched, mods_locked, group }) => {
                let masks = (mods_depressed, mods_latched, mods_locked, group);
                if let Some((_, m)) = self.protocols.virtual_keyboards.devices.iter_mut().find(|(d, _)| *d == device) {
                    *m = masks;
                }
                let Some(keyboard) = self.seat.get_keyboard() else { return };
                if !activate(self, &keyboard, &device) {
                    type_with_masks(self, &keyboard, masks);
                }
            }
            InputEvent::Keyboard { event } => {
                let Some(keyboard) = self.seat.get_keyboard() else { return };
                activate(self, &keyboard, &smithay::backend::input::Event::device(&event));
                let (code, key_state, time) = (event.key_code(), event.state(), smithay::backend::input::Event::time(&event));
                keyboard.input_forward_bypassing_grab(self, code, key_state, SERIAL_COUNTER.next_serial(), time, false);
            }
            _ => {}
        }
    }
}

/// Gives the seat `device`'s keymap and modifiers, keeping the seat's own for
/// [`restore_seat_keymap`]. `false` if the seat had them already.
fn activate<Bd: Backend + 'static>(state: &mut State<Bd>, keyboard: &KeyboardHandle<State<Bd>>, device: &VirtualKeyboardDevice) -> bool {
    if state.protocols.virtual_keyboards.active.as_ref() == Some(device) {
        return false;
    }
    if state.protocols.virtual_keyboards.seat.is_none() {
        let hyper_meta = hyper_meta(state, keyboard);
        let seat = SeatKeyboard { keymap: keyboard.keymap_file(), mods: keyboard.modifier_state(), hyper_meta };
        state.protocols.virtual_keyboards.seat = Some(seat);
    }
    let keyboards = &mut state.protocols.virtual_keyboards;
    let seat = keyboards.seat.as_ref().map_or_else(|| keyboard.keymap_file(), |s| s.keymap.clone());
    keyboards.active = Some(device.clone());
    let masks = keyboards.masks(device);
    // No keymap of its own: its keycodes are the seat's.
    let keymap = device.keymap().unwrap_or(seat);
    if keymap.id() != keyboard.keymap_file().id() {
        if let Err(err) = keyboard.set_keymap_from_keymap_file(state, keymap) {
            tracing::warn!("cannot use a virtual keyboard's keymap: {err}");
        }
    }
    type_with_masks(state, keyboard, masks);
    true
}

/// [`set_masks`] for a virtual keyboard: the focused client is told its
/// modifiers even if the seat had them already. An input method that grabs the
/// keyboard and sends a real Shift back asks for just that, and until then the
/// client has not heard of the Shift: the grab got it.
fn type_with_masks<Bd: Backend + 'static>(state: &mut State<Bd>, keyboard: &KeyboardHandle<State<Bd>>, masks: Masks) {
    let before = keyboard.modifier_state();
    set_masks(state, keyboard, masks);
    // A change is announced by Smithay.
    if keyboard.modifier_state() == before {
        keyboard.advertise_modifier_state(state);
    }
}

fn set_masks<Bd: Backend + 'static>(state: &mut State<Bd>, keyboard: &KeyboardHandle<State<Bd>>, (depressed, latched, locked, group): Masks) {
    keyboard.with_xkb_state(state, |mut xkb| xkb.set_modifier_mask(depressed, latched, locked, group));
}

/// Gives the seat its own keymap, held modifiers, locks and layout back after a
/// virtual keyboard was used. Called before each key of a real keyboard is
/// handled, and before the seat's keymap is changed.
pub fn restore_seat_keymap<Bd: Backend + 'static>(state: &mut State<Bd>) {
    let keyboards = &mut state.protocols.virtual_keyboards;
    keyboards.active = None;
    let Some(SeatKeyboard { keymap, mods, .. }) = keyboards.seat.take() else {
        return;
    };
    let mods = mods.serialized;
    let Some(keyboard) = state.seat.get_keyboard() else {
        return;
    };
    if keymap.id() != keyboard.keymap_file().id() {
        // Smithay presses the keys that are held again in the new xkb state, so
        // their release is still understood.
        if let Err(err) = keyboard.set_keymap_from_keymap_file(state, keymap) {
            tracing::warn!("cannot go back to the seat's keymap: {err}");
        }
    }
    set_masks(state, &keyboard, (mods.depressed, mods.latched, mods.locked, mods.layout_effective));
}

/// The modifiers held and locked on the seat's own keyboard: not those of a
/// virtual keyboard that typed since the last real key. What pointer buttons,
/// the wheel and gestures are matched with.
pub fn seat_modifiers<Bd: Backend + 'static>(state: &State<Bd>) -> Option<ModifiersState> {
    match &state.protocols.virtual_keyboards.seat {
        Some(seat) => Some(seat.mods),
        None => state.seat.get_keyboard().map(|k| k.modifier_state()),
    }
}

/// The real modifiers behind `Hyper` and `Meta` in the seat's own keymap
/// (`crate::hotkeys::real_bit_for`), also while a virtual keyboard's keymap,
/// which may define neither, is in use.
pub fn seat_hyper_meta<Bd: Backend + 'static>(state: &mut State<Bd>) -> (Option<Modifier>, Option<Modifier>) {
    if let Some(seat) = &state.protocols.virtual_keyboards.seat {
        return seat.hyper_meta;
    }
    match state.seat.get_keyboard() {
        Some(keyboard) => hyper_meta(state, &keyboard),
        None => (None, None),
    }
}

/// [`seat_hyper_meta`] of the keymap `keyboard` has now.
fn hyper_meta<Bd: Backend + 'static>(state: &mut State<Bd>, keyboard: &KeyboardHandle<State<Bd>>) -> (Option<Modifier>, Option<Modifier>) {
    keyboard.with_xkb_state(state, |ctx| {
        (crate::hotkeys::real_bit_for(ctx.xkb(), "Hyper"), crate::hotkeys::real_bit_for(ctx.xkb(), "Meta"))
    })
}
