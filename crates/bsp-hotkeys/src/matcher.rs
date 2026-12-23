//! A chord-chain state machine: feeds one key/button event at a time
//! and reports whether a chain advanced, completed, or nothing matched.
//!
//! bspwm's sxhkd: `src/types.c` `find_hotkey()`/`match_chord()`. Kept
//! pure and X11-free: `grab_chord()`/`ungrab()` (X11 passive key grabs
//! — Wayland has no equivalent, a compositor must instead choose for
//! itself, based on [`Outcome`], whether to forward an event to the
//! focused client), the `timeout`/`alarm()`-driven auto-abort (a timer
//! is `bsp-compositor`'s event loop's job — call [`Matcher::abort_chain`]
//! when it fires) and `status_fifo` reporting are left out. The `abort_chord` is fixed to sxhkd's default, `Escape` with no
//! modifiers (`ABORT_KEYSYM`), and handled inside [`Matcher::feed`].
//! `hk->cycle` (command cycling, [`Cycle`]) is kept, and so is the
//! `replay_event` flag `find_hotkey()` reports for a matched `~` chord
//! ([`Matcher::feed_with_replay`]). What the compositor forwards to the
//! client is decided by [`crate::route`] from these results.

use std::collections::HashSet;

use xkbcommon::xkb::Keysym;

use crate::binding::{Chord, Key, Modifier};
use crate::config::LoadedHotkey;

/// One step of live input, ready to match against parsed chords.
///
/// bspwm: the `keysym`/`button`/`modfield`/`event_type` parameters to
/// `find_hotkey()`. `modifiers` is the *set* of symbolic modifiers
/// currently held, already resolved against the live keymap — this
/// crate has no keymap of its own (`docs/bsp-hotkeys.md` Scope), so
/// resolving e.g. "this keycode is currently held and means `Alt`" is
/// `bsp-compositor`'s job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyEvent {
    /// The keysym or button this event is for.
    pub key: Key,
    /// Every modifier currently held, as a set (order and repeats
    /// don't matter — a chord's own modifier list is compared as a
    /// set too, matching bspwm's bitmask equality).
    pub modifiers: HashSet<Modifier>,
    /// `true` for a press, `false` for a release.
    pub pressed: bool,
}

/// What feeding one [`KeyEvent`] did.
///
/// bspwm's `find_hotkey()` only ever returns the matched `hotkey_t*` or
/// `NULL`, leaning on its own `chained` global for callers (the X11
/// event loop) to tell "nothing matched" apart from "a chain is now in
/// progress, don't forward this to the client". [`Matcher`] exposes
/// that distinction directly instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Nothing matched, and no chain was in progress: forward the
    /// event to the focused client as usual.
    Pass,
    /// A chain started or advanced, but has not completed: swallow the
    /// event rather than forwarding it.
    Continue,
    /// The chain at this index (into the `Vec` passed to
    /// [`Matcher::new`]) just completed.
    Fire {
        /// The completed chain's index.
        index: usize,
    },
}

/// Command cycling: hotkeys expanded from one chord and a `{}` command
/// sequence share a chain, and each press fires the next of them.
///
/// bspwm: `src/types.h` `cycle_t`, made by `make_cycle()` in
/// `process_hotkey()`. A hotkey fires when its `delay` is 0; every
/// press then moves each sharer's `delay` down by one, wrapping to
/// `period - 1` (`find_hotkey()`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cycle {
    /// Presses to skip before this hotkey fires.
    pub delay: usize,
    /// Number of hotkeys sharing the chain.
    pub period: usize,
}

#[derive(Clone)]
struct ChainState {
    cycle: Option<Cycle>,
    chords: Vec<Chord>,
    /// Index into `chords` of the next chord this chain expects.
    /// bspwm: `chain_t.state`, a pointer into the chord linked list;
    /// `chords[0]` is `chain_t.head`, `chords[chords.len() - 1]` is
    /// `chain_t.tail`.
    cursor: usize,
}

/// Tracks every configured chain's progress and the matcher's overall
/// `chained`/`locked` mode.
///
/// bspwm: the `chained`/`locked` file-scope globals in `src/sxhkd.c`,
/// plus every `hotkey_t`'s own `chain_t`.
///
/// [`Matcher::dry_run`] tells what an event would do without changing the
/// chain state (the compositor asks it for a wheel turn that is not yet a
/// whole notch).
#[derive(Clone)]
pub struct Matcher {
    chains: Vec<ChainState>,
    chained: bool,
    locked: bool,
}

/// What one chain does with an event, decided by [`Matcher::scan`].
#[derive(Clone, Copy)]
enum Step {
    /// The chord at the cursor matched and is not the last: move on.
    Advance,
    /// The last chord matched on a command cycle: step its delay.
    Cycle,
    /// Chained, a chord of the same press/release kind that did not
    /// match: back to the head.
    Reset,
}

/// What feeding one event would do, computed without changing anything
/// ([`Matcher::scan`]), so [`Matcher::feed`] and [`Matcher::would_match`]
/// decide the same way.
#[derive(Default)]
struct Scan {
    /// The chains that change, in order, with what they do.
    steps: Vec<(usize, Step)>,
    /// The chain that fires.
    fired: Option<usize>,
    /// Chains that keep (or start) a chain going: advanced, or chained
    /// and waiting on an event of the other kind (or locked).
    num_active: usize,
    /// Matched chords that lock the chain open.
    num_locked: usize,
    /// Whether some chain advanced (as opposed to only being kept open).
    advanced: bool,
    /// A matched chord (advanced or fired) carries `~`.
    replay: bool,
}

