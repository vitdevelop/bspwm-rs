//! Where a key or button event goes once the hotkey matcher has seen it:
//! to the focused client, or nowhere. Plus the input-number mapping the
//! compositor needs to feed pointer buttons and wheel notches to the
//! matcher as sxhkd's `buttonN`.
//!
//! sxhkd never decides this itself: X11 does, through the passive grabs
//! sxhkd registers (`src/grab.c` `grab_key_button_checked()`:
//! `xcb_grab_key(..., XCB_GRAB_MODE_SYNC)` / `xcb_grab_button(...,
//! XCB_GRAB_MODE_SYNC, ...)`) and the `xcb_allow_events()` it answers each
//! event with (`src/sxhkd.c` `key_button_event()`: `REPLAY_*` for a `~`
//! chord, `SYNC_*` otherwise). A passive grab activates on a press and
//! lasts until the release, so a client sees both halves of a key press or
//! neither. On Wayland the compositor forwards or withholds each event
//! itself, so this module states that rule explicitly:
//!
//! - A press is withheld when the matcher used it (a chain started,
//!   advanced or fired) without `~`, or when a release (`@`) chord could
//!   fire on its release ([`press_route`]).
//! - A release goes where its press went ([`Pairing`]), whatever happened
//!   in between (a reload, a session lock, a keymap change, an aborted
//!   chain), and is fed to the matcher only when its press was withheld
//!   ([`release_feeds`]): as on X11, where the grab that took the press
//!   is the only thing that delivers the release to sxhkd.
//! - A modifier key (`Super_L`, `Shift_L`, ...) is the exception: both of
//!   its halves always go to the client, its press is fed to the matcher,
//!   and its release is fed when an ordinary key's would be
//!   ([`Pairing::press_modifier`]). On X11 the server's modifier state
//!   reaches every client in the state field of its later events, whatever
//!   sxhkd grabbed; on Wayland a client learns it only from
//!   `wl_keyboard.modifiers`, which goes out with a forwarded key event, so
//!   withholding a modifier key would leave the client with the wrong
//!   modifiers.

use std::collections::HashMap;

use crate::matcher::{Fed, Outcome};

/// Where one key or button event goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    /// To the focused client, as if there were no hotkeys.
    Forward,
    /// Nowhere: the hotkey engine took it.
    Swallow,
}

/// Decides where a press goes, from what feeding it to the matcher did
/// (`None`: it was not fed at all, e.g. a key with no symbol) and whether
/// a release chord could fire on its release
/// ([`crate::matcher::Matcher::release_could_fire`], asked after the feed).
///
/// - A started, advanced or fired chain withholds the press, unless a `~`
///   chord matched it: sxhkd's `XCB_ALLOW_REPLAY_KEYBOARD/POINTER` then
///   hands the press to the client, and with it the rest of the grab, so
///   the release goes to the client too (and a release chord on the same
///   key does not fire — the same as here, since a forwarded press's
///   release is not fed to the matcher).
/// - A press nothing matched is withheld when a release chord could fire
///   on it: sxhkd grabbed the key for that chord, so the client never saw
///   the press, and must not see it here either, or it would be left with
///   a key held down that is never released (and auto-repeating).
/// - Anything else is forwarded.
#[must_use]
pub fn press_route(fed: Option<Fed>, release_bound: bool) -> Route {
    match fed {
        Some(Fed { outcome: Outcome::Continue | Outcome::Fire { .. }, replay: true }) => Route::Forward,
        Some(Fed { outcome: Outcome::Continue | Outcome::Fire { .. }, replay: false }) => Route::Swallow,
        Some(Fed { outcome: Outcome::Pass, .. }) | None if release_bound => Route::Swallow,
        _ => Route::Forward,
    }
}

/// Whether a release is fed to the matcher, given where its press went
/// (`None`: no press was seen, e.g. a key already held when the compositor
/// started). A forwarded press's release is not: on X11 the client's own
/// delivery, not sxhkd's grab, receives it. An unknown press's release is,
/// as before this rule existed.
#[must_use]
pub fn release_feeds(press: Option<Route>) -> bool {
    !matches!(press, Some(Route::Forward))
}

/// Decides where a release goes: where its press went, when that is known.
/// Otherwise from what feeding it did (`None`: not fed): withheld when the
/// matcher used it without `~`.
///
/// A `~` release chord (`~@a`) fires its command but does not forward the
/// release when the press was withheld: the client would get a release
/// without a press. sxhkd's `XCB_ALLOW_REPLAY_KEYBOARD` on that release
/// cannot give the client the press either (it went to sxhkd when the grab
/// activated), so at most the client gets a lone release there.
#[must_use]
pub fn release_route(press: Option<Route>, fed: Option<Fed>) -> Route {
    if let Some(route) = press {
        return route;
    }
    match fed {
        Some(Fed { outcome: Outcome::Continue | Outcome::Fire { .. }, replay: false }) => Route::Swallow,
        _ => Route::Forward,
    }
}

