//! Touchpad-gesture and switch bindings: this project's extension over the
//! sxhkdrc grammar (sxhkd has neither; X11 has no compositor to see a
//! touchpad gesture or a lid switch). A binding's chain names a gesture or a
//! switch instead of a key chord:
//!
//! ```text
//! gesture:swipe:3:{left,right}
//!     bspc desktop -f {next,prev}.local
//! super + gesture:pinch:4:in
//!     bspc node -t fullscreen
//! gesture:hold:3
//!     rofi -show drun
//! switch:lid:on
//!     swaylock
//! ```
//!
//! Every ordinary sxhkdrc keeps its meaning: sxhkd splits a chain into chords
//! at `:`, so `gesture:swipe:3:left` there is four chords whose first name,
//! `gesture`, is no keysym, and the binding was dropped
//! ([`crate::config::load`]). [`parse`] only claims a chain that names a
//! `gesture:`/`switch:` word.
//!
//! The recogniser ([`Recognizer`]) and the binding table ([`TriggerMatcher`])
//! are pure, like [`crate::matcher`]: `bsp-compositor` turns libinput events
//! into [`GestureEvent`]s and acts on the [`GestureOutcome`].

use std::collections::{HashMap, HashSet};

use crate::binding::Modifier;
use crate::config::LoadedTrigger;
use crate::matcher::{modifiers_match, Cycle};
use crate::token::get_token;

/// How far (in libinput's accelerated, 1000-DPI-normalised pointer units,
/// the same units as pointer motion) a swipe must travel along its dominant
/// axis before it fires. sway's `bindgesture` has no distance threshold at
/// all (it decides on the gesture's end, `common/gesture.c`); Hyprland's
/// whole workspace swipe is 300 units (`gestures:workspace_swipe_distance`).
/// A third of that fires on a short deliberate swipe, mid-gesture, while a
/// few units of jitter at the start never do.
pub const SWIPE_THRESHOLD: f64 = 100.0;

/// A pinch fires `in` once its scale (absolute since the begin, 1.0 there)
/// drops below this, as sway's `min_scale_delta` of 0.1 does
/// (`common/gesture.c` `gesture_tracker_end`).
pub const PINCH_IN_SCALE: f64 = 0.9;

/// A pinch fires `out` once its scale rises above this (sway's 1 + 0.1).
pub const PINCH_OUT_SCALE: f64 = 1.1;

/// The three libinput gesture types.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GestureKind {
    /// Several fingers moving the same way.
    Swipe,
    /// Fingers moving towards or away from each other.
    Pinch,
    /// Fingers resting on the touchpad without moving.
    Hold,
}

/// A swipe's direction, by its dominant axis.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SwipeDirection {
    /// Towards negative x.
    Left,
    /// Towards positive x.
    Right,
    /// Towards negative y.
    Up,
    /// Towards positive y.
    Down,
}

/// A pinch's direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PinchDirection {
    /// Fingers together (scale below 1).
    In,
    /// Fingers apart (scale above 1).
    Out,
}

/// A recognised gesture, as a binding names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Gesture {
    /// `gesture:swipe:FINGERS:DIRECTION`.
    Swipe {
        /// Finger count.
        fingers: u32,
        /// Direction.
        direction: SwipeDirection,
    },
    /// `gesture:pinch:FINGERS:in|out`.
    Pinch {
        /// Finger count.
        fingers: u32,
        /// Direction.
        direction: PinchDirection,
    },
    /// `gesture:hold:FINGERS`.
    Hold {
        /// Finger count.
        fingers: u32,
    },
}

impl Gesture {
    /// The gesture's type.
    #[must_use]
    pub fn kind(&self) -> GestureKind {
        match self {
            Gesture::Swipe { .. } => GestureKind::Swipe,
            Gesture::Pinch { .. } => GestureKind::Pinch,
            Gesture::Hold { .. } => GestureKind::Hold,
        }
    }

    /// The gesture's finger count.
    #[must_use]
    pub fn fingers(&self) -> u32 {
        match *self {
            Gesture::Swipe { fingers, .. } | Gesture::Pinch { fingers, .. } | Gesture::Hold { fingers } => fingers,
        }
    }
}

/// A hardware switch libinput reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Switch {
    /// `switch:lid`: on is the lid closed.
    Lid,
    /// `switch:tablet`: on is tablet mode.
    Tablet,
}

/// What a non-key binding fires on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Trigger {
    /// A touchpad gesture.
    Gesture(Gesture),
    /// A switch turning on or off (`switch:lid:on`, `switch:tablet:off`).
    Switch {
        /// Which switch.
        switch: Switch,
        /// The state it changed to.
        on: bool,
    },
}

/// A chain that names a `gesture:`/`switch:` word but is not a valid one:
/// an unknown type, direction or state, a finger count that is not a
/// positive number, a second trigger, a key or `;` alongside it, or
/// modifiers on a switch. Carries the chain text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidTrigger(pub String);

impl std::fmt::Display for InvalidTrigger {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "invalid gesture or switch binding: '{}'", self.0)
    }
}

impl std::error::Error for InvalidTrigger {}

