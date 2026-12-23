//! Hiding the mouse cursor while typing and after pointer inactivity
//! (`bspc config cursor_hide_on_typing` / `cursor_hide_timeout`, bspwm-rs
//! extensions).
//!
//! [`CursorVisibility`] is the pure decision (events and times in, visible or
//! not out; no Smithay). The functions below it wire it to the seat: input
//! events feed it, one calloop timer (armed only while a timeout is pending,
//! never one per event) expires it, and a change of visibility reaches the
//! backend (`Backend::set_cursor_visible`) and the renderers
//! ([`cursor_to_draw`]) at once. Only drawing stops: pointer focus and the
//! image a client set are untouched.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use smithay::backend::input::{InputBackend, InputEvent};
use smithay::input::pointer::CursorImageStatus;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::calloop::RegistrationToken;

use crate::state::{Backend, State};

/// Why the cursor is hidden.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reason {
    Typing,
    Idle,
}

/// What pressed a pointer button: the physical devices (one source: the
/// seat cannot tell them apart either), or one `wlr-virtual-pointer-v1`
/// object, by the number it was given when created.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ButtonSource {
    /// libinput (or the winit window).
    Physical,
    /// One virtual pointer.
    Virtual(u64),
}

/// The pointer button codes held down now, and by which sources. The seat
/// (`PointerHandle`) keeps one set of pressed codes for every source
/// together, so a code is held while any source holds it, and a source
/// that goes away may release on the seat only the codes no other source
/// still holds.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HeldButtons {
    by_code: BTreeMap<u32, BTreeSet<ButtonSource>>,
}

impl HeldButtons {
    /// `source` pressed (`true`) or released `code`. A repeated press is
    /// one hold, and a release removes the code from that source whether
    /// or not it was held, so a lost release cannot leave it stuck.
    ///
    /// Returns whether the seat is to see the event: a press when no
    /// other source holds the code, a release when no source holds it any
    /// more. So one source letting go does not end a drag another source
    /// still holds, and the seat never gets a second release. A press by
    /// a source that already holds the code is passed on too (its release
    /// was lost), so a lost release cannot block the button for good.
    pub fn set(&mut self, source: ButtonSource, code: u32, pressed: bool) -> bool {
        if pressed {
            let sources = self.by_code.entry(code).or_default();
            let others = sources.iter().any(|s| *s != source);
            sources.insert(source);
            !others
        } else if let Some(sources) = self.by_code.get_mut(&code) {
            let held = sources.remove(&source);
            if sources.is_empty() {
                self.by_code.remove(&code);
                held
            } else {
                false
            }
        } else {
            false
        }
    }

    /// Whether any source holds `code`.
    #[cfg(test)]
    pub fn is_held(&self, code: u32) -> bool {
        self.by_code.contains_key(&code)
    }

    /// Whether any button is held at all.
    pub fn any(&self) -> bool {
        !self.by_code.is_empty()
    }

    /// `source` is gone: forgets what it held. Returns `(held, release)`:
    /// whether it held anything, and the codes no other source holds,
    /// which are to be released on the seat.
    pub fn remove_source(&mut self, source: ButtonSource) -> (bool, Vec<u32>) {
        let mut held = false;
        let mut release = Vec::new();
        self.by_code.retain(|code, sources| {
            if sources.remove(&source) {
                held = true;
                if sources.is_empty() {
                    release.push(*code);
                }
            }
            !sources.is_empty()
        });
        (held, release)
    }
}

/// Whether the cursor is shown, from key and pointer events and the time
/// (milliseconds on any monotonic clock).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CursorVisibility {
    hide_on_typing: bool,
    /// `0` = never.
    timeout_ms: u64,
    hidden: Option<Reason>,
    last_activity_ms: u64,
    /// The buttons held down now, by source.
    buttons: HeldButtons,
}

impl CursorVisibility {
    /// Whether the cursor is to be drawn.
    pub fn visible(&self) -> bool {
        self.hidden.is_none()
    }

    /// The settings in force: hide on typing, timeout in milliseconds.
    pub fn config(&self) -> (bool, u64) {
        (self.hide_on_typing, self.timeout_ms)
    }