/// The state [`Matcher::feed_with_replay`] would leave, as far as
/// [`Matcher::release_could_fire`] looks at it: every cursor from where it
/// is (or from the head, `fresh`, after an abort), moved by `steps`.
struct After {
    fresh: bool,
    steps: Vec<(usize, Step)>,
    chained: bool,
    locked: bool,
}

impl After {
    /// Every chain back at its head, neither chained nor locked.
    fn aborted() -> Self {
        Self { fresh: true, steps: Vec::new(), chained: false, locked: false }
    }
}

/// What feeding one event would do ([`Matcher::predict`]).
struct Prediction {
    /// What [`Matcher::feed_with_replay`] would return.
    fed: Fed,
    /// [`Matcher::would_match`]'s answer.
    matched: bool,
    /// The state it would leave.
    after: After,
}

/// What [`Matcher::dry_run`] says feeding an event would do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DryRun {
    /// What [`Matcher::feed_with_replay`] would return.
    pub fed: Fed,
    /// What [`Matcher::release_could_fire`] would then say for the event's
    /// own key and modifiers.
    pub release_could_fire: bool,
}

/// What [`Matcher::feed_with_replay`] did: the [`Outcome`], and whether a
/// chord that matched the event (one that fired, or a chain step that
/// advanced) was written with `~`.
///
/// sxhkd: `find_hotkey()`'s `bool *replay_event` out-parameter, set for
/// every matched chord whose `replay_event` is set (`src/types.c`: `if
/// (replay_event != NULL && c->state->replay_event) *replay_event =
/// true;`), before it knows whether the chord completes its chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fed {
    /// What happened to the chains.
    pub outcome: Outcome,
    /// A `~` chord matched: `key_button_event()` (`src/sxhkd.c`) then calls
    /// `xcb_allow_events(XCB_ALLOW_REPLAY_KEYBOARD/POINTER)`, so the
    /// focused client gets the event too.
    pub replay: bool,
}

impl Matcher {
    /// Whether any chord of any chain is bound to `key`, whatever its
    /// modifiers, press or release, or place in the chain: the keys and
    /// buttons sxhkd would ever grab (`src/grab.c` `grab_chord()` grabs
    /// every chain's head, and each later chord as the chain reaches it).
    #[must_use]
    pub fn binds(&self, key: Key) -> bool {
        self.chains
            .iter()
            .any(|c| c.chords.iter().any(|ch| ch.key == Some(key)))
    }

    /// Builds a matcher over `chains` (typically each one a
    /// [`crate::binding::parse_chain`] result); a chain's position in
    /// this `Vec` is the `index` [`Outcome::Fire`] reports back.
    #[must_use]
    pub fn new(chains: Vec<Vec<Chord>>) -> Self {
        let cycles = vec![None; chains.len()];
        Self::with_cycles(chains, cycles)
    }

    /// Like [`Matcher::new`], with each chain's optional [`Cycle`]
    /// (missing trailing entries mean no cycle).
    #[must_use]
    pub fn with_cycles(chains: Vec<Vec<Chord>>, cycles: Vec<Option<Cycle>>) -> Self {
        let mut cycles = cycles.into_iter();
        let chains: Vec<ChainState> = chains
            .into_iter()
            .map(|chords| ChainState {
                cycle: cycles.next().flatten(),
                chords,
                cursor: 0,
            })
            .collect();
        Self {
            chains,
            chained: false,
            locked: false,
        }
    }

    /// Builds a matcher over `hotkeys`' chains and cycles; a hotkey's
    /// position in the slice is the `index` [`Outcome::Fire`] reports.
    #[must_use]
    pub fn from_hotkeys(hotkeys: &[LoadedHotkey]) -> Self {
        Self::with_cycles(
            hotkeys.iter().map(|h| h.chords.clone()).collect(),
            hotkeys.iter().map(|h| h.cycle).collect(),
        )
    }

    /// Resets every chain to its head and leaves `chained`/`locked`
    /// mode.
    ///
    /// bspwm: `src/types.c` `abort_chain()`, minus `ungrab()`/`grab()`
    /// (see the module doc comment) and the `status_fifo` report.
    pub fn abort_chain(&mut self) {
        for chain in &mut self.chains {
            chain.cursor = 0;
        }
        self.chained = false;
        self.locked = false;
    }

    /// Whether `event` is ignored outright: a bare modifier press while a
    /// chain is in progress, unless some chord is bound to that keysym.
    fn ignores(&self, event: &KeyEvent) -> bool {
        self.chained && is_modifier_key(event.key) && !self.binds(event.key)
    }

    /// What `event` does to every chain, without changing any: from the
    /// current state, or with `fresh` as if the chain had just been
    /// aborted (every cursor at its head, neither chained nor locked).
    ///
    /// bspwm: the loop of `src/types.c` `find_hotkey()`.
    fn scan(&self, event: &KeyEvent, fresh: bool) -> Scan {
        let (chained, locked) = if fresh { (false, false) } else { (self.chained, self.locked) };
        let mut scan = Scan::default();
        for (idx, chain) in self.chains.iter().enumerate() {
            let Some(tail) = chain.chords.len().checked_sub(1) else {
                continue;
            };
            let cursor = if fresh { 0 } else { chain.cursor };
            // Once chained, a chain that hasn't started yet (still at
            // its head) is not considered — otherwise a lone,
            // unrelated single-chord hotkey would fire mid-chain.
            // Once locked, only a chain already sitting at its tail
            // (a "stays open" chord, `Chord::lock_chain`) is
            // considered.
            if (chained && cursor == 0) || (locked && cursor != tail) {
                continue;
            }
            let Some(chord) = chain.chords.get(cursor) else {
                continue;
            };
            if chord_matches(chord, event) {
                if chord.replay {
                    scan.replay = true;
                }
                if chord.lock_chain {
                    scan.num_locked += 1;
                }
                if cursor == tail {
                    // `find_hotkey()`: every sharer of a cycle advances,
                    // and the one whose delay is 0 fires.
                    if let Some(cycle) = chain.cycle {
                        scan.steps.push((idx, Step::Cycle));
                        if cycle.delay == 0 {
                            scan.fired = Some(idx);
                        }
                        continue;
                    }
                    scan.fired = Some(idx);
                    break;
                }
                scan.steps.push((idx, Step::Advance));
                scan.advanced = true;
                scan.num_active += 1;
            } else if chained {
                if !locked && same_event_type(chord, event) {
                    scan.steps.push((idx, Step::Reset));
                } else {
                    scan.num_active += 1;
                }
            }
        }
        scan
    }