/// Parses an expanded chain as a gesture or switch binding: optional
/// modifiers (gestures only, `+`/space separated as in a chord) and one
/// `gesture:…`/`switch:…` word. `None` if the chain names no such word, so
/// it is an ordinary key chain for [`crate::binding::parse_chain`].
#[must_use]
pub fn parse(chain: &str) -> Option<Result<(Vec<Modifier>, Trigger), InvalidTrigger>> {
    let mut names = Vec::new();
    let mut rest = chain.to_string();
    loop {
        let (name, _, next) = get_token(&rest, &['+', ' ']);
        if name.is_empty() {
            break;
        }
        rest = next;
        names.push(name);
    }
    if !names.iter().any(|n| n.starts_with("gesture:") || n.starts_with("switch:")) {
        return None;
    }
    let invalid = || InvalidTrigger(chain.to_string());
    let mut modifiers = Vec::new();
    let mut trigger = None;
    for name in &names {
        if let Some(m) = Modifier::parse(name) {
            modifiers.push(m);
        } else if trigger.is_none() {
            match parse_word(name) {
                Some(t) => trigger = Some(t),
                None => return Some(Err(invalid())),
            }
        } else {
            return Some(Err(invalid()));
        }
    }
    match trigger {
        Some(Trigger::Switch { .. }) if !modifiers.is_empty() => Some(Err(invalid())),
        Some(t) => Some(Ok((modifiers, t))),
        None => Some(Err(invalid())),
    }
}

/// One `gesture:…`/`switch:…` word.
fn parse_word(word: &str) -> Option<Trigger> {
    let parts: Vec<&str> = word.split(':').collect();
    let fingers = |text: &str| text.parse::<u32>().ok().filter(|&n| n > 0);
    Some(match parts.as_slice() {
        ["gesture", "swipe", n, direction] => Trigger::Gesture(Gesture::Swipe {
            fingers: fingers(n)?,
            direction: match *direction {
                "left" => SwipeDirection::Left,
                "right" => SwipeDirection::Right,
                "up" => SwipeDirection::Up,
                "down" => SwipeDirection::Down,
                _ => return None,
            },
        }),
        ["gesture", "pinch", n, direction] => Trigger::Gesture(Gesture::Pinch {
            fingers: fingers(n)?,
            direction: match *direction {
                "in" => PinchDirection::In,
                "out" => PinchDirection::Out,
                _ => return None,
            },
        }),
        ["gesture", "hold", n] => Trigger::Gesture(Gesture::Hold { fingers: fingers(n)? }),
        ["switch", switch, state] => Trigger::Switch {
            switch: match *switch {
                "lid" => Switch::Lid,
                "tablet" => Switch::Tablet,
                _ => return None,
            },
            on: match *state {
                "on" => true,
                "off" => false,
                _ => return None,
            },
        },
        _ => return None,
    })
}

/// One step of a touchpad gesture, as libinput reports it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GestureEvent {
    /// A gesture started with this many fingers.
    Begin {
        /// Its type.
        kind: GestureKind,
        /// Finger count.
        fingers: u32,
    },
    /// A swipe moved by this much since the last begin/update.
    SwipeUpdate {
        /// Horizontal delta.
        dx: f64,
        /// Vertical delta.
        dy: f64,
    },
    /// A pinch's scale, absolute since its begin (1.0 there).
    PinchUpdate {
        /// The scale.
        scale: f64,
    },
    /// A gesture ended; `cancelled` if libinput cancelled it (a hold whose
    /// fingers started moving, a swipe that lost a finger).
    End {
        /// Its type.
        kind: GestureKind,
        /// Whether it was cancelled.
        cancelled: bool,
    },
}