    /// Applies the settings. A hiding the settings no longer ask for is
    /// undone. Returns whether the visibility changed.
    pub fn configure(&mut self, hide_on_typing: bool, timeout_ms: u64) -> bool {
        self.hide_on_typing = hide_on_typing;
        self.timeout_ms = timeout_ms;
        let undo = match self.hidden {
            Some(Reason::Typing) => !hide_on_typing,
            Some(Reason::Idle) => timeout_ms == 0,
            None => false,
        };
        if undo {
            self.hidden = None;
        }
        undo
    }

    /// Pointer motion, an axis, a gesture, a tablet tool or any other pointer
    /// activity: shows the cursor and restarts the timeout. Returns whether
    /// the visibility changed.
    pub fn pointer_activity(&mut self, now: u64) -> bool {
        self.last_activity_ms = now;
        self.hidden.take().is_some()
    }

    /// `source` pressed or released the pointer button `code` (activity,
    /// and held buttons keep the cursor shown; see [`HeldButtons::set`]).
    /// Returns whether the visibility changed, and whether the seat is to
    /// see the event ([`HeldButtons::set`]).
    pub fn button(&mut self, now: u64, source: ButtonSource, code: u32, pressed: bool) -> (bool, bool) {
        let forward = self.buttons.set(source, code, pressed);
        (self.pointer_activity(now), forward)
    }

    /// `source` went away ([`HeldButtons::remove_source`]); counts as
    /// pointer activity if it held a button. Returns the codes to release
    /// on the seat and whether the visibility changed.
    pub fn source_gone(&mut self, now: u64, source: ButtonSource) -> (Vec<u32>, bool) {
        let (held, release) = self.buttons.remove_source(source);
        let changed = held && self.pointer_activity(now);
        (release, changed)
    }

    /// A key that is not a bare modifier went down. `inhibited`: a pointer
    /// grab (window drag, drag and drop) is active. Returns whether the
    /// visibility changed.
    pub fn key_press(&mut self, inhibited: bool) -> bool {
        if !self.hide_on_typing || inhibited || self.buttons.any() || self.hidden.is_some() {
            return false;
        }
        self.hidden = Some(Reason::Typing);
        true
    }

    /// Hides the cursor if the timeout has run out. While a grab or a button
    /// keeps it shown the wait starts over. Returns whether the visibility
    /// changed.
    pub fn expire(&mut self, now: u64, inhibited: bool) -> bool {
        if self.timeout_ms == 0 || self.hidden.is_some() || now.saturating_sub(self.last_activity_ms) < self.timeout_ms {
            return false;
        }
        if inhibited || self.buttons.any() {
            self.last_activity_ms = now;
            return false;
        }
        self.hidden = Some(Reason::Idle);
        true
    }

    /// Milliseconds until [`Self::expire`] should be asked again, or `None`
    /// when no timer is needed (no timeout, or already hidden).
    pub fn deadline(&self, now: u64) -> Option<u64> {
        if self.timeout_ms == 0 || self.hidden.is_some() {
            return None;
        }
        Some((self.last_activity_ms.saturating_add(self.timeout_ms)).saturating_sub(now).max(1))
    }
}

/// Whether a keysym is a bare modifier (Shift, Control, Caps/Num Lock, Alt,
/// Meta, Super, Hyper, Mode_switch, ISO level shifts).
pub fn is_modifier_keysym(raw: u32) -> bool {
    matches!(raw, 0xffe1..=0xffee | 0xff7e | 0xff7f | 0xfe01..=0xfe13)
}

/// The cursor-drawing state kept on [`State`].
#[derive(Default)]
pub struct CursorHide {
    pub vis: CursorVisibility,
    timer: Option<RegistrationToken>,
}

fn now_ms<Bd: Backend + 'static>(state: &State<Bd>) -> u64 {
    u64::try_from(state.start_time.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// What the renderers (the DRM frame, screen captures) should draw as the
/// cursor: its image, or nothing while hidden.
pub fn cursor_to_draw<'a>(hide: &CursorHide, status: &'a CursorImageStatus) -> Option<&'a CursorImageStatus> {
    hide.vis.visible().then_some(status)
}

/// A visibility change reaches the backend and a new frame is queued.
fn apply<Bd: Backend + 'static>(state: &mut State<Bd>, changed: bool) {
    if changed {
        let visible = state.cursor_hide.vis.visible();
        state.backend_data.set_cursor_visible(visible);
        state.backend_data.queue_redraw();
    }
}