    /// Whether [`Self::feed`] would match `event` to a chord right now:
    /// fire a hotkey, or start or advance a chain — directly, or on the
    /// fresh retry after `event` aborts the chain in progress. False when
    /// it would pass the event, abort a chain without matching anything
    /// (`Escape` included), or swallow it only because a chain in progress
    /// is kept open. Changes nothing.
    ///
    /// `bsp-compositor` asks this for each of a key's symbols (one per
    /// keyboard layout) to pick the one to feed.
    #[must_use]
    pub fn would_match(&self, event: &KeyEvent) -> bool {
        self.predict(event, false).matched
    }

    /// What [`Self::feed_with_replay`] would return for `event`, and what
    /// [`Self::release_could_fire`] would then say for the event's key and
    /// modifiers, without changing anything: a dry run of feeding a copy.
    ///
    /// The compositor asks this for a wheel turn that is not yet a whole
    /// notch: it decides whether the scrolling goes to the client as the
    /// notch it is part of would be decided.
    #[must_use]
    pub fn dry_run(&self, event: &KeyEvent) -> DryRun {
        let prediction = self.predict(event, false);
        DryRun {
            fed: prediction.fed,
            release_could_fire: self.release_could_fire_in(event.key, &event.modifiers, &prediction.after),
        }
    }

    /// What feeding `event` would do, from the current state or, `fresh`,
    /// from the state an abort leaves: the same decisions as
    /// [`Self::feed_with_replay`], made on [`Self::scan`]'s results without
    /// applying them.
    fn predict(&self, event: &KeyEvent, fresh: bool) -> Prediction {
        let (chained, locked) = if fresh { (false, false) } else { (self.chained, self.locked) };
        let unchanged = || After { fresh, steps: Vec::new(), chained, locked };
        if !fresh && self.ignores(event) {
            return Prediction { fed: Fed { outcome: Outcome::Pass, replay: false }, matched: false, after: unchanged() };
        }
        let scan = self.scan(event, fresh);
        let replay = scan.replay;
        if let Some(index) = scan.fired {
            let after = if chained && !locked { After::aborted() } else { After { fresh, steps: scan.steps, chained, locked } };
            return Prediction { fed: Fed { outcome: Outcome::Fire { index }, replay }, matched: true, after };
        }
        let locked_after = locked || scan.num_locked > 0;
        if !chained {
            let active = scan.num_active > 0;
            let outcome = if active { Outcome::Continue } else { Outcome::Pass };
            let after = After { fresh, steps: scan.steps, chained: active, locked: locked_after };
            return Prediction { fed: Fed { outcome, replay }, matched: scan.advanced, after };
        }
        if scan.num_active == 0 || is_abort(event) {
            // `feed_with_replay` aborts and retries from scratch.
            let retried = self.predict(event, true);
            let outcome = match retried.fed.outcome {
                Outcome::Pass if is_abort(event) => Outcome::Continue,
                outcome => outcome,
            };
            return Prediction { fed: Fed { outcome, replay: replay || retried.fed.replay }, matched: retried.matched, after: retried.after };
        }
        let after = After { fresh, steps: scan.steps, chained: true, locked: locked_after };
        Prediction { fed: Fed { outcome: Outcome::Continue, replay }, matched: scan.advanced, after }
    }

    /// Feeds one input event, advancing/resetting every chain's cursor
    /// and reporting the result.
    ///
    /// While a chain is in progress, `Escape` (sxhkd's `abort_chord`)
    /// aborts it and is swallowed, and a bare modifier press is
    /// ignored ([`Outcome::Pass`]) unless some chord is bound to that
    /// keysym: sxhkd only grabs chord keys, so it never sees modifiers.
    ///
    /// bspwm: `src/types.c` `find_hotkey()`.
    pub fn feed(&mut self, event: &KeyEvent) -> Outcome {
        self.feed_with_replay(event).outcome
    }