/// Remembers where each held key or button's press went, so its release
/// follows it ([`release_route`]), and whether that release is fed to the
/// matcher. Keyed by the raw code (an xkb keycode, an evdev button code); it
/// lives as long as the seat, across reloads.
#[derive(Debug, Clone, Default)]
pub struct Pairing {
    pressed: HashMap<u32, Held>,
}

/// One held key or button: where its press went, and whether its release
/// is fed to the matcher.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Held {
    route: Route,
    feeds_release: bool,
}

impl Pairing {
    /// Records where the press of `code` went and returns it. Its release
    /// is fed to the matcher when the press was withheld
    /// ([`release_feeds`]).
    pub fn press(&mut self, code: u32, route: Route) -> Route {
        self.pressed.insert(code, Held { route, feeds_release: release_feeds(Some(route)) });
        route
    }

    /// Records the press of a modifier key: forwarded, whatever the matcher
    /// did with it. `taken` is where [`press_route`] sends the press of an
    /// ordinary key the matcher treated the same way; the release is fed
    /// when that is [`Route::Swallow`], as an ordinary key's is: when the
    /// press started, advanced or fired a chain, or a release chord could
    /// fire on its release. So `@Super_L` fires on the release of a press
    /// the client also got, as on X11, where sxhkd's grab of `Super_L`
    /// delivers it the release only when the press activated the grab.
    /// Returns [`Route::Forward`].
    pub fn press_modifier(&mut self, code: u32, taken: Route) -> Route {
        self.pressed.insert(code, Held { route: Route::Forward, feeds_release: release_feeds(Some(taken)) });
        Route::Forward
    }

    /// Records a press the compositor itself took before the hotkey matcher
    /// saw it (`Ctrl+Alt+F<n>`, the emergency quit key): withheld, and its
    /// release withheld and not fed. Returns [`Route::Swallow`].
    pub fn swallow(&mut self, code: u32) -> Route {
        self.pressed.insert(code, Held { route: Route::Swallow, feeds_release: false });
        Route::Swallow
    }

    /// Forgets the press of `code` and returns where it went, if one was
    /// recorded.
    pub fn release(&mut self, code: u32) -> Option<Route> {
        self.pressed.remove(&code).map(|held| held.route)
    }

    /// Where the press of `code`, still held, went.
    #[must_use]
    pub fn get(&self, code: u32) -> Option<Route> {
        self.pressed.get(&code).map(|held| held.route)
    }

    /// Whether the release of `code` is fed to the matcher: as its press
    /// was recorded, or, with no press recorded (a key already held when
    /// the compositor started), yes ([`release_feeds`]).
    #[must_use]
    pub fn feeds_release(&self, code: u32) -> bool {
        self.pressed.get(&code).map_or_else(|| release_feeds(None), |held| held.feeds_release)
    }
}

/// evdev's `BTN_LEFT`, `BTN_RIGHT`, `BTN_MIDDLE`, `BTN_SIDE`
/// (`linux/input-event-codes.h`).
const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const BTN_MIDDLE: u32 = 0x112;
const BTN_SIDE: u32 = 0x113;
/// The stylus buttons, which X maps onto 2, 3 and 8.
const BTN_STYLUS3: u32 = 0x149;
const BTN_STYLUS: u32 = 0x14b;
const BTN_STYLUS2: u32 = 0x14c;

/// The X11 button number (sxhkd's `buttonN`) of an evdev button code, as
/// the X server numbers it: left 1, middle 2, right 3, then `BTN_SIDE` 8,
/// `BTN_EXTRA` 9, `BTN_FORWARD` 10 and onward. 4 to 7 are never a button:
/// X uses them for the wheel ([`wheel_button`]). `None` for a code X would
/// drop (below `BTN_SIDE` and not one of the above, or past 255).
///
/// xf86-input-libinput: `src/xf86libinput.c` `btn_linux2xorg()` (`default:
/// button = 8 + b - BTN_SIDE`), whose caller posts only `button && button
/// < 256`.
#[must_use]
pub fn x11_button(code: u32) -> Option<u8> {
    match code {
        BTN_LEFT => Some(1),
        BTN_MIDDLE | BTN_STYLUS => Some(2),
        BTN_RIGHT | BTN_STYLUS2 => Some(3),
        BTN_STYLUS3 => Some(8),
        c if c >= BTN_SIDE => u8::try_from(8 + (c - BTN_SIDE)).ok(),
        _ => None,
    }
}