/// Arms the one timer if a timeout is pending and none is armed.
fn ensure_timer<Bd: Backend + 'static>(state: &mut State<Bd>) {
    if state.cursor_hide.timer.is_some() {
        return;
    }
    let Some(ms) = state.cursor_hide.vis.deadline(now_ms(state)) else {
        return;
    };
    match state.handle.insert_source(Timer::from_duration(Duration::from_millis(ms)), |_, _, state: &mut State<Bd>| timer_fired(state)) {
        Ok(token) => state.cursor_hide.timer = Some(token),
        Err(err) => tracing::warn!("cursor hide timer: {err}"),
    }
}

fn cancel_timer<Bd: Backend + 'static>(state: &mut State<Bd>) {
    if let Some(token) = state.cursor_hide.timer.take() {
        state.handle.remove(token);
    }
}

fn timer_fired<Bd: Backend + 'static>(state: &mut State<Bd>) -> TimeoutAction {
    let now = now_ms(state);
    let inhibited = state.pointer.is_grabbed();
    let changed = state.cursor_hide.vis.expire(now, inhibited);
    apply(state, changed);
    match state.cursor_hide.vis.deadline(now) {
        Some(ms) => TimeoutAction::ToDuration(Duration::from_millis(ms)),
        None => {
            state.cursor_hide.timer = None;
            TimeoutAction::Drop
        }
    }
}

/// Pointer activity from any source: shows the cursor and keeps the timeout going.
pub(crate) fn pointer_activity<Bd: Backend + 'static>(state: &mut State<Bd>) {
    let now = now_ms(state);
    let changed = state.cursor_hide.vis.pointer_activity(now);
    apply(state, changed);
    ensure_timer(state);
}

/// A pointer button of `source` changed state. Returns whether the seat
/// is to see the event (`HeldButtons::set`); the caller delivers it only
/// then.
#[must_use]
pub(crate) fn button<Bd: Backend + 'static>(state: &mut State<Bd>, source: ButtonSource, code: u32, pressed: bool) -> bool {
    let now = now_ms(state);
    let (changed, forward) = state.cursor_hide.vis.button(now, source, code, pressed);
    apply(state, changed);
    ensure_timer(state);
    forward
}

/// A button source (a virtual pointer) went away: forgets its buttons and
/// returns the codes no other source still holds, for the caller to
/// release on the seat.
pub(crate) fn source_gone<Bd: Backend + 'static>(state: &mut State<Bd>, source: ButtonSource) -> Vec<u32> {
    let now = now_ms(state);
    let (release, changed) = state.cursor_hide.vis.source_gone(now, source);
    apply(state, changed);
    ensure_timer(state);
    release
}

/// A key went down; `typed` is false for a bare modifier, which leaves the
/// cursor alone. Call outside the keyboard's own callback.
pub(crate) fn key_pressed<Bd: Backend + 'static>(state: &mut State<Bd>, typed: bool) {
    if !typed {
        return;
    }
    let inhibited = state.pointer.is_grabbed();
    let changed = state.cursor_hide.vis.key_press(inhibited);
    apply(state, changed);
}

/// Feeds a pointer-type input event (not keyboard) to the visibility.
/// Buttons are not handled here: `crate::input::on_pointer_button` calls
/// [`button`], whose answer decides whether the seat sees the event.
pub(crate) fn on_input_event<B: InputBackend, Bd: Backend + 'static>(state: &mut State<Bd>, event: &InputEvent<B>) {
    match event {
        InputEvent::PointerMotion { .. }
        | InputEvent::PointerMotionAbsolute { .. }
        | InputEvent::PointerAxis { .. }
        | InputEvent::GestureSwipeBegin { .. }
        | InputEvent::GestureSwipeUpdate { .. }
        | InputEvent::GestureSwipeEnd { .. }
        | InputEvent::GesturePinchBegin { .. }
        | InputEvent::GesturePinchUpdate { .. }
        | InputEvent::GesturePinchEnd { .. }
        | InputEvent::GestureHoldBegin { .. }
        | InputEvent::GestureHoldEnd { .. }
        | InputEvent::TabletToolAxis { .. }
        | InputEvent::TabletToolProximity { .. }
        | InputEvent::TabletToolTip { .. }
        | InputEvent::TabletToolButton { .. } => pointer_activity(state),
        _ => {}
    }
}