impl GestureEvent {
    /// The type of gesture this event belongs to.
    #[must_use]
    pub fn kind(&self) -> GestureKind {
        match *self {
            GestureEvent::Begin { kind, .. } | GestureEvent::End { kind, .. } => kind,
            GestureEvent::SwipeUpdate { .. } => GestureKind::Swipe,
            GestureEvent::PinchUpdate { .. } => GestureKind::Pinch,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Progress {
    kind: GestureKind,
    fingers: u32,
    dx: f64,
    dy: f64,
    fired: bool,
}

/// Turns a stream of [`GestureEvent`]s into at most one [`Gesture`] per
/// gesture: a swipe once its travel along the dominant axis reaches
/// [`SWIPE_THRESHOLD`], a pinch once its scale passes [`PINCH_IN_SCALE`]/
/// [`PINCH_OUT_SCALE`], a hold on an end that was not cancelled. An update
/// with a non-finite number (NaN, infinity) is ignored whole.
#[derive(Debug, Clone, Default)]
pub struct Recognizer {
    progress: Option<Progress>,
}

impl Recognizer {
    /// Feeds one event; returns the gesture it completed, if any. A begin
    /// restarts tracking; updates and ends of another type than the
    /// tracked gesture are ignored.
    pub fn feed(&mut self, event: &GestureEvent) -> Option<Gesture> {
        match *event {
            GestureEvent::Begin { kind, fingers } => {
                self.progress = Some(Progress { kind, fingers, dx: 0.0, dy: 0.0, fired: false });
                None
            }
            GestureEvent::SwipeUpdate { dx, dy } => {
                if !dx.is_finite() || !dy.is_finite() {
                    return None;
                }
                let p = self.progress.as_mut().filter(|p| p.kind == GestureKind::Swipe && !p.fired)?;
                p.dx += dx;
                p.dy += dy;
                let direction = if p.dx.abs() >= p.dy.abs() {
                    if p.dx.abs() < SWIPE_THRESHOLD {
                        return None;
                    }
                    if p.dx < 0.0 {
                        SwipeDirection::Left
                    } else {
                        SwipeDirection::Right
                    }
                } else {
                    if p.dy.abs() < SWIPE_THRESHOLD {
                        return None;
                    }
                    if p.dy < 0.0 {
                        SwipeDirection::Up
                    } else {
                        SwipeDirection::Down
                    }
                };
                p.fired = true;
                Some(Gesture::Swipe { fingers: p.fingers, direction })
            }
            GestureEvent::PinchUpdate { scale } => {
                if !scale.is_finite() {
                    return None;
                }
                let p = self.progress.as_mut().filter(|p| p.kind == GestureKind::Pinch && !p.fired)?;
                let direction = if scale < PINCH_IN_SCALE {
                    PinchDirection::In
                } else if scale > PINCH_OUT_SCALE {
                    PinchDirection::Out
                } else {
                    return None;
                };
                p.fired = true;
                Some(Gesture::Pinch { fingers: p.fingers, direction })
            }
            GestureEvent::End { kind, cancelled } => {
                let p = self.progress.filter(|p| p.kind == kind)?;
                self.progress = None;
                (kind == GestureKind::Hold && !cancelled).then_some(Gesture::Hold { fingers: p.fingers })
            }
        }
    }
}

/// What [`TriggerMatcher::feed`] decided for one gesture event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GestureOutcome {
    /// Send the event to clients (`zwp_pointer_gestures_v1`), as today.
    Forward,
    /// The compositor owns this gesture: do not send the event.
    Swallow,
    /// Do not send the event, and run the binding at this index (into the
    /// slice the matcher was built from).
    Fire {
        /// The binding's index.
        index: usize,
    },
}

#[derive(Debug, Clone)]
struct Binding {
    modifiers: Vec<Modifier>,
    trigger: Trigger,
    cycle: Option<Cycle>,
}

#[derive(Debug, Clone)]
struct Current {
    kind: GestureKind,
    swallow: bool,
    held: HashSet<Modifier>,
    recognizer: Recognizer,
}

/// Most devices whose gestures are tracked at once, so entries of devices
/// that vanished mid-gesture and were never reported through
/// [`TriggerMatcher::remove_device`] cannot pile up. A begin from another
/// device at this many drops the forwarded entries (forgetting one only
/// means its updates and end are forwarded, as they were anyway), never a
/// swallowed one (its updates would then reach clients that never saw
/// its begin); if every entry is swallowed, the new gesture is forwarded
/// whole without an entry.
const MAX_DEVICES: usize = 32;

/// The gesture and switch bindings, plus the gesture in progress on each
/// device: whether the compositor swallowed it and how far it got.
#[derive(Debug, Clone, Default)]
pub struct TriggerMatcher {
    bindings: Vec<Binding>,
    /// By the opaque device key the caller passes to [`Self::feed`].
    current: HashMap<u64, Current>,
}

impl TriggerMatcher {
    /// Builds a matcher over `triggers`; a binding's position in the slice
    /// is the index [`GestureOutcome::Fire`]/[`TriggerMatcher::switch`]
    /// report.
    #[must_use]
    pub fn new(triggers: &[LoadedTrigger]) -> Self {
        let mut matcher = Self::default();
        matcher.set_bindings(triggers);
        matcher
    }

    /// Replaces the bindings (an sxhkdrc reload) but keeps the gestures in
    /// progress, so a swallowed gesture stays swallowed to its end and a
    /// forwarded one stays forwarded.
    pub fn set_bindings(&mut self, triggers: &[LoadedTrigger]) {
        self.bindings = triggers
            .iter()
            .map(|t| Binding { modifiers: t.modifiers.clone(), trigger: t.trigger, cycle: t.cycle })
            .collect();
    }

    /// Forgets the gesture in progress on a device that went away.
    pub fn remove_device(&mut self, device: u64) {
        self.current.remove(&device);
    }

    /// Whether any gesture binding of this type and finger count matches
    /// the held modifiers (exactly, as a chord's do; `any` matches all).
    #[must_use]
    pub fn binds_gesture(&self, kind: GestureKind, fingers: u32, held: &HashSet<Modifier>) -> bool {
        self.bindings.iter().any(|b| {
            matches!(b.trigger, Trigger::Gesture(g) if g.kind() == kind && g.fingers() == fingers)
                && modifiers_match(&b.modifiers, held)
        })
    }

    /// Feeds one gesture event of `device` (an opaque key, one per touchpad:
    /// each device keeps its own decision and recogniser, so two touchpads'
    /// gestures cannot mix). On a begin, `held` (the modifiers held now) and
    /// `allowed` (no session lock, pointer grab or shortcuts inhibitor) decide:
    /// the gesture is swallowed whole if `allowed` and [`Self::binds_gesture`],
    /// and its updates and end then follow that decision, as do the modifiers
    /// its binding is matched against. On a later event `allowed` only says
    /// whether a binding the event completes may run now (false: no
    /// binding runs and no command cycle advances; the event is still
    /// swallowed). An update or end with no begin of its type in progress on
    /// the device is forwarded. With gestures in progress on 32 other
    /// devices, a begin drops the forwarded ones; if all of them are
    /// swallowed, the new gesture is forwarded whole.
    pub fn feed(&mut self, device: u64, event: &GestureEvent, held: &HashSet<Modifier>, allowed: bool) -> GestureOutcome {
        let kind = event.kind();
        if let GestureEvent::Begin { fingers, .. } = *event {
            let swallow = allowed && self.binds_gesture(kind, fingers, held);
            if self.current.len() >= MAX_DEVICES && !self.current.contains_key(&device) {
                self.current.retain(|_, c| c.swallow);
                if self.current.len() >= MAX_DEVICES {
                    // No room: forwarded whole. With no entry, its updates
                    // and end are forwarded too (the lookup below).
                    return GestureOutcome::Forward;
                }
            }
            let mut recognizer = Recognizer::default();
            if swallow {
                recognizer.feed(event);
            }
            self.current.insert(device, Current { kind, swallow, held: held.clone(), recognizer });
            return if swallow { GestureOutcome::Swallow } else { GestureOutcome::Forward };
        }
        let ended = matches!(event, GestureEvent::End { .. });
        let Some(current) = self.current.get_mut(&device).filter(|c| c.kind == kind) else {
            return GestureOutcome::Forward;
        };
        let swallow = current.swallow;
        let gesture = if swallow { current.recognizer.feed(event) } else { None };
        let held = current.held.clone();
        if ended {
            self.current.remove(&device);
        }
        if !swallow {
            return GestureOutcome::Forward;
        }
        match gesture.filter(|_| allowed).and_then(|g| self.fire(&Trigger::Gesture(g), &held)) {
            Some(index) => GestureOutcome::Fire { index },
            None => GestureOutcome::Swallow,
        }
    }

    /// A switch changed state: the binding to run, if any. Held modifiers
    /// play no part (a switch binding has none).
    pub fn switch(&mut self, switch: Switch, on: bool) -> Option<usize> {
        self.fire(&Trigger::Switch { switch, on }, &HashSet::new())
    }

    /// The binding `trigger` fires, advancing every matching binding's
    /// command cycle as [`crate::matcher::Matcher::feed`] does (sxhkd
    /// `find_hotkey()`).
    fn fire(&mut self, trigger: &Trigger, held: &HashSet<Modifier>) -> Option<usize> {
        let mut result = None;
        for (index, binding) in self.bindings.iter_mut().enumerate() {
            if binding.trigger != *trigger || !modifiers_match(&binding.modifiers, held) {
                continue;
            }
            if let Some(cycle) = &mut binding.cycle {
                let delay = cycle.delay;
                cycle.delay = if delay == 0 { cycle.period.saturating_sub(1) } else { delay - 1 };
                if delay == 0 {
                    result = Some(index);
                }
                continue;
            }
            result = Some(index);
            break;
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::load_bindings;

    fn swipe(fingers: u32, direction: SwipeDirection) -> Trigger {
        Trigger::Gesture(Gesture::Swipe { fingers, direction })
    }

    fn none() -> HashSet<Modifier> {
        HashSet::new()
    }

    #[test]
    fn a_plain_key_chain_is_not_a_trigger() {
        assert_eq!(parse("super + w"), None);
        assert_eq!(parse("super + w ; h"), None);
        assert_eq!(parse("super + r : h"), None);
        assert_eq!(parse("gesture"), None);
    }

    #[test]
    fn every_gesture_and_switch_word_parses() {
        assert_eq!(parse("gesture:swipe:3:left"), Some(Ok((vec![], swipe(3, SwipeDirection::Left)))));
        assert_eq!(parse("gesture:swipe:4:down"), Some(Ok((vec![], swipe(4, SwipeDirection::Down)))));
        assert_eq!(
            parse("gesture:pinch:2:out"),
            Some(Ok((vec![], Trigger::Gesture(Gesture::Pinch { fingers: 2, direction: PinchDirection::Out }))))
        );
        assert_eq!(parse("gesture:hold:3"), Some(Ok((vec![], Trigger::Gesture(Gesture::Hold { fingers: 3 })))));
        assert_eq!(parse("switch:lid:on"), Some(Ok((vec![], Trigger::Switch { switch: Switch::Lid, on: true }))));
        assert_eq!(
            parse("switch:tablet:off"),
            Some(Ok((vec![], Trigger::Switch { switch: Switch::Tablet, on: false })))
        );
    }

    #[test]
    fn modifiers_in_front_of_a_gesture() {
        assert_eq!(
            parse("super + shift + gesture:swipe:3:up"),
            Some(Ok((vec![Modifier::Super, Modifier::Shift], swipe(3, SwipeDirection::Up))))
        );
    }

    #[test]
    fn malformed_triggers_are_errors_not_key_chains() {
        for chain in [
            "gesture:swipe:3",
            "gesture:swipe:3:sideways",
            "gesture:swipe:0:left",
            "gesture:swipe:x:left",
            "gesture:pinch:2:left",
            "gesture:hold:3:left",
            "gesture:tap:3",
            "switch:lid",
            "switch:lid:closed",
            "switch:power:on",
            "super + switch:lid:on",
            "w + gesture:hold:3",
            "gesture:hold:3 + gesture:hold:4",
            "super + w ; gesture:hold:3",
        ] {
            assert!(matches!(parse(chain), Some(Err(_))), "{chain}");
        }
    }

    #[test]
    fn braces_expand_gesture_bindings_like_key_bindings() {
        let b = load_bindings("gesture:swipe:3:{left,right}\n\tbspc desktop -f {next,prev}.local\n");
        assert!(b.hotkeys.is_empty());
        let got: Vec<(Trigger, &str)> = b.triggers.iter().map(|t| (t.trigger, t.command.as_str())).collect();
        assert_eq!(
            got,
            vec![
                (swipe(3, SwipeDirection::Left), "bspc desktop -f next.local"),
                (swipe(3, SwipeDirection::Right), "bspc desktop -f prev.local"),
            ]
        );
        // Two groups on one side: sxhkd's odometer, leftmost fastest.
        let b = load_bindings("super + gesture:swipe:{3,4}:{left,right}\n\t{a,b,c,d}\n");
        let got: Vec<(Trigger, &str)> = b.triggers.iter().map(|t| (t.trigger, t.command.as_str())).collect();
        assert_eq!(
            got,
            vec![
                (swipe(3, SwipeDirection::Left), "a"),
                (swipe(4, SwipeDirection::Left), "b"),
                (swipe(3, SwipeDirection::Right), "c"),
                (swipe(4, SwipeDirection::Right), "d"),
            ]
        );
        assert!(b.triggers.iter().all(|t| t.modifiers == [Modifier::Super] && t.cycle.is_none()));
    }

    #[test]
    fn a_command_sequence_under_one_gesture_cycles() {
        let b = load_bindings("gesture:hold:3\n\tbspc desktop -l {monocle,tiled}\n");
        assert_eq!(b.triggers.len(), 2);
        assert_eq!(b.triggers[1].cycle, Some(Cycle { delay: 1, period: 2 }));
        let mut m = TriggerMatcher::new(&b.triggers);
        let mut fire = || {
            m.feed(0, &GestureEvent::Begin { kind: GestureKind::Hold, fingers: 3 }, &none(), true);
            m.feed(0, &GestureEvent::End { kind: GestureKind::Hold, cancelled: false }, &none(), true)
        };
        let fired: Vec<_> = (0..3).map(|_| fire()).collect();
        assert_eq!(fired, [0, 1, 0].map(|index| GestureOutcome::Fire { index }));
    }

    #[test]
    fn mixed_files_keep_key_bindings_unchanged() {
        let b = load_bindings("super + Return\n\talacritty\nswitch:lid:on\n\tswaylock\nsuper + w\n\tfirefox\n");
        assert_eq!(b.hotkeys.len(), 2);
        assert_eq!(b.triggers.len(), 1);
        assert_eq!(b.hotkeys, crate::config::load("super + Return\n\talacritty\nsuper + w\n\tfirefox\n"));
    }

    #[test]
    fn a_swipe_fires_once_past_the_threshold_on_the_dominant_axis() {
        let mut r = Recognizer::default();
        assert_eq!(r.feed(&GestureEvent::Begin { kind: GestureKind::Swipe, fingers: 3 }), None);
        assert_eq!(r.feed(&GestureEvent::SwipeUpdate { dx: -60.0, dy: 10.0 }), None);
        assert_eq!(
            r.feed(&GestureEvent::SwipeUpdate { dx: -50.0, dy: 5.0 }),
            Some(Gesture::Swipe { fingers: 3, direction: SwipeDirection::Left })
        );
        assert_eq!(r.feed(&GestureEvent::SwipeUpdate { dx: -500.0, dy: 0.0 }), None);
        assert_eq!(r.feed(&GestureEvent::End { kind: GestureKind::Swipe, cancelled: false }), None);
    }

    #[test]
    fn a_non_finite_update_is_ignored() {
        let mut r = Recognizer::default();
        r.feed(&GestureEvent::Begin { kind: GestureKind::Swipe, fingers: 3 });
        assert_eq!(r.feed(&GestureEvent::SwipeUpdate { dx: 0.0, dy: f64::NAN }), None);
        assert_eq!(r.feed(&GestureEvent::SwipeUpdate { dx: 1.0, dy: f64::INFINITY }), None);
        assert_eq!(r.feed(&GestureEvent::SwipeUpdate { dx: f64::NAN, dy: f64::NAN }), None);
        // The ignored updates left no trace: a real swipe still needs its distance.
        assert_eq!(r.feed(&GestureEvent::SwipeUpdate { dx: 99.0, dy: 0.0 }), None);
        let mut r = Recognizer::default();
        r.feed(&GestureEvent::Begin { kind: GestureKind::Pinch, fingers: 2 });
        assert_eq!(r.feed(&GestureEvent::PinchUpdate { scale: f64::NAN }), None);
        assert_eq!(r.feed(&GestureEvent::PinchUpdate { scale: f64::INFINITY }), None);
        assert_eq!(r.feed(&GestureEvent::PinchUpdate { scale: f64::NEG_INFINITY }), None);
        assert_eq!(
            r.feed(&GestureEvent::PinchUpdate { scale: 0.5 }),
            Some(Gesture::Pinch { fingers: 2, direction: PinchDirection::In })
        );
    }

    #[test]
    fn a_swipe_picks_its_direction_by_the_larger_axis() {
        for (dx, dy, direction) in [
            (150.0, 20.0, SwipeDirection::Right),
            (20.0, 150.0, SwipeDirection::Down),
            (-20.0, -150.0, SwipeDirection::Up),
        ] {
            let mut r = Recognizer::default();
            r.feed(&GestureEvent::Begin { kind: GestureKind::Swipe, fingers: 4 });
            assert_eq!(
                r.feed(&GestureEvent::SwipeUpdate { dx, dy }),
                Some(Gesture::Swipe { fingers: 4, direction })
            );
        }
    }

    #[test]
    fn a_short_swipe_never_fires() {
        let mut r = Recognizer::default();
        r.feed(&GestureEvent::Begin { kind: GestureKind::Swipe, fingers: 3 });
        assert_eq!(r.feed(&GestureEvent::SwipeUpdate { dx: 99.0, dy: 0.0 }), None);
        assert_eq!(r.feed(&GestureEvent::SwipeUpdate { dx: f64::NAN, dy: 0.0 }), None);
        assert_eq!(r.feed(&GestureEvent::End { kind: GestureKind::Swipe, cancelled: false }), None);
    }

    #[test]
    fn a_pinch_fires_once_its_scale_passes_a_threshold() {
        let mut r = Recognizer::default();
        r.feed(&GestureEvent::Begin { kind: GestureKind::Pinch, fingers: 2 });
        assert_eq!(r.feed(&GestureEvent::PinchUpdate { scale: 0.95 }), None);
        assert_eq!(
            r.feed(&GestureEvent::PinchUpdate { scale: 0.85 }),
            Some(Gesture::Pinch { fingers: 2, direction: PinchDirection::In })
        );
        assert_eq!(r.feed(&GestureEvent::PinchUpdate { scale: 2.0 }), None);
        r.feed(&GestureEvent::Begin { kind: GestureKind::Pinch, fingers: 4 });
        assert_eq!(
            r.feed(&GestureEvent::PinchUpdate { scale: 1.2 }),
            Some(Gesture::Pinch { fingers: 4, direction: PinchDirection::Out })
        );
    }

    #[test]
    fn a_hold_fires_on_an_end_that_was_not_cancelled() {
        let mut r = Recognizer::default();
        r.feed(&GestureEvent::Begin { kind: GestureKind::Hold, fingers: 3 });
        assert_eq!(
            r.feed(&GestureEvent::End { kind: GestureKind::Hold, cancelled: false }),
            Some(Gesture::Hold { fingers: 3 })
        );
        r.feed(&GestureEvent::Begin { kind: GestureKind::Hold, fingers: 3 });
        assert_eq!(r.feed(&GestureEvent::End { kind: GestureKind::Hold, cancelled: true }), None);
    }

    #[test]
    fn events_of_another_type_are_ignored() {
        let mut r = Recognizer::default();
        assert_eq!(r.feed(&GestureEvent::SwipeUpdate { dx: 500.0, dy: 0.0 }), None);
        r.feed(&GestureEvent::Begin { kind: GestureKind::Pinch, fingers: 2 });
        assert_eq!(r.feed(&GestureEvent::SwipeUpdate { dx: 500.0, dy: 0.0 }), None);
        assert_eq!(r.feed(&GestureEvent::End { kind: GestureKind::Hold, cancelled: false }), None);
    }

    fn matcher(sxhkdrc: &str) -> TriggerMatcher {
        TriggerMatcher::new(&load_bindings(sxhkdrc).triggers)
    }

    #[test]
    fn a_bound_finger_count_swallows_the_whole_gesture() {
        let mut m = matcher("gesture:swipe:3:left\n\tbspc desktop -f next\n");
        let begin = GestureEvent::Begin { kind: GestureKind::Swipe, fingers: 3 };
        assert_eq!(m.feed(0, &begin, &none(), true), GestureOutcome::Swallow);
        // Right is unbound, but the gesture is still the compositor's.
        assert_eq!(m.feed(0, &GestureEvent::SwipeUpdate { dx: 200.0, dy: 0.0 }, &none(), true), GestureOutcome::Swallow);
        assert_eq!(m.feed(0, &GestureEvent::End { kind: GestureKind::Swipe, cancelled: false }, &none(), true), GestureOutcome::Swallow);
        m.feed(0, &begin, &none(), true);
        assert_eq!(
            m.feed(0, &GestureEvent::SwipeUpdate { dx: -200.0, dy: 0.0 }, &none(), true),
            GestureOutcome::Fire { index: 0 }
        );
        assert_eq!(m.feed(0, &GestureEvent::SwipeUpdate { dx: -200.0, dy: 0.0 }, &none(), true), GestureOutcome::Swallow);
    }

    #[test]
    fn an_unbound_gesture_is_forwarded_to_its_end() {
        let mut m = matcher("gesture:swipe:3:left\n\tbspc desktop -f next\n");
        for event in [
            GestureEvent::Begin { kind: GestureKind::Swipe, fingers: 4 },
            GestureEvent::SwipeUpdate { dx: -500.0, dy: 0.0 },
            GestureEvent::End { kind: GestureKind::Swipe, cancelled: false },
            GestureEvent::Begin { kind: GestureKind::Pinch, fingers: 3 },
            GestureEvent::PinchUpdate { scale: 0.5 },
            GestureEvent::End { kind: GestureKind::Pinch, cancelled: false },
        ] {
            assert_eq!(m.feed(0, &event, &none(), true), GestureOutcome::Forward, "{event:?}");
        }
    }

    #[test]
    fn a_gesture_begun_while_not_allowed_is_forwarded_even_if_bound() {
        let mut m = matcher("gesture:swipe:3:left\n\tbspc desktop -f next\n");
        assert_eq!(m.feed(0, &GestureEvent::Begin { kind: GestureKind::Swipe, fingers: 3 }, &none(), false), GestureOutcome::Forward);
        // `allowed` turning true mid-gesture does not take it over.
        assert_eq!(m.feed(0, &GestureEvent::SwipeUpdate { dx: -500.0, dy: 0.0 }, &none(), true), GestureOutcome::Forward);
        assert_eq!(m.feed(0, &GestureEvent::End { kind: GestureKind::Swipe, cancelled: false }, &none(), true), GestureOutcome::Forward);
    }

    #[test]
    fn modifiers_are_matched_as_held_at_the_begin() {
        let mut m = matcher("super + gesture:hold:3\n\tfoo\n");
        let super_held: HashSet<Modifier> = [Modifier::Mod4].into_iter().collect();
        let begin = GestureEvent::Begin { kind: GestureKind::Hold, fingers: 3 };
        let end = GestureEvent::End { kind: GestureKind::Hold, cancelled: false };
        assert_eq!(m.feed(0, &begin, &none(), true), GestureOutcome::Forward);
        assert_eq!(m.feed(0, &end, &none(), true), GestureOutcome::Forward);
        assert_eq!(m.feed(0, &begin, &super_held, true), GestureOutcome::Swallow);
        // Super released before the end: still fires.
        assert_eq!(m.feed(0, &end, &none(), true), GestureOutcome::Fire { index: 0 });
    }

    #[test]
    fn an_update_with_no_begin_is_forwarded() {
        let mut m = matcher("gesture:swipe:3:left\n\tfoo\n");
        assert_eq!(m.feed(0, &GestureEvent::SwipeUpdate { dx: -500.0, dy: 0.0 }, &none(), true), GestureOutcome::Forward);
        assert_eq!(m.feed(0, &GestureEvent::End { kind: GestureKind::Swipe, cancelled: true }, &none(), true), GestureOutcome::Forward);
    }

    #[test]
    fn set_bindings_keeps_a_swallowed_gesture_swallowed() {
        let mut m = matcher("gesture:swipe:3:left\n\tfoo\n");
        m.feed(0, &GestureEvent::Begin { kind: GestureKind::Swipe, fingers: 3 }, &none(), true);
        m.set_bindings(&[]);
        assert_eq!(m.feed(0, &GestureEvent::SwipeUpdate { dx: -500.0, dy: 0.0 }, &none(), true), GestureOutcome::Swallow);
        assert_eq!(m.feed(0, &GestureEvent::End { kind: GestureKind::Swipe, cancelled: false }, &none(), true), GestureOutcome::Swallow);
    }

    #[test]
    fn a_switch_fires_its_binding_for_that_state_only() {
        let mut m = matcher("switch:lid:on\n\tswaylock\nswitch:{lid,tablet}:off\n\t{a,b}\n");
        assert_eq!(m.switch(Switch::Lid, true), Some(0));
        assert_eq!(m.switch(Switch::Lid, false), Some(1));
        assert_eq!(m.switch(Switch::Tablet, false), Some(2));
        assert_eq!(m.switch(Switch::Tablet, true), None);
    }

    #[test]
    fn two_devices_keep_their_own_gesture() {
        let mut m = matcher("gesture:swipe:3:left\n\tfoo\n");
        let unbound = GestureEvent::Begin { kind: GestureKind::Swipe, fingers: 4 };
        let bound = GestureEvent::Begin { kind: GestureKind::Swipe, fingers: 3 };
        let end = GestureEvent::End { kind: GestureKind::Swipe, cancelled: false };
        // A forwarded gesture begins on device 1, a swallowed one on device 2.
        assert_eq!(m.feed(1, &unbound, &none(), true), GestureOutcome::Forward);
        assert_eq!(m.feed(2, &bound, &none(), true), GestureOutcome::Swallow);
        // Device 1's updates and end still go to the client...
        assert_eq!(m.feed(1, &GestureEvent::SwipeUpdate { dx: -80.0, dy: 0.0 }, &none(), true), GestureOutcome::Forward);
        // ...and do not count towards device 2's distance.
        assert_eq!(m.feed(2, &GestureEvent::SwipeUpdate { dx: -60.0, dy: 0.0 }, &none(), true), GestureOutcome::Swallow);
        assert_eq!(m.feed(1, &GestureEvent::SwipeUpdate { dx: -80.0, dy: 0.0 }, &none(), true), GestureOutcome::Forward);
        assert_eq!(m.feed(1, &end, &none(), true), GestureOutcome::Forward);
        assert_eq!(m.feed(2, &GestureEvent::SwipeUpdate { dx: -60.0, dy: 0.0 }, &none(), true), GestureOutcome::Fire { index: 0 });
        assert_eq!(m.feed(2, &end, &none(), true), GestureOutcome::Swallow);
        assert!(m.current.is_empty(), "both entries cleaned up at their end");
    }

    #[test]
    fn a_removed_device_drops_its_gesture_and_the_map_is_bounded() {
        let mut m = matcher("gesture:swipe:3:left\n\tfoo\n");
        let bound = GestureEvent::Begin { kind: GestureKind::Swipe, fingers: 3 };
        m.feed(7, &bound, &none(), true);
        m.remove_device(7);
        assert!(m.current.is_empty());
        assert_eq!(m.feed(7, &GestureEvent::SwipeUpdate { dx: -500.0, dy: 0.0 }, &none(), true), GestureOutcome::Forward);
        for device in 0..1000 {
            m.feed(device, &bound, &none(), true);
        }
        assert!(m.current.len() <= MAX_DEVICES);
    }

    #[test]
    fn a_full_table_never_drops_a_swallowed_gesture() {
        let mut m = matcher("gesture:swipe:3:left\n\tfoo\n");
        let bound = GestureEvent::Begin { kind: GestureKind::Swipe, fingers: 3 };
        let unbound = GestureEvent::Begin { kind: GestureKind::Swipe, fingers: 4 };
        let far_left = GestureEvent::SwipeUpdate { dx: -500.0, dy: 0.0 };
        let end = GestureEvent::End { kind: GestureKind::Swipe, cancelled: false };
        // Device 0 swallows; 31 other devices forward.
        assert_eq!(m.feed(0, &bound, &none(), true), GestureOutcome::Swallow);
        for device in 1..32 {
            assert_eq!(m.feed(device, &unbound, &none(), true), GestureOutcome::Forward);
        }
        assert_eq!(m.current.len(), MAX_DEVICES);
        // A 33rd device evicts only the forwarded entries.
        assert_eq!(m.feed(100, &bound, &none(), true), GestureOutcome::Swallow);
        assert_eq!(m.current.len(), 2);
        assert_eq!(m.feed(0, &far_left, &none(), true), GestureOutcome::Fire { index: 0 });
        assert_eq!(m.feed(0, &end, &none(), true), GestureOutcome::Swallow);
        // An evicted forwarded gesture's updates are still forwarded.
        assert_eq!(m.feed(5, &GestureEvent::SwipeUpdate { dx: -1.0, dy: 0.0 }, &none(), true), GestureOutcome::Forward);

        // Every entry swallowed: a new device's gesture is forwarded whole, no entry.
        let mut m = matcher("gesture:swipe:3:left\n\tfoo\n");
        for device in 0..32 {
            assert_eq!(m.feed(device, &bound, &none(), true), GestureOutcome::Swallow);
        }
        assert_eq!(m.feed(200, &bound, &none(), true), GestureOutcome::Forward);
        assert!(!m.current.contains_key(&200));
        assert_eq!(m.feed(200, &far_left, &none(), true), GestureOutcome::Forward);
        assert_eq!(m.feed(200, &end, &none(), true), GestureOutcome::Forward);
        // The swallowed ones are untouched.
        assert_eq!(m.current.len(), MAX_DEVICES);
        assert_eq!(m.feed(31, &far_left, &none(), true), GestureOutcome::Fire { index: 0 });
    }

    #[test]
    fn a_gesture_that_may_not_run_does_not_advance_the_cycle() {
        let mut m = matcher("gesture:hold:3\n\t{a,b}\n");
        let begin = GestureEvent::Begin { kind: GestureKind::Hold, fingers: 3 };
        let end = GestureEvent::End { kind: GestureKind::Hold, cancelled: false };
        m.feed(0, &begin, &none(), true);
        assert_eq!(m.feed(0, &end, &none(), false), GestureOutcome::Swallow);
        m.feed(0, &begin, &none(), true);
        assert_eq!(m.feed(0, &end, &none(), true), GestureOutcome::Fire { index: 0 }, "still the first command");
    }
}