/// The X11 button a wheel notch is: 4 up, 5 down, 6 left, 7 right. Wayland
/// scroll values are positive down and right.
///
/// The X core protocol's wheel buttons, which the X server emulates from
/// smooth scrolling for core clients such as sxhkd (`dix/getevents.c`
/// `emulate_scroll_button_events()`): up 4, down 5, left 6, right 7.
#[must_use]
pub fn wheel_button(vertical: bool, value: f64) -> u8 {
    match (vertical, value < 0.0) {
        (true, true) => 4,
        (true, false) => 5,
        (false, true) => 6,
        (false, false) => 7,
    }
}

/// One notch of a wheel in libinput's high-resolution units
/// (`libinput_event_pointer_get_scroll_value_v120`).
pub const V120_PER_NOTCH: f64 = 120.0;

/// Turns high-resolution wheel movement into whole notches per axis, as
/// the X server turns it into button 4–7 clicks: a fraction of a notch is
/// kept until the rest arrives, and turning the other way drops it.
#[derive(Debug, Clone, Copy, Default)]
pub struct WheelSteps {
    /// Leftover v120 units: `[horizontal, vertical]`.
    rest: [f64; 2],
}

impl WheelSteps {
    /// Adds `v120` units on one axis; returns how many whole notches that
    /// completes (signed: negative is up or left).
    pub fn add(&mut self, vertical: bool, v120: f64) -> i32 {
        if !v120.is_finite() {
            return 0;
        }
        let rest = &mut self.rest[usize::from(vertical)];
        if *rest != 0.0 && (*rest < 0.0) != (v120 < 0.0) {
            *rest = 0.0;
        }
        *rest += v120;
        let notches = (*rest / V120_PER_NOTCH).trunc();
        *rest -= notches * V120_PER_NOTCH;
        // A wheel event carries a few notches at most; the clamp only keeps
        // a nonsense value from overflowing the cast.
        notches.clamp(-1024.0, 1024.0) as i32
    }