    /// [`Self::feed`], also reporting whether a `~` (replay) chord matched
    /// ([`Fed::replay`]).
    ///
    /// sxhkd: `src/types.c` `find_hotkey()` with its `replay_event`
    /// out-parameter, carried through the fresh retry after an abort as
    /// sxhkd's recursive call carries the same pointer.
    pub fn feed_with_replay(&mut self, event: &KeyEvent) -> Fed {
        if self.ignores(event) {
            return Fed { outcome: Outcome::Pass, replay: false };
        }
        let scan = self.scan(event, false);
        for &(idx, step) in &scan.steps {
            let Some(chain) = self.chains.get_mut(idx) else {
                continue;
            };
            match step {
                Step::Advance => chain.cursor += 1,
                Step::Reset => chain.cursor = 0,
                Step::Cycle => {
                    if let Some(cycle) = &mut chain.cycle {
                        let delay = cycle.delay;
                        cycle.delay = if delay == 0 { cycle.period.saturating_sub(1) } else { delay - 1 };
                    }
                }
            }
        }

        let replay = scan.replay;
        if let Some(idx) = scan.fired {
            if self.chained && !self.locked {
                self.abort_chain();
            }
            return Fed { outcome: Outcome::Fire { index: idx }, replay };
        }

        if scan.num_locked > 0 {
            self.locked = true;
        }

        if !self.chained {
            if scan.num_active > 0 {
                self.chained = true;
                Fed { outcome: Outcome::Continue, replay }
            } else {
                Fed { outcome: Outcome::Pass, replay }
            }
        } else if scan.num_active == 0 || is_abort(event) {
            // bspwm: `abort_chain(); return find_hotkey(...);` — every
            // chain just reset to head, so this re-evaluates `event`
            // as if nothing had been in progress; terminates in at
            // most one extra call, since `self.chained` is now false.
            //
            // A real, non-obvious consequence: the very keypress that
            // breaks a chain is retried fresh, not just swallowed — if
            // it also happens to match some other complete single-chord
            // hotkey (one the skip condition above was ignoring only
            // because a chain was in progress), that hotkey fires
            // immediately on this same keypress, matching bspwm.
            self.abort_chain();
            let retried = self.feed_with_replay(event);
            let outcome = match retried.outcome {
                // The abort key itself is consumed, not forwarded.
                Outcome::Pass if is_abort(event) => Outcome::Continue,
                outcome => outcome,
            };
            Fed { outcome, replay: replay || retried.replay }
        } else {
            Fed { outcome: Outcome::Continue, replay }
        }
    }

    /// Whether releasing `key` with `modifiers` held could fire or advance
    /// a release (`@`) chord in the current chain state: some chain that
    /// [`Self::feed`] would consider now expects, next, a release of `key`
    /// with exactly these modifiers. Changes nothing.
    ///
    /// The compositor asks this right after feeding a key or button press,
    /// and withholds the press from the client when it is true, so the
    /// release that fires the binding does not leave the client with a
    /// press it never sees released. sxhkd gets this for free from X11:
    /// `src/grab.c` `grab_chord()` grabs the key of every chord, release
    /// chords included, with `xcb_grab_key(..., XCB_GRAB_MODE_SYNC)`, and a
    /// passive key grab activates on the press, so the client sees neither
    /// the press nor the release.
    ///
    /// For a modifier key's own press or release, `modifiers` is the held
    /// set without the modifiers that key sets, as for
    /// [`Self::feed_with_replay`]: sxhkd's `parse_event()` (`src/parse.c`)
    /// takes a key's own modifiers (`modfield_from_keycode()`) out of a
    /// release's state, and X reports a press with the state from before the
    /// key. Which modifiers a key sets is read from the keymap by
    /// `bsp-compositor`.
    #[must_use]
    pub fn release_could_fire(&self, key: Key, modifiers: &HashSet<Modifier>) -> bool {
        let now = After { fresh: false, steps: Vec::new(), chained: self.chained, locked: self.locked };
        self.release_could_fire_in(key, modifiers, &now)
    }

    /// [`Self::release_could_fire`] in the state `after` describes.
    fn release_could_fire_in(&self, key: Key, modifiers: &HashSet<Modifier>, after: &After) -> bool {
        self.chains.iter().enumerate().any(|(idx, chain)| {
            let Some(tail) = chain.chords.len().checked_sub(1) else {
                return false;
            };
            let base = if after.fresh { 0 } else { chain.cursor };
            let cursor = match after.steps.iter().find(|(i, _)| *i == idx) {
                Some((_, Step::Advance)) => base + 1,
                Some((_, Step::Reset)) => 0,
                Some((_, Step::Cycle)) | None => base,
            };
            // `scan`'s skip rule: once chained only started chains count,
            // once locked only chains sitting at their tail.
            if (after.chained && cursor == 0) || (after.locked && cursor != tail) {
                return false;
            }
            chain.chords.get(cursor).is_some_and(|chord| {
                chord.on_release && chord.key == Some(key) && modifiers_match(&chord.modifiers, modifiers)
            })
        })
    }
}

/// bspwm: `abort_chord`, `src/sxhkd.c` (`ABORT_KEYSYM`, no modifiers).
fn is_abort(event: &KeyEvent) -> bool {
    event.pressed && event.key == Key::Keysym(Keysym::Escape) && event.modifiers.is_empty()
}

/// Whether `key` is a modifier key's symbol: Shift/Control/Alt/Meta/
/// Super/Hyper, Caps/Shift Lock, `Mode_switch`, `Num_Lock` and the ISO
/// level/group shifts, latches and locks. A chain in progress ignores a
/// bare one ([`Matcher::feed`]). `bsp-compositor` decides whether a key is
/// a modifier key from the keymap (the real modifiers it sets in the active
/// layout); it uses this only for a key that sets none, such as a layout
/// group key, which it still always hands to the focused client
/// (`crate::route`).
#[must_use]
pub fn is_modifier_key(key: Key) -> bool {
    let Key::Keysym(sym) = key else { return false };
    matches!(sym.raw(), 0xffe1..=0xffee | 0xff7e | 0xff7f | 0xfe01..=0xfe13)
}

fn same_event_type(chord: &Chord, event: &KeyEvent) -> bool {
    chord.on_release != event.pressed
}

fn chord_matches(chord: &Chord, event: &KeyEvent) -> bool {
    same_event_type(chord, event)
        && chord.key == Some(event.key)
        && modifiers_match(&chord.modifiers, &event.modifiers)
}