/// Re-reads `cursor_hide_on_typing` and `cursor_hide_timeout` after a
/// command: takes effect at once (cheap when nothing changed).
pub(crate) fn settings_changed<Bd: Backend + 'static>(state: &mut State<Bd>) {
    let want = (state.wm.settings.cursor_hide_on_typing, u64::from(state.wm.settings.cursor_hide_timeout));
    if state.cursor_hide.vis.config() == want {
        return;
    }
    let timeout_changed = state.cursor_hide.vis.config().1 != want.1;
    let now = now_ms(state);
    let mut changed = state.cursor_hide.vis.configure(want.0, want.1);
    if timeout_changed {
        // A shorter timeout must not wait for the old deadline; zero cancels.
        cancel_timer(state);
    }
    let inhibited = state.pointer.is_grabbed();
    changed |= state.cursor_hide.vis.expire(now, inhibited);
    apply(state, changed);
    ensure_timer(state);
}

#[cfg(test)]
mod tests {
    use super::*;

    const P: ButtonSource = ButtonSource::Physical;

    fn typing() -> CursorVisibility {
        let mut v = CursorVisibility::default();
        v.configure(true, 0);
        v
    }

    fn timed(ms: u64) -> CursorVisibility {
        let mut v = CursorVisibility::default();
        v.configure(false, ms);
        v
    }

    #[test]
    fn everything_off_never_hides() {
        let mut v = CursorVisibility::default();
        assert!(!v.key_press(false));
        assert!(!v.expire(1_000_000, false));
        assert!(v.visible());
        assert_eq!(v.deadline(5), None);
    }

    #[test]
    fn a_typed_key_hides_and_pointer_activity_shows() {
        let mut v = typing();
        assert!(v.key_press(false));
        assert!(!v.visible());
        assert!(!v.key_press(false), "already hidden: no change");
        assert!(v.pointer_activity(10));
        assert!(v.visible());
        assert!(!v.pointer_activity(11), "already shown: no change");
    }

    #[test]
    fn typing_does_not_hide_during_a_grab_or_with_a_button_held() {
        let mut v = typing();
        assert!(!v.key_press(true));
        v.button(0, P, 272, true);
        assert!(!v.key_press(false));
        v.button(1, P, 272, false);
        assert!(v.key_press(false));
    }

    #[test]
    fn a_button_shows_the_cursor() {
        let mut v = typing();
        v.key_press(false);
        assert!(v.button(5, P, 272, true).0);
        assert!(v.visible());
    }

    #[test]
    fn the_timeout_hides_after_inactivity() {
        let mut v = timed(1000);
        assert_eq!(v.deadline(0), Some(1000));
        assert!(!v.expire(999, false));
        assert!(v.expire(1000, false));
        assert!(!v.visible());
        assert_eq!(v.deadline(1000), None);
        assert!(v.pointer_activity(1500));
        assert_eq!(v.deadline(1500), Some(1000));
    }

    #[test]
    fn activity_restarts_the_timeout() {
        let mut v = timed(1000);
        v.pointer_activity(900);
        assert!(!v.expire(1000, false));
        assert_eq!(v.deadline(1000), Some(900));
        assert!(v.expire(1900, false));
    }

    #[test]
    fn a_grab_or_held_button_postpones_the_timeout() {
        let mut v = timed(1000);
        assert!(!v.expire(1000, true));
        assert_eq!(v.deadline(1000), Some(1000));
        v.button(1500, P, 272, true);
        assert!(!v.expire(2600, false), "button held");
        v.button(2700, P, 272, false);
        assert!(v.expire(3700, false));
    }

    #[test]
    fn typing_hiding_does_not_touch_the_timeout_clock() {
        let mut v = CursorVisibility::default();
        v.configure(true, 1000);
        v.pointer_activity(100);
        assert!(v.key_press(false));
        assert_eq!(v.deadline(500), None);
        assert!(v.pointer_activity(600));
        assert_eq!(v.deadline(600), Some(1000));
    }

    #[test]
    fn turning_a_setting_off_undoes_its_hiding() {
        let mut v = typing();
        v.key_press(false);
        assert!(v.configure(false, 0));
        assert!(v.visible());

        let mut v = timed(10);
        v.expire(20, false);
        assert!(!v.visible());
        assert!(!v.configure(false, 5), "a new nonzero timeout keeps it hidden");
        assert!(v.configure(false, 0));
        assert!(v.visible());
    }