    /// Drops the leftover fraction on one axis (the wheel stopped being a
    /// hotkey there, or the event was not a wheel's).
    pub fn reset(&mut self, vertical: bool) {
        self.rest[usize::from(vertical)] = 0.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fed(outcome: Outcome, replay: bool) -> Option<Fed> {
        Some(Fed { outcome, replay })
    }

    #[test]
    fn a_press_the_matcher_used_is_withheld_unless_replayed() {
        let fire = Outcome::Fire { index: 0 };
        assert_eq!(press_route(fed(fire, false), false), Route::Swallow);
        assert_eq!(press_route(fed(Outcome::Continue, false), false), Route::Swallow);
        assert_eq!(press_route(fed(fire, true), false), Route::Forward);
        assert_eq!(press_route(fed(Outcome::Continue, true), false), Route::Forward);
        // A replayed press goes to the client even when a release chord
        // waits on the same key: its release follows it there.
        assert_eq!(press_route(fed(fire, true), true), Route::Forward);
    }

    #[test]
    fn a_press_only_a_release_chord_binds_is_withheld() {
        // `super + @Return`: the press matches nothing but must not reach
        // the client, or it sees Return held forever.
        assert_eq!(press_route(fed(Outcome::Pass, false), true), Route::Swallow);
        assert_eq!(press_route(None, true), Route::Swallow);
        assert_eq!(press_route(fed(Outcome::Pass, false), false), Route::Forward);
        assert_eq!(press_route(None, false), Route::Forward);
    }

    #[test]
    fn a_release_follows_its_press() {
        let fire = Outcome::Fire { index: 0 };
        for f in [None, fed(Outcome::Pass, false), fed(Outcome::Continue, false), fed(fire, false), fed(fire, true)] {
            assert_eq!(release_route(Some(Route::Swallow), f), Route::Swallow, "{f:?}");
            assert_eq!(release_route(Some(Route::Forward), f), Route::Forward, "{f:?}");
        }
        assert!(release_feeds(Some(Route::Swallow)));
        assert!(!release_feeds(Some(Route::Forward)));
    }

    #[test]
    fn a_release_with_no_known_press_is_decided_by_the_matcher() {
        assert!(release_feeds(None));
        assert_eq!(release_route(None, None), Route::Forward);
        assert_eq!(release_route(None, fed(Outcome::Pass, false)), Route::Forward);
        assert_eq!(release_route(None, fed(Outcome::Continue, false)), Route::Swallow);
        assert_eq!(release_route(None, fed(Outcome::Fire { index: 0 }, false)), Route::Swallow);
        assert_eq!(release_route(None, fed(Outcome::Fire { index: 0 }, true)), Route::Forward);
    }

    #[test]
    fn pairing_remembers_each_code_until_its_release() {
        let mut p = Pairing::default();
        assert_eq!(p.press(36, Route::Swallow), Route::Swallow);
        p.press(38, Route::Forward);
        assert_eq!(p.get(36), Some(Route::Swallow));
        assert_eq!(p.release(38), Some(Route::Forward));
        assert_eq!(p.release(38), None, "released once");
        assert_eq!(p.release(36), Some(Route::Swallow));
        assert_eq!(p.get(36), None);
    }

    /// The whole pairing rule over a sequence: whatever the matcher says
    /// about the release (it may have been rebuilt, the session locked, a
    /// chain aborted in between), the client sees a release exactly when it
    /// saw the press. A modifier key's halves both go to the client.
    #[test]
    fn the_client_never_sees_half_a_key_press() {
        let fire = Outcome::Fire { index: 0 };
        let outcomes = [None, fed(Outcome::Pass, false), fed(Outcome::Continue, false), fed(fire, false), fed(fire, true), fed(Outcome::Continue, true)];
        for press_fed in outcomes {
            for release_bound in [false, true] {
                for release_fed in outcomes {
                    let mut p = Pairing::default();
                    let pressed = p.press(1, press_route(press_fed, release_bound));
                    assert_eq!(p.feeds_release(1), pressed == Route::Swallow);
                    let fed_release = if p.feeds_release(1) { release_fed } else { None };
                    let held = p.release(1);
                    assert_eq!(release_route(held, fed_release), pressed, "{press_fed:?} {release_bound} {release_fed:?}");
                    // A modifier key: forwarded whatever the matcher did,
                    // and its release follows, fed when an ordinary key's
                    // would be.
                    for taken in [Route::Forward, Route::Swallow] {
                        assert_eq!(p.press_modifier(2, taken), Route::Forward);
                        assert_eq!(p.feeds_release(2), taken == Route::Swallow);
                        let fed_release = if p.feeds_release(2) { release_fed } else { None };
                        assert_eq!(release_route(p.release(2), fed_release), Route::Forward, "{release_fed:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn a_press_the_compositor_took_keeps_its_release_unfed() {
        let mut p = Pairing::default();
        assert_eq!(p.swallow(67), Route::Swallow);
        assert!(!p.feeds_release(67));
        assert_eq!(release_route(p.release(67), None), Route::Swallow);
        // Nothing recorded: fed, as before the rule existed.
        assert!(p.feeds_release(67));
    }

    #[test]
    fn evdev_buttons_map_to_x11_numbers() {
        assert_eq!(x11_button(0x110), Some(1));
        assert_eq!(x11_button(0x112), Some(2));
        assert_eq!(x11_button(0x111), Some(3));
        assert_eq!(x11_button(0x113), Some(8), "BTN_SIDE");
        assert_eq!(x11_button(0x114), Some(9), "BTN_EXTRA");
        assert_eq!(x11_button(0x115), Some(10), "BTN_FORWARD");
        assert_eq!(x11_button(0x113 + 16), Some(24));
        assert_eq!(x11_button(0x14b), Some(2), "BTN_STYLUS");
        assert_eq!(x11_button(0x100), None, "BTN_0 underflows in X and is dropped");
        assert_eq!(x11_button(0), None);
        assert_eq!(x11_button(0x113 + 247), Some(255));
        assert_eq!(x11_button(0x113 + 248), None, "past 255");
        assert_eq!(x11_button(u32::MAX), None);
    }

    #[test]
    fn wheel_directions_are_buttons_4_to_7() {
        assert_eq!(wheel_button(true, -120.0), 4);
        assert_eq!(wheel_button(true, 120.0), 5);
        assert_eq!(wheel_button(false, -1.0), 6);
        assert_eq!(wheel_button(false, 1.0), 7);
    }

    #[test]
    fn wheel_steps_count_whole_notches() {
        let mut w = WheelSteps::default();
        assert_eq!(w.add(true, 120.0), 1);
        assert_eq!(w.add(true, 240.0), 2);
        assert_eq!(w.add(true, -120.0), -1);
        // A high-resolution wheel: four quarter notches make one.
        assert_eq!(w.add(true, 30.0), 0);
        assert_eq!(w.add(true, 30.0), 0);
        assert_eq!(w.add(true, 30.0), 0);
        assert_eq!(w.add(true, 30.0), 1);
        // Turning back drops the fraction.
        assert_eq!(w.add(true, 60.0), 0);
        assert_eq!(w.add(true, -60.0), 0);
        assert_eq!(w.add(true, -60.0), -1);
        // Axes are separate.
        assert_eq!(w.add(false, 60.0), 0);
        assert_eq!(w.add(true, 60.0), 0);
        assert_eq!(w.add(false, 60.0), 1);
        w.reset(true);
        assert_eq!(w.add(true, 60.0), 0);
        assert_eq!(w.add(true, f64::NAN), 0);
        assert_eq!(w.add(true, f64::INFINITY), 0);
        assert_eq!(w.add(true, 1e300), 1024);
    }
}