/// bspwm: `match_chord()`'s `c->modfield == XCB_MOD_MASK_ANY ||
/// c->modfield == modfield` — an exact bitmask match, not "at least
/// these modifiers": holding one extra, unrelated modifier breaks an
/// otherwise-matching chord. `any` is a wildcard only when it is the
/// chord's *entire* modifier list; combined with any other modifier it
/// just becomes one more required (and practically unmatchable, since
/// nothing ever "holds" the wildcard) modifier — a real, if obscure,
/// bspwm quirk, reproduced rather than smoothed over.
///
/// Both sides are run through [`Modifier::canonical`] first, so a chord
/// written `mod1 + x` matches a held set resolved as `alt` (or vice
/// versa) — see that function's doc comment for why that is necessary
/// for correctness, not just convenience.
///
/// The lock modifiers ([`Modifier::is_lock`]: `lock`, `mod2`) are taken
/// out of the held set first, as sxhkd takes them out of the event's
/// state before matching (`src/sxhkd.c` `key_button_event()`: `modfield
/// &= ~lockfield & MOD_STATE_FIELD`, `lockfield` being `num_lock |
/// caps_lock | scroll_lock` from `get_lock_fields()`). So Caps Lock and
/// Num Lock never break a chord, and a chord that names `lock` or `mod2`
/// itself never matches, exactly as in sxhkd (its `match_chord()`
/// compares the chord's `modfield`, which keeps the lock bit, with the
/// event's, which never has it).
pub(crate) fn modifiers_match(chord_modifiers: &[Modifier], held: &HashSet<Modifier>) -> bool {
    if chord_modifiers.len() == 1 && chord_modifiers[0] == Modifier::Any {
        return true;
    }
    let chord_set: HashSet<Modifier> = chord_modifiers.iter().map(|m| m.canonical()).collect();
    let held_set: HashSet<Modifier> = held.iter().filter(|m| !m.is_lock()).map(|m| m.canonical()).collect();
    chord_set == held_set
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::binding::parse_chain;

    fn mods(names: &[Modifier]) -> HashSet<Modifier> {
        names.iter().copied().collect()
    }

    fn press(chain: &str, held: &[Modifier]) -> KeyEvent {
        let chords = parse_chain(chain).unwrap();
        KeyEvent {
            key: chords[0].key.unwrap(),
            modifiers: mods(held),
            pressed: true,
        }
    }

    /// `would_match` agrees with what `feed` then does, and changes nothing.
    fn check(m: &mut Matcher, event: &KeyEvent, expect_match: bool) -> Outcome {
        assert_eq!(m.would_match(event), expect_match, "{event:?}");
        assert_eq!(m.would_match(event), expect_match, "asking twice changes nothing");
        let outcome = m.feed(event);
        assert_eq!(matches!(outcome, Outcome::Fire { .. }) || (expect_match && outcome == Outcome::Continue), expect_match, "{event:?} -> {outcome:?}");
        outcome
    }

    #[test]
    fn would_match_is_a_dry_run_of_feed() {
        let chains = vec![
            parse_chain("super + eacute").unwrap(),
            parse_chain("super + w ; 2").unwrap(),
            parse_chain("x").unwrap(),
        ];
        let mut m = Matcher::new(chains);
        // Modifiers count: `2` alone matches nothing at the start.
        assert!(!m.would_match(&press("2", &[])));
        assert!(!m.would_match(&press("super + 2", &[Modifier::Super])));
        assert!(m.would_match(&press("super + eacute", &[Modifier::Super])));
        // Starting a chain is a match.
        assert_eq!(check(&mut m, &press("super + w", &[Modifier::Super]), true), Outcome::Continue);
        // Chain position counts: now `2` alone matches. `super + eacute`
        // still does, through the fresh retry after it aborts the chain.
        assert!(m.would_match(&press("2", &[])));
        assert!(m.would_match(&press("super + eacute", &[Modifier::Super])), "aborts, then fires on the fresh retry");
        // A bare modifier mid-chain is ignored.
        assert!(!m.would_match(&press("Super_L", &[])));
        // A key that matches nothing aborts without a match.
        assert!(!m.would_match(&press("y", &[])));
        // ...but `x` aborts and fires on the retry.
        assert!(m.would_match(&press("x", &[])));
        assert_eq!(check(&mut m, &press("2", &[]), true), Outcome::Fire { index: 1 });
        // Escape mid-chain aborts and is swallowed: not a match.
        check(&mut m, &press("super + w", &[Modifier::Super]), true);
        assert_eq!(check(&mut m, &press("Escape", &[]), false), Outcome::Continue);
        // Release kind counts.
        let release = KeyEvent { pressed: false, ..press("x", &[]) };
        assert_eq!(check(&mut m, &release, false), Outcome::Pass);
        assert_eq!(check(&mut m, &press("x", &[]), true), Outcome::Fire { index: 2 });
    }

    #[test]
    fn would_match_is_false_for_a_key_a_locked_chain_only_swallows() {
        let mut m = Matcher::new(vec![parse_chain("super + r : h").unwrap()]);
        check(&mut m, &press("super + r", &[Modifier::Super]), true);
        assert_eq!(check(&mut m, &press("x", &[]), false), Outcome::Continue);
        assert_eq!(check(&mut m, &press("h", &[]), true), Outcome::Fire { index: 0 });
    }

    #[test]
    fn would_match_follows_command_cycles_without_stepping_them() {
        let chains = vec![parse_chain("super + c").unwrap(), parse_chain("super + c").unwrap()];
        let cycles = vec![Some(Cycle { delay: 0, period: 2 }), Some(Cycle { delay: 1, period: 2 })];
        let mut m = Matcher::with_cycles(chains, cycles);
        let event = press("super + c", &[Modifier::Super]);
        for _ in 0..3 {
            assert!(m.would_match(&event));
        }
        assert_eq!(m.feed(&event), Outcome::Fire { index: 0 });
        assert!(m.would_match(&event));
        assert_eq!(m.feed(&event), Outcome::Fire { index: 1 });
    }

    #[test]
    fn a_single_chord_fires_immediately_on_an_exact_match() {
        let chains = vec![parse_chain("super + w").unwrap()];
        let mut m = Matcher::new(chains);
        let event = press("super + w", &[Modifier::Super]);
        assert_eq!(m.feed(&event), Outcome::Fire { index: 0 });
    }

    #[test]
    fn an_extra_held_modifier_breaks_an_exact_match() {
        // bspwm requires the modifier state to match exactly.
        let chains = vec![parse_chain("super + w").unwrap()];
        let mut m = Matcher::new(chains);
        let event = press("super + w", &[Modifier::Super, Modifier::Shift]);
        assert_eq!(m.feed(&event), Outcome::Pass);
    }

    #[test]
    fn any_modifier_matches_regardless_of_what_is_held() {
        let chains = vec![parse_chain("any + w").unwrap()];
        let mut m = Matcher::new(chains);
        let event = press("super + w", &[Modifier::Super, Modifier::Shift]);
        assert_eq!(m.feed(&event), Outcome::Fire { index: 0 });
    }

    #[test]
    fn a_chord_written_mod1_matches_a_held_set_resolved_as_alt() {
        // `bsp-compositor::hotkeys::resolve_modifiers` resolves the live
        // keymap into `Mod1`/`Mod4`/`Mod5` directly (not `Alt`/`Super`/
        // `ModeSwitch`); `Modifier::canonical` is what makes a chord
        // still written the friendly way match that held set.
        let chains = vec![parse_chain("mod1 + w").unwrap()];
        let mut m = Matcher::new(chains);
        let event = press("mod1 + w", &[Modifier::Alt]);
        assert_eq!(m.feed(&event), Outcome::Fire { index: 0 });
    }

    #[test]
    fn a_chord_written_alt_matches_a_held_set_resolved_as_mod1() {
        let chains = vec![parse_chain("alt + w").unwrap()];
        let mut m = Matcher::new(chains);
        let event = press("alt + w", &[Modifier::Mod1]);
        assert_eq!(m.feed(&event), Outcome::Fire { index: 0 });
    }

    #[test]
    fn a_chord_written_mode_switch_matches_a_held_set_resolved_as_mod5() {
        let chains = vec![parse_chain("mode_switch + w").unwrap()];
        let mut m = Matcher::new(chains);
        let event = press("mode_switch + w", &[Modifier::Mod5]);
        assert_eq!(m.feed(&event), Outcome::Fire { index: 0 });
    }

    #[test]
    fn a_multi_chord_chain_advances_then_fires() {
        let chains = vec![parse_chain("super + w ; h").unwrap()];
        let mut m = Matcher::new(chains);
        let first = press("super + w", &[Modifier::Super]);
        assert_eq!(m.feed(&first), Outcome::Continue);
        let second = press("h", &[]);
        assert_eq!(m.feed(&second), Outcome::Fire { index: 0 });
    }

    #[test]
    fn a_non_matching_event_aborts_an_in_progress_chain() {
        let chains = vec![parse_chain("super + w ; h").unwrap()];
        let mut m = Matcher::new(chains);
        m.feed(&press("super + w", &[Modifier::Super]));
        let unrelated = press("x", &[]);
        assert_eq!(m.feed(&unrelated), Outcome::Pass);
    }

    #[test]
    fn an_unstarted_single_chord_hotkey_is_ignored_while_chained() {
        // A 3-chord chain so its second step (`y`) advances rather than
        // completes it, and a single-chord hotkey on that exact same
        // `y` — which would fire immediately on its own.
        let chains = vec![
            parse_chain("super + w ; y ; z").unwrap(),
            parse_chain("y").unwrap(),
        ];
        let mut m = Matcher::new(chains);
        m.feed(&press("super + w", &[Modifier::Super]));
        // `y` advances chain 0 (to expect `z`) rather than firing
        // chain 1, which is skipped entirely while chained.
        assert_eq!(m.feed(&press("y", &[])), Outcome::Continue);
        assert_eq!(m.feed(&press("z", &[])), Outcome::Fire { index: 0 });
    }

    #[test]
    fn a_locked_chord_keeps_firing_without_replaying_the_earlier_steps() {
        // "super + r : h" — the `:` sets the FIRST chord's lock_chain.
        let chains = vec![parse_chain("super + r : h").unwrap()];
        let mut m = Matcher::new(chains);
        m.feed(&press("super + r", &[Modifier::Super]));
        assert_eq!(m.feed(&press("h", &[])), Outcome::Fire { index: 0 });
        // Locked: fires again on `h` alone, no need to repeat `super + r`.
        assert_eq!(m.feed(&press("h", &[])), Outcome::Fire { index: 0 });
    }

    #[test]
    fn escape_leaves_a_locked_chain_and_is_consumed() {
        let chains = vec![parse_chain("super + r : h").unwrap()];
        let mut m = Matcher::new(chains);
        m.feed(&press("super + r", &[Modifier::Super]));
        // Locked: an unrelated key is swallowed, the chain stays open.
        assert_eq!(m.feed(&press("x", &[])), Outcome::Continue);
        assert_eq!(m.feed(&press("Escape", &[])), Outcome::Continue);
        // Left: unrelated keys reach the client again, `h` no longer fires.
        assert_eq!(m.feed(&press("x", &[])), Outcome::Pass);
        assert_eq!(m.feed(&press("h", &[])), Outcome::Pass);
    }

    #[test]
    fn escape_aborts_a_plain_chain() {
        let chains = vec![parse_chain("super + w ; h").unwrap()];
        let mut m = Matcher::new(chains);
        m.feed(&press("super + w", &[Modifier::Super]));
        assert_eq!(m.feed(&press("Escape", &[])), Outcome::Continue);
        assert_eq!(m.feed(&press("h", &[])), Outcome::Pass);
    }

    #[test]
    fn a_bare_modifier_press_does_not_reset_a_chain() {
        let chains = vec![parse_chain("super + r ; shift + h").unwrap()];
        let mut m = Matcher::new(chains);
        m.feed(&press("super + r", &[Modifier::Super]));
        assert_eq!(m.feed(&press("Shift_L", &[])), Outcome::Pass);
        assert_eq!(
            m.feed(&press("shift + h", &[Modifier::Shift])),
            Outcome::Fire { index: 0 }
        );
    }

    #[test]
    fn a_modifier_keysym_bound_in_a_chord_still_matches_in_a_chain() {
        let chains = vec![parse_chain("super + r ; Shift_L").unwrap()];
        let mut m = Matcher::new(chains);
        m.feed(&press("super + r", &[Modifier::Super]));
        assert_eq!(m.feed(&press("Shift_L", &[])), Outcome::Fire { index: 0 });
    }

    #[test]
    fn abort_chain_resets_progress() {
        let chains = vec![parse_chain("super + w ; h").unwrap()];
        let mut m = Matcher::new(chains);
        m.feed(&press("super + w", &[Modifier::Super]));
        m.abort_chain();
        // Back to needing `super + w` again, not `h`.
        assert_eq!(m.feed(&press("h", &[])), Outcome::Pass);
        assert_eq!(
            m.feed(&press("super + w", &[Modifier::Super])),
            Outcome::Continue
        );
    }

    #[test]
    fn release_bound_chord_does_not_match_a_press() {
        let chains = vec![parse_chain("super + @w").unwrap()];
        let mut m = Matcher::new(chains);
        assert_eq!(
            m.feed(&press("super + w", &[Modifier::Super])),
            Outcome::Pass
        );
    }

    #[test]
    fn release_bound_chord_matches_a_release() {
        let chords = parse_chain("super + @w").unwrap();
        let key = chords[0].key.unwrap();
        let chains = vec![chords];
        let mut m = Matcher::new(chains);
        let event = KeyEvent {
            key,
            modifiers: mods(&[Modifier::Super]),
            pressed: false,
        };
        assert_eq!(m.feed(&event), Outcome::Fire { index: 0 });
    }

    fn release(chain: &str, held: &[Modifier]) -> KeyEvent {
        KeyEvent { pressed: false, ..press(chain, held) }
    }

    #[test]
    fn replay_is_reported_for_a_fired_tilde_chord_only() {
        let mut m = Matcher::new(vec![parse_chain("super + ~w").unwrap(), parse_chain("super + x").unwrap()]);
        assert_eq!(m.feed_with_replay(&press("super + w", &[Modifier::Super])), Fed { outcome: Outcome::Fire { index: 0 }, replay: true });
        assert_eq!(m.feed_with_replay(&press("super + x", &[Modifier::Super])), Fed { outcome: Outcome::Fire { index: 1 }, replay: false });
        assert_eq!(m.feed_with_replay(&press("w", &[])), Fed { outcome: Outcome::Pass, replay: false });
    }

    #[test]
    fn replay_is_reported_for_a_chain_step_too() {
        // sxhkd sets `replay_event` for every matched chord, not only the last.
        let mut m = Matcher::new(vec![parse_chain("~super + w ; h").unwrap()]);
        assert_eq!(m.feed_with_replay(&press("super + w", &[Modifier::Super])), Fed { outcome: Outcome::Continue, replay: true });
        assert_eq!(m.feed_with_replay(&press("h", &[])), Fed { outcome: Outcome::Fire { index: 0 }, replay: false });
    }

    #[test]
    fn replay_survives_the_fresh_retry_after_an_abort() {
        let mut m = Matcher::new(vec![parse_chain("super + w ; h").unwrap(), parse_chain("~x").unwrap()]);
        m.feed(&press("super + w", &[Modifier::Super]));
        assert_eq!(m.feed_with_replay(&press("x", &[])), Fed { outcome: Outcome::Fire { index: 1 }, replay: true });
    }

    #[test]
    fn release_could_fire_sees_a_head_release_chord() {
        let m = Matcher::new(vec![parse_chain("super + @Return").unwrap()]);
        let key = press("Return", &[]).key;
        assert!(m.release_could_fire(key, &mods(&[Modifier::Super])));
        assert!(!m.release_could_fire(key, &mods(&[])), "modifiers must match exactly");
        assert!(!m.release_could_fire(press("a", &[]).key, &mods(&[Modifier::Super])));
        // A press chord on the same key is not a release chord.
        let m = Matcher::new(vec![parse_chain("super + Return").unwrap()]);
        assert!(!m.release_could_fire(key, &mods(&[Modifier::Super])));
    }

    #[test]
    fn release_could_fire_follows_the_chain_in_progress() {
        let mut m = Matcher::new(vec![parse_chain("super + w ; @h").unwrap(), parse_chain("@h").unwrap()]);
        let h = press("h", &[]).key;
        // Before the chain: only the single-chord `@h` counts.
        assert!(m.release_could_fire(h, &mods(&[])));
        assert_eq!(m.feed(&press("super + w", &[Modifier::Super])), Outcome::Continue);
        // Chained: the started chain's `@h` counts (the unstarted one is skipped).
        assert!(m.release_could_fire(h, &mods(&[])));
        assert!(!m.release_could_fire(h, &mods(&[Modifier::Shift])));
        // The press of `h` keeps the chain (it waits for a release) and the
        // release fires it.
        assert_eq!(m.feed(&press("h", &[])), Outcome::Continue);
        assert_eq!(m.feed(&release("h", &[])), Outcome::Fire { index: 0 });
    }

    #[test]
    fn chords_naming_lock_or_mod2_never_match_and_locks_never_break_a_chord() {
        // sxhkd strips `num_lock | caps_lock | scroll_lock` from the event.
        let mut m = Matcher::new(vec![parse_chain("lock + a").unwrap(), parse_chain("mod2 + b").unwrap(), parse_chain("super + c").unwrap()]);
        assert_eq!(m.feed(&press("a", &[Modifier::Lock])), Outcome::Pass);
        assert_eq!(m.feed(&press("a", &[])), Outcome::Pass);
        assert_eq!(m.feed(&press("b", &[Modifier::Mod2])), Outcome::Pass);
        assert_eq!(m.feed(&press("super + c", &[Modifier::Super, Modifier::Lock, Modifier::Mod2])), Outcome::Fire { index: 2 });
        let m = Matcher::new(vec![parse_chain("lock + @a").unwrap()]);
        assert!(!m.release_could_fire(press("a", &[]).key, &mods(&[Modifier::Lock])));
        // `any` still matches whatever is held.
        let mut m = Matcher::new(vec![parse_chain("any + a").unwrap()]);
        assert_eq!(m.feed(&press("a", &[Modifier::Lock])), Outcome::Fire { index: 0 });
    }

    #[test]
    fn button_chords_match_button_events() {
        let mut m = Matcher::new(vec![parse_chain("super + button1").unwrap(), parse_chain("super + @button3").unwrap(), parse_chain("button8 ; button9").unwrap()]);
        let ev = |b: u8, held: &[Modifier], pressed: bool| KeyEvent { key: Key::Button(b), modifiers: mods(held), pressed };
        assert!(m.binds(Key::Button(1)) && m.binds(Key::Button(3)) && m.binds(Key::Button(9)));
        assert!(!m.binds(Key::Button(2)));
        assert_eq!(m.feed(&ev(1, &[Modifier::Super], true)), Outcome::Fire { index: 0 });
        assert_eq!(m.feed(&ev(1, &[], true)), Outcome::Pass);
        assert_eq!(m.feed(&ev(3, &[Modifier::Super], true)), Outcome::Pass);
        assert!(m.release_could_fire(Key::Button(3), &mods(&[Modifier::Super])));
        assert_eq!(m.feed(&ev(3, &[Modifier::Super], false)), Outcome::Fire { index: 1 });
        assert_eq!(m.feed(&ev(8, &[], true)), Outcome::Continue);
        assert_eq!(m.feed(&ev(8, &[], false)), Outcome::Continue, "the release waits, as for keys");
        assert_eq!(m.feed(&ev(9, &[], true)), Outcome::Fire { index: 2 });
    }

    #[test]
    fn dry_run_tells_what_feeding_would_do_and_changes_nothing() {
        let mut m = Matcher::new(vec![parse_chain("super + w ; @h").unwrap(), parse_chain("~x").unwrap(), parse_chain("@button4").unwrap()]);
        let w = press("super + w", &[Modifier::Super]);
        // Starting a chain whose next chord is a release of `h`: after it, a
        // release of `w` could not fire, of `h` could.
        let dry = m.dry_run(&w);
        assert_eq!(dry, DryRun { fed: Fed { outcome: Outcome::Continue, replay: false }, release_could_fire: false });
        assert_eq!(m.dry_run(&w), dry, "nothing changed");
        assert_eq!(m.feed_with_replay(&w), dry.fed);
        let h = press("h", &[]);
        assert_eq!(m.dry_run(&h), DryRun { fed: Fed { outcome: Outcome::Continue, replay: false }, release_could_fire: true });
        // A press of `x` keeps the chain (it waits for a release); its
        // release aborts it, and the fresh retry matches nothing.
        assert_eq!(m.dry_run(&press("x", &[])).fed, Fed { outcome: Outcome::Continue, replay: false });
        assert_eq!(m.dry_run(&release("x", &[])), DryRun { fed: Fed { outcome: Outcome::Pass, replay: false }, release_could_fire: false });
        // Escape aborts: afterwards the chain's `@h` no longer counts.
        let escape = m.dry_run(&press("Escape", &[]));
        assert_eq!(escape.fed.outcome, Outcome::Continue);
        m.abort_chain();
        // A wheel notch only a release chord binds.
        let wheel = KeyEvent { key: Key::Button(4), modifiers: mods(&[]), pressed: true };
        assert_eq!(m.dry_run(&wheel), DryRun { fed: Fed { outcome: Outcome::Pass, replay: false }, release_could_fire: true });
    }

    #[test]
    fn modifier_key_symbols() {
        let key = |name: &str| press(name, &[]).key;
        for name in ["Super_L", "Super_R", "Shift_R", "Control_L", "Alt_L", "Meta_L", "Hyper_L", "ISO_Level3_Shift", "ISO_Level5_Shift", "Num_Lock", "Caps_Lock", "ISO_Next_Group", "Mode_switch"] {
            assert!(is_modifier_key(key(name)), "{name}");
        }
        assert!(!is_modifier_key(key("a")));
        assert!(!is_modifier_key(key("BackSpace")));
        assert!(!is_modifier_key(Key::Button(1)));
    }

    #[test]
    fn an_empty_chain_never_matches_and_never_panics() {
        let chains = vec![Vec::new()];
        let mut m = Matcher::new(chains);
        assert_eq!(
            m.feed(&press("super + w", &[Modifier::Super])),
            Outcome::Pass
        );
    }
}