    #[test]
    fn a_shorter_timeout_applies_to_the_elapsed_time() {
        let mut v = timed(10_000);
        v.pointer_activity(0);
        v.configure(false, 100);
        assert!(v.expire(150, false));
    }

    #[test]
    fn a_release_without_a_press_holds_nothing() {
        let mut v = typing();
        v.button(0, P, 272, false);
        v.button(0, P, 272, false);
        assert!(v.key_press(false));
    }

    #[test]
    fn a_repeated_press_of_a_held_code_is_one_hold() {
        let mut v = typing();
        v.button(0, P, 272, true);
        v.button(1, P, 272, true);
        v.button(2, P, 272, false);
        assert!(v.key_press(false), "one release frees the code");
    }

    #[test]
    fn a_lost_release_is_cleared_by_the_next_one_and_other_codes_still_hold() {
        let mut v = typing();
        v.button(0, P, 272, true);
        v.button(1, P, 273, true);
        v.button(2, P, 272, false);
        assert!(!v.key_press(false), "273 is still down");
        v.button(3, P, 273, false);
        assert!(v.key_press(false));
    }

    #[test]
    fn bare_modifiers_are_recognised() {
        assert!(is_modifier_keysym(0xffe1)); // Shift_L
        assert!(is_modifier_keysym(0xffe3)); // Control_L
        assert!(is_modifier_keysym(0xffe9)); // Alt_L
        assert!(is_modifier_keysym(0xffeb)); // Super_L
        assert!(is_modifier_keysym(0xffe5)); // Caps_Lock
        assert!(is_modifier_keysym(0xff7f)); // Num_Lock
        assert!(is_modifier_keysym(0xfe03)); // ISO_Level3_Shift
        assert!(!is_modifier_keysym(0x61)); // a
        assert!(!is_modifier_keysym(0xff0d)); // Return
        assert!(!is_modifier_keysym(0xffbe)); // F1
    }

    #[test]
    fn the_seat_sees_a_button_only_when_it_starts_or_stops_being_held() {
        let (v, p) = (ButtonSource::Virtual(1), ButtonSource::Physical);
        let mut b = HeldButtons::default();
        assert!(b.set(p, 272, true), "first press");
        assert!(!b.set(v, 272, true), "already held by the mouse");
        assert!(!b.set(v, 272, false), "the mouse still holds it: no release, the drag goes on");
        assert!(b.set(p, 272, false), "last holder let go");
        assert!(!b.set(p, 272, false), "never a second release");
        assert!(!b.set(v, 273, false), "a release with no press");
        // A lost release does not block the button: the same source's next
        // press is passed on.
        assert!(b.set(p, 274, true));
        assert!(b.set(p, 274, true));
        assert!(b.set(p, 274, false));
    }

    #[test]
    fn a_code_is_held_while_any_source_holds_it() {
        let mut b = HeldButtons::default();
        let v1 = ButtonSource::Virtual(1);
        let v2 = ButtonSource::Virtual(2);
        b.set(P, 272, true);
        b.set(v1, 272, true);
        b.set(v1, 273, true);
        b.set(v2, 274, true);
        // A physical drag on 272 survives the virtual pointer going away;
        // 273, held by it alone, is released.
        assert_eq!(b.remove_source(v1), (true, vec![273]));
        assert!(b.is_held(272));
        assert!(!b.is_held(273));
        assert_eq!(b.remove_source(v1), (false, vec![]), "already gone");
        // A release removes only that source's hold.
        b.set(v2, 272, true);
        b.set(P, 272, false);
        assert!(b.is_held(272), "v2 still holds it");
        b.set(v2, 272, false);
        assert!(!b.is_held(272));
        assert_eq!(b.remove_source(v2), (true, vec![274]));
        assert!(!b.any());
    }

    #[test]
    fn typing_hides_only_once_every_source_let_go() {
        let mut v = typing();
        let virt = ButtonSource::Virtual(7);
        v.button(0, P, 272, true);
        v.button(0, virt, 272, true);
        v.button(1, P, 272, false);
        assert!(!v.key_press(false), "the virtual pointer still holds 272");
        let (release, _) = v.source_gone(2, virt);
        assert_eq!(release, vec![272]);
        assert!(v.key_press(false));
        // A source that held nothing is no activity.
        assert_eq!(v.source_gone(3, virt), (vec![], false));
        assert!(!v.visible());
    }
}
