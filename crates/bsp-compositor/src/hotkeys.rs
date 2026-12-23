//! Loads sxhkdrc at startup and drives `bsp-hotkeys`' chord matcher from
//! real keyboard events, dispatching a completed chain either straight
//! into `bsp-ipc`'s executor (`bsp_hotkeys::dispatch::Dispatch::InlineBspc`)
//! or as a spawned `sh -c` (`Dispatch::Shell`) — `docs/bsp-hotkeys.md`'s
//! "Binding execution".
//!
//! bspwm's sxhkd is a separate process reading X11 key-grab events; here
//! it is this module, reading every keyboard event Smithay's seat
//! delivers (`crate::input::process_input_event`) before deciding
//! whether to forward it to the focused client.

use std::collections::HashSet;

use smithay::input::keyboard::{FilterResult, KeysymHandle, ModifiersState};

use bsp_hotkeys::binding::{Key, Modifier};
use bsp_hotkeys::config::{Bindings, LoadedHotkey};
use bsp_hotkeys::dispatch::{Dispatch, Job};
use bsp_hotkeys::matcher::{Fed, KeyEvent, Outcome};
use bsp_hotkeys::route::{self, Route};

use crate::state::{Backend, State};

/// Reads and parses sxhkdrc (`$XDG_CONFIG_HOME/sxhkd/sxhkdrc`, or
/// `$HOME/.config/sxhkd/sxhkdrc`), returning every hotkey and every
/// gesture/switch binding it names, in file order
/// (`bsp_hotkeys::config::load_bindings`). Returns no bindings (not an
/// error) if the path can't be resolved or the file doesn't exist — bspwm-rs still runs with no
/// hotkeys configured, same as sxhkd would with a missing config (it
/// just never matches anything).
///
/// Then does the same with the machine's own file, `bspwm-rs/sxhkdrc` in the
/// same directory, and adds its bindings.
///
/// bspwm's sxhkd: `src/sxhkd.c` `main()`'s config-path resolution plus
/// `load_config()`.
#[must_use]
pub fn init() -> Bindings {
    let xdg_config_home = std::env::var("XDG_CONFIG_HOME").ok();
    let home = std::env::var("HOME").ok();
    let Some(path) = bsp_hotkeys::config::resolve_path(xdg_config_home.as_deref(), home.as_deref())
    else {
        tracing::warn!("no XDG_CONFIG_HOME/HOME: sxhkdrc disabled");
        return Bindings::default();
    };
    let mut bindings = read_bindings(&path);
    let machine = bsp_hotkeys::config::resolve_machine_path(xdg_config_home.as_deref(), home.as_deref());
    // Most setups have no such file; only one that is there is worth a log line.
    if let Some(machine) = machine.filter(|p| p.exists()) {
        let own = read_bindings(&machine);
        bindings.hotkeys.extend(own.hotkeys);
        bindings.triggers.extend(own.triggers);
    }
    bindings
}

/// The bindings of one file; none if it cannot be read.
fn read_bindings(path: &std::path::Path) -> Bindings {
    let contents = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            tracing::info!(path = %path.display(), "no sxhkdrc loaded: {err}");
            return Bindings::default();
        }
        Err(err) => {
            tracing::warn!(path = %path.display(), "sxhkdrc not read, no hotkeys: {err}");
            return Bindings::default();
        }
    };
    let (contents, bad_lines) = decode(contents);
    if !bad_lines.is_empty() {
        tracing::warn!(path = %path.display(), lines = ?bad_lines, "sxhkdrc has bytes that are not UTF-8; each is read as U+FFFD");
    }
    let bindings = bsp_hotkeys::config::load_bindings(&contents);
    tracing::info!(
        path = %path.display(),
        count = bindings.hotkeys.len(),
        triggers = bindings.triggers.len(),
        "loaded sxhkdrc"
    );
    for hotkey in bindings.hotkeys.iter().filter(|h| names_lock_modifier(h)) {
        tracing::warn!(
            command = %hotkey.command,
            "a chord names `lock` or `mod2`; like sxhkd, which removes Caps Lock and Num Lock from every event before matching, this hotkey never fires"
        );
    }
    bindings
}

/// An sxhkdrc as text, and the numbers (from 1) of the lines that are not
/// valid UTF-8. Their bad bytes become U+FFFD, so one of them (a comment in
/// Latin-1, say) costs at most its own binding, not every hotkey. sxhkd reads
/// bytes and never looks at the encoding (`src/parse.c` `load_config()`).
fn decode(bytes: Vec<u8>) -> (String, Vec<usize>) {
    match String::from_utf8(bytes) {
        Ok(text) => (text, Vec::new()),
        Err(err) => {
            let lines = err.as_bytes().split(|b| *b == b'\n').zip(1..);
            let bad = lines.filter(|(line, _)| std::str::from_utf8(line).is_err()).map(|(_, number)| number).collect();
            (String::from_utf8_lossy(err.as_bytes()).into_owned(), bad)
        }
    }
}

/// Whether some chord of `hotkey` names a lock modifier (`lock`, `mod2`),
/// which makes it a hotkey that never fires
/// (`bsp_hotkeys::binding::Modifier::is_lock`).
fn names_lock_modifier(hotkey: &LoadedHotkey) -> bool {
    hotkey.chords.iter().any(|c| c.modifiers.iter().any(|m| m.is_lock()))
}

/// Re-reads sxhkdrc from scratch and replaces `state.hotkeys`/
/// `state.hotkey_matcher` and `state.triggers` (and `state.trigger_matcher`'s
/// bindings) outright — not merged with the old set. A gesture in progress
/// keeps its swallow-or-forward decision to its end
/// (`TriggerMatcher::set_bindings`).
///
/// bspwm's sxhkd: `SIGUSR1` (`src/sxhkd.c` `hold()` sets `reload`,
/// consumed by the main loop's `reload_cmd()`: `cleanup()` (frees every
/// existing hotkey) then `load_config()` again). Rebuilding a fresh
/// `Matcher` here has the same "old hotkeys are gone" effect and also
/// resets `chained`/`locked` mode, which sxhkd's own `cleanup()` leaves
/// dangling if a chain happened to be mid-progress at reload time — a
/// safe improvement, not a deviation worth its own `docs/design.md`
/// row (internal state, not observable protocol behavior).
pub fn reload<Bd: Backend + 'static>(state: &mut State<Bd>) {
    let bindings = init();
    state.hotkeys_as_loaded = bindings.clone();
    let Bindings { hotkeys, triggers } = bindings;
    state.hotkeys = hotkeys;
    state.triggers = triggers;
    canonicalize_virtual_modifiers(state);
}

/// The seat keymap changed (`bspc input keyboard --layout ...`, or a seat
/// keyboard created late): forgets what each key sets
/// (`State::hotkey_key_mods`, [`KeyModsCache`]) and resolves `Hyper`/`Meta` again in the bindings
/// as loaded (`State::hotkeys_as_loaded`) against the new keymap, as
/// [`canonicalize_virtual_modifiers`] does, without reading sxhkdrc again.
/// The matchers are rebuilt, which ends a chain in progress and restarts
/// command cycles, only if that changed a binding.
pub fn keymap_changed<Bd: Backend + 'static>(state: &mut State<Bd>) {
    // What each key sets is read from the keymap again on its next press.
    state.hotkey_key_mods.clear();
    state.hotkey_repeat.stop();
    if state.seat.get_keyboard().is_none() {
        return;
    }
    let (hyper, meta) = crate::virtual_keyboard::seat_hyper_meta(state);
    let Bindings { mut hotkeys, mut triggers } = state.hotkeys_as_loaded.clone();
    let chord_modifiers = hotkeys.iter_mut().flat_map(|h| h.chords.iter_mut()).flat_map(|c| c.modifiers.iter_mut());
    let trigger_modifiers = triggers.iter_mut().flat_map(|t| t.modifiers.iter_mut());
    for m in chord_modifiers.chain(trigger_modifiers) {
        let real = match *m {
            Modifier::Hyper => hyper,
            Modifier::Meta => meta,
            _ => None,
        };
        if let Some(real) = real {
            *m = real;
        }
    }
    if hotkeys == state.hotkeys && triggers == state.triggers {
        return;
    }
    state.hotkeys = hotkeys;
    state.triggers = triggers;
    state.hotkey_matcher = build_matcher(&state.hotkeys);
    state.trigger_matcher.set_bindings(&state.triggers);
}

/// Builds a fresh [`bsp_hotkeys::matcher::Matcher`] over `hotkeys`'
/// chains and command cycles, in order — shared by `State::new` and
/// [`reload`] so both build it the same way.
#[must_use]
pub fn build_matcher(hotkeys: &[LoadedHotkey]) -> bsp_hotkeys::matcher::Matcher {
    bsp_hotkeys::matcher::Matcher::from_hotkeys(hotkeys)
}

/// A `KeyboardHandle::input` filter: feeds `bsp-hotkeys`' matcher and
/// either intercepts the event or forwards it to the focused client, by the
/// pairing rule of `bsp_hotkeys::route`:
///
/// - A press is intercepted when the matcher used it (a chain started,
///   advanced or fired) without `~`, or when a release (`@`) chord could
///   fire on its release (`Matcher::release_could_fire`) — `super +
///   @Return` withholds the press of Return, or the client would see Return
///   held down and auto-repeat it. A `~` chord runs its command and forwards
///   the press (`route::press_route`).
/// - A release goes where its press went (`State::hotkey_keys`, by keycode),
///   even if sxhkdrc was reloaded, the session locked, the keymap changed or
///   the chain was aborted in between, and is fed to the matcher only when
///   its press was intercepted (or was never seen): the client never gets
///   half of a key press.
/// - A modifier key — one that sets, latches or locks a real modifier in
///   the active layout, read from the keymap for its keycode ([`KeyMods`],
///   [`KeyModsCache`], [`prepare_key`]) — is always forwarded, both halves,
///   or the client would miss the `wl_keyboard.modifiers` update that goes
///   out with it. Its press and release are still fed to the matcher, the
///   release when an ordinary key's would be
///   (`route::Pairing::press_modifier`), so `@Super_L`, `Super_L` and chains
///   still fire. Both are matched with the held modifiers minus the ones
///   the key itself sets ([`match_modifiers`]): Smithay has already applied
///   the key to the modifier state when this runs, while sxhkd sees a press
///   with the state from before the key and takes the key's own modifiers,
///   from the X modifier map, out of a release (`src/parse.c`
///   `parse_event()`, `modfield_from_keycode()`). So `@Super_L` fires on a
///   tap of Super (also after `super + a` in between, as in sxhkd),
///   `super + @Super_L` never fires, as in sxhkd, and `@Caps_Lock` fires
///   under `caps:ctrl_modifier` (the key sets `control`). A key that is a
///   modifier only in another layout is an ordinary key here.
///
/// bspwm's sxhkd: matches `filter`'s role in Smithay's own `input()` to
/// `find_hotkey()`'s call site in `src/sxhkd.c` `key_button_event()`, and
/// the pairing to X11's passive key grabs (`src/grab.c`
/// `grab_key_button_checked()`), which take a press and its release
/// together.
///
/// Matches on one of the key's level-0 (unshifted) symbols, picked by
/// [`pick_keysym`] from [`order_candidates`] (with one layout, simply that
/// layout's, as before; for a modifier key, the active layout's) — not `modified_sym()` (which would fold the
/// currently-held Shift/AltGr into the symbol itself). This is
/// deliberate, not an oversight: bspwm's sxhkd always reads column 0
/// too (`parse_event()`: `xcb_key_symbols_get_keysym(symbols, keycode,
/// 0)`), letting `match_chord()` compare that fixed symbol *and* the
/// live modifier state as two independent conditions — exactly what
/// `mods` (below) is for. Matching on the shift-resolved symbol instead
/// would make a config line like `super + shift + a` unmatchable: the
/// held Shift would turn the incoming symbol into `A`, which nothing
/// parsed from the literal chord text `a` would ever equal (found live,
/// testing this very binding).
pub fn filter<Bd: Backend + 'static>(
    state: &mut State<Bd>,
    mods: &ModifiersState,
    keysym: KeysymHandle<'_>,
    pressed: bool,
) -> FilterResult<()> {
    // The focused client asked for shortcuts to be suspended
    // (`zwp_keyboard_shortcuts_inhibit`), or the session is locked: nothing
    // is fed to the matcher. The emergency quit key and VT switching are
    // checked before this filter runs, so they still work. A release still
    // follows its press.
    let blocked = hotkeys_blocked(state);
    let code = keysym.raw_code().raw();
    let active = keysym.raw_syms().first().copied().unwrap_or(xkbcommon::xkb::Keysym::NoSymbol);
    let own = state.hotkey_key_mods.lookup(keysym.xkb(), &[code]).first().copied().unwrap_or_default();
    let elsewhere = if pressed && !own.is_empty() { held_elsewhere(state, keysym.xkb(), code) } else { KeyMods::NONE };
    let key = prepare_key(active, || key_candidates(&keysym), own, elsewhere, resolve_modifiers(mods), pressed);
    tracing::trace!(candidates = ?key.candidates, modifiers = ?key.modifiers, ?own, pressed, "hotkey filter");
    let (route, fired) =
        route_key(&mut state.hotkey_matcher, &mut state.hotkey_keys, code, &key.candidates, &key.modifiers, pressed, blocked, key.modifier_key);
    // Another key, a changed modifier or its own release ends a held hotkey.
    if pressed || key.modifier_key || state.hotkey_repeat.holds(code) {
        state.hotkey_repeat.stop();
    }
    if let Some(index) = fired {
        // Before it runs: a command that reloads the sxhkdrc ends the repeat.
        if pressed && !key.modifier_key {
            start_repeat(state, keysym.raw_code(), key, index);
        }
        run(state, index);
    }
    match route {
        Route::Forward => FilterResult::Forward,
        Route::Swallow => FilterResult::Intercept(()),
    }
}

/// The hotkey whose key is held down (`State::hotkey_repeat`), which runs
/// again at the seat keyboard's repeat rate ([`start_repeat`], [`repeat`]).
#[derive(Debug, Default)]
pub struct HotkeyRepeat {
    held: Option<HeldHotkey>,
    /// The id given to the last hold, so a timer can tell its own from a later one.
    last_id: u64,
}

/// One held hotkey: what its key press was fed to the matcher as.
#[derive(Debug)]
struct HeldHotkey {
    id: u64,
    /// The keycode.
    code: u32,
    key: PreparedKey,
    /// The chain that fired. Hotkeys that share it are one command cycle.
    chords: Vec<bsp_hotkeys::binding::Chord>,
}

impl HotkeyRepeat {
    /// Ends the repeat; its timer finds out and goes away.
    pub fn stop(&mut self) {
        self.held = None;
    }

    /// Whether `code` is the key held.
    fn holds(&self, code: u32) -> bool {
        self.held.as_ref().is_some_and(|held| held.code == code)
    }

    /// Whether the hold `id` is still the current one.
    fn is_current(&self, id: u64) -> bool {
        self.held.as_ref().is_some_and(|held| held.id == id)
    }

    /// Records a new hold and returns its id.
    fn hold(&mut self, code: u32, key: PreparedKey, chords: Vec<bsp_hotkeys::binding::Chord>) -> u64 {
        self.last_id = self.last_id.wrapping_add(1);
        self.held = Some(HeldHotkey { id: self.last_id, code, key, chords });
        self.last_id
    }
}

/// The hotkey at `index` fired on the press of `code`: arms the timer that
/// runs it again while the key is held, after the seat keyboard's repeat delay
/// and then at its rate (`bspc input keyboard -r RATE DELAY`). Not for a key
/// the keymap says does not repeat, nor with a rate of 0.
///
/// sxhkd has no code for this: the X server sends a held key's `KeyPress`
/// again and again, and `key_button_event()` (`src/sxhkd.c`) runs the hotkey
/// for each.
fn start_repeat<Bd: Backend + 'static>(state: &mut State<Bd>, code: smithay::input::keyboard::Keycode, key: PreparedKey, index: usize) {
    use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
    use std::time::Duration;
    let Some(keyboard) = state.seat.get_keyboard() else {
        return;
    };
    let (rate, delay) = keyboard.repeat_info();
    let Some(rate) = u32::try_from(rate).ok().filter(|rate| *rate > 0) else {
        return;
    };
    if !keyboard.key_repeats(code) {
        return;
    }
    let Some(chords) = state.hotkeys.get(index).map(|hotkey| hotkey.chords.clone()) else {
        return;
    };
    let interval = (Duration::from_secs(1) / rate).max(Duration::from_millis(1));
    let delay = Duration::from_millis(u64::try_from(delay).unwrap_or(0));
    let id = state.hotkey_repeat.hold(code.raw(), key, chords);
    let timer = state.handle.insert_source(Timer::from_duration(delay), move |_, _, state| {
        if repeat(state, id) {
            TimeoutAction::ToDuration(interval)
        } else {
            TimeoutAction::Drop
        }
    });
    if let Err(err) = timer {
        tracing::warn!("a held hotkey will not repeat: {err}");
        state.hotkey_repeat.stop();
    }
}

/// One turn of the hold `id`: runs its hotkey again, or the next one of its
/// command cycle. Returns whether to go on: not once the key is up, the
/// modifiers differ, hotkeys are off ([`hotkeys_blocked`]) or the press would
/// no longer fire it ([`fire_again`]). The turn is skipped while a synchronous
/// (`;`) command runs, or the repeats queued behind it would still run after
/// the key is let go.
fn repeat<Bd: Backend + 'static>(state: &mut State<Bd>, id: u64) -> bool {
    // As before a key press: what the last command changed is in place.
    crate::shell::run_deferred_sync(state);
    if !state.hotkey_repeat.is_current(id) {
        return false;
    }
    let blocked = hotkeys_blocked(state);
    let modifiers = held_modifiers(state);
    let pressed = state.seat.get_keyboard().map(|k| k.pressed_keys()).unwrap_or_default();
    let fired = match &state.hotkey_repeat.held {
        Some(held) if !blocked && modifiers == held.key.modifiers && pressed.iter().any(|k| k.raw() == held.code) => {
            if state.hotkey_commands.waiting().is_some() {
                return true;
            }
            fire_again(&mut state.hotkey_matcher, &state.hotkeys, held)
        }
        _ => None,
    };
    let Some(index) = fired else {
        state.hotkey_repeat.stop();
        return false;
    };
    state.backend_data.queue_redraw();
    run(state, index);
    // The command may have ended it (a reload, a new keymap).
    state.hotkey_repeat.is_current(id)
}

/// Feeds the held key's press to the matcher again if that fires the chain it
/// fired before, and returns the hotkey to run. Otherwise nothing is fed: the
/// `h` that ended `super + r ; h` starts nothing else while it is held, unlike
/// that of `super + r : h`, whose chain is still open.
fn fire_again(matcher: &mut bsp_hotkeys::matcher::Matcher, hotkeys: &[LoadedHotkey], held: &HeldHotkey) -> Option<usize> {
    let event_for = |sym| KeyEvent { key: Key::Keysym(sym), modifiers: held.key.modifiers.clone(), pressed: true };
    let event = event_for(pick_keysym(&held.key.candidates, |sym| matcher.would_match(&event_for(sym)))?);
    let index = fired_index(Some(matcher.dry_run(&event).fed))?;
    if hotkeys.get(index)?.chords != held.chords {
        return None;
    }
    fired_index(Some(matcher.feed_with_replay(&event)))
}

/// [`filter`]'s decision, without the compositor: feeds the key (as the
/// candidate symbol [`pick_keysym`] picks; a key with no symbol is not fed)
/// with `modifiers` (already [`match_modifiers`]' set for a modifier key)
/// unless `blocked`, records or looks up where its press went in `pairing`
/// (by `code`, the keycode), and returns where the event goes and the
/// hotkey it fired, for the caller to run. A `modifier_key`'s press is
/// always forwarded (`route::Pairing::press_modifier`), and so is its
/// release unless its press was recorded otherwise.
#[allow(clippy::too_many_arguments)]
fn route_key(
    matcher: &mut bsp_hotkeys::matcher::Matcher,
    pairing: &mut route::Pairing,
    code: u32,
    candidates: &[xkbcommon::xkb::Keysym],
    modifiers: &HashSet<Modifier>,
    pressed: bool,
    blocked: bool,
    modifier_key: bool,
) -> (Route, Option<usize>) {
    let feed_key = |matcher: &mut bsp_hotkeys::matcher::Matcher| {
        let event_for = |sym| KeyEvent { key: Key::Keysym(sym), modifiers: modifiers.clone(), pressed };
        let sym = pick_keysym(candidates, |sym| matcher.would_match(&event_for(sym)))?;
        Some(matcher.feed_with_replay(&event_for(sym)))
    };
    let fed = if blocked {
        None
    } else if pressed || pairing.feeds_release(code) {
        feed_key(matcher)
    } else {
        None
    };
    let route = if pressed {
        let release_bound = !blocked
            && candidates.iter().any(|sym| matcher.release_could_fire(Key::Keysym(*sym), modifiers));
        let taken = route::press_route(fed, release_bound);
        if modifier_key {
            pairing.press_modifier(code, taken)
        } else {
            pairing.press(code, taken)
        }
    } else if modifier_key {
        pairing.release(code).unwrap_or(Route::Forward)
    } else {
        route::release_route(pairing.release(code), fed)
    };
    (route, fired_index(fed))
}

/// What [`filter`] feeds a key as ([`prepare_key`]).
#[derive(Debug, Clone, PartialEq, Eq)]
struct PreparedKey {
    /// The symbols the key may be fed as, in [`pick_keysym`]'s order.
    candidates: Vec<xkbcommon::xkb::Keysym>,
    /// The held modifiers it is matched with.
    modifiers: HashSet<Modifier>,
    /// Whether it is always forwarded (`route::Pairing::press_modifier`).
    modifier_key: bool,
}

/// [`filter`]'s view of a key, without the compositor. `active` is the key's
/// level-0 symbol in the active layout, `candidates` its symbols over every
/// layout ([`key_candidates`], only called when needed), `own` the real
/// modifiers the key itself sets in the active layout ([`key_mods_in`]),
/// `elsewhere` those another held key sets ([`held_elsewhere`]; only looked
/// at on a press), `held` the seat's modifiers with the key already applied
/// ([`resolve_modifiers`]).
///
/// A key is a modifier key when it sets, latches or locks a real modifier
/// in the active layout (`own` is not empty: Shift, Control, Alt, Super,
/// AltGr, Caps Lock, Num Lock, and any key the keymap maps to a modifier,
/// such as Caps Lock under `caps:ctrl_modifier`), whatever its symbols in
/// the other layouts are; also, as before, when its active-layout symbol is
/// one the matcher treats as a modifier (`bsp_hotkeys::matcher::
/// is_modifier_key`) while it sets none: the layout-group keys
/// (`ISO_Next_Group`, a `grp:` toggle) and the like. A modifier key is always
/// forwarded, fed as its active-layout symbol only (another layout's symbol
/// for the same key must not fire a binding the client also gets), and
/// matched without its own modifiers ([`match_modifiers`]). Any other key
/// is fed as one of `candidates` with `held` as it is. With one layout the
/// candidates are that layout's symbol either way.
fn prepare_key(
    active: xkbcommon::xkb::Keysym,
    candidates: impl FnOnce() -> Vec<xkbcommon::xkb::Keysym>,
    own: KeyMods,
    elsewhere: KeyMods,
    held: HashSet<Modifier>,
    pressed: bool,
) -> PreparedKey {
    let modifier_key = !own.is_empty() || bsp_hotkeys::matcher::is_modifier_key(Key::Keysym(active));
    if !modifier_key {
        return PreparedKey { candidates: candidates(), modifiers: held, modifier_key };
    }
    PreparedKey {
        candidates: order_candidates(active, active, active),
        modifiers: match_modifiers(held, own, pressed, elsewhere),
        modifier_key,
    }
}

/// The real modifiers (`Shift`, `Lock`, `Control`, `Mod1`..`Mod5`) a key
/// sets, latches or locks when pressed in one layout, read from the keymap
/// ([`key_mods_in`]): what sxhkd reads from the X modifier map for a keycode
/// (`src/parse.c` `modfield_from_keycode()`). Empty for a key that is not a
/// modifier key (a layout-group key included). A bit set in
/// [`REAL_MODIFIERS`] order.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct KeyMods(u8);

impl KeyMods {
    /// No modifier.
    pub const NONE: Self = Self(0);

    /// Whether the key sets no real modifier.
    #[must_use]
    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// The modifiers set in `self` or `other`.
    #[must_use]
    pub fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Whether `m` (a real modifier, or an alias of one: `alt`, `super`,
    /// `mode_switch`) is set.
    #[must_use]
    pub fn contains(self, m: Modifier) -> bool {
        let m = m.canonical();
        self.iter().any(|own| own == m)
    }

    /// The modifiers set, as `Modifier::Shift`/`Lock`/`Control`/`Mod1`..`Mod5`.
    pub fn iter(self) -> impl Iterator<Item = Modifier> {
        REAL_MODIFIERS.iter().enumerate().filter(move |(i, _)| self.0 & (1u8 << i) != 0).map(|(_, (_, m))| *m)
    }
}

/// The eight real modifiers by their fixed xkb names, in [`KeyMods`]' bit
/// order.
const REAL_MODIFIERS: [(&str, Modifier); 8] = [
    ("Shift", Modifier::Shift),
    ("Lock", Modifier::Lock),
    ("Control", Modifier::Control),
    ("Mod1", Modifier::Mod1),
    ("Mod2", Modifier::Mod2),
    ("Mod3", Modifier::Mod3),
    ("Mod4", Modifier::Mod4),
    ("Mod5", Modifier::Mod5),
];

/// The [`KeyMods`] of keycode `code` in layout `layout` of `keymap`: a
/// scratch `xkb::State` with that layout locked and no modifier, the key
/// pressed (`State::update_key`), and every real modifier that became
/// depressed, latched or locked. This is the keymap's own answer for the
/// key's actions in that layout (`SetMods`, `LatchMods`, `LockMods` from
/// the modifier map and the compat interprets), not a guess from its
/// symbol, as [`real_bit_for`] probes a virtual modifier.
fn key_mods_in(keymap: &xkbcommon::xkb::Keymap, code: u32, layout: u32) -> KeyMods {
    use xkbcommon::xkb;
    let mut scratch = xkb::State::new(keymap);
    scratch.update_mask(0, 0, 0, 0, 0, layout);
    scratch.update_key(xkb::Keycode::new(code), xkb::KeyDirection::Down);
    let mask = scratch.serialize_mods(xkb::STATE_MODS_DEPRESSED | xkb::STATE_MODS_LATCHED | xkb::STATE_MODS_LOCKED);
    let mut bits = 0u8;
    for (i, (name, _)) in REAL_MODIFIERS.iter().enumerate() {
        let index = keymap.mod_get_index(name);
        if index != xkb::MOD_INVALID && 1u32.checked_shl(index).is_some_and(|bit| mask & bit != 0) {
            bits |= 1u8 << i;
        }
    }
    KeyMods(bits)
}

/// [`KeyMods`] already read from the seat keymap, by keycode and layout, so
/// [`filter`] builds a scratch `xkb::State` only the first time a key is
/// pressed in a layout, not on every key event.
///
/// Emptied by [`keymap_changed`] (every seat keymap change goes through it:
/// `bspc input keyboard ...`, a seat keyboard created late), and also
/// whenever the seat's keymap is not the one the entries were read from (it
/// is compared by address on every lookup, a check against a change made
/// some other way).
#[derive(Debug, Default)]
pub struct KeyModsCache {
    /// The address of the keymap the entries were read from.
    keymap: usize,
    /// `(keycode, layout)` to what the key sets.
    entries: std::collections::HashMap<(u32, u32), KeyMods>,
}

impl KeyModsCache {
    /// Forgets every entry.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.keymap = 0;
    }

    /// The [`KeyMods`] of each of `codes` in the seat's active layout, in
    /// order; [`KeyMods::NONE`] for each when the keymap cannot be read.
    /// Locks `xkb` (the seat's `Xkb`, as `KeysymHandle::xkb` hands it to
    /// [`filter`], which runs with Smithay's keyboard lock released) once,
    /// and takes no other lock.
    fn lookup(&mut self, xkb: &std::sync::Mutex<smithay::input::keyboard::Xkb>, codes: &[u32]) -> Vec<KeyMods> {
        let Some((keymap, layout)) = seat_keymap(xkb) else {
            return vec![KeyMods::NONE; codes.len()];
        };
        let address = keymap.get_raw_ptr() as usize;
        if address != self.keymap {
            self.entries.clear();
            self.keymap = address;
        }
        codes.iter().map(|&code| *self.entries.entry((code, layout)).or_insert_with(|| key_mods_in(&keymap, code, layout))).collect()
    }
}

/// The real modifiers that keys other than `code` held on the seat's
/// keyboard set, in the active layout ([`KeyModsCache::lookup`]): Super_R
/// held while Super_L goes down sets `mod4` too, so the modifier was
/// already held before this key and sxhkd's press state has it.
/// `KeyboardHandle::pressed_keys` takes Smithay's keyboard lock and releases
/// it before `xkb` is locked.
fn held_elsewhere<Bd: Backend + 'static>(
    state: &mut State<Bd>,
    xkb: &std::sync::Mutex<smithay::input::keyboard::Xkb>,
    code: u32,
) -> KeyMods {
    let Some(keyboard) = state.seat.get_keyboard() else {
        return KeyMods::NONE;
    };
    let others: Vec<u32> = keyboard.pressed_keys().into_iter().map(|k| k.raw()).filter(|&k| k != code).collect();
    if others.is_empty() {
        return KeyMods::NONE;
    }
    state.hotkey_key_mods.lookup(xkb, &others).into_iter().fold(KeyMods::NONE, KeyMods::union)
}

/// The modifiers a modifier key's own press or release is matched with:
/// `held` (the seat's state with the key already applied) without `own`,
/// the real modifiers the key sets ([`KeyMods`]), as sxhkd matches it
/// (`src/parse.c` `parse_event()`): a press with the state from before the
/// key (so a modifier of `own` stays when another held key sets it too,
/// `elsewhere`), a release with the key's own modifiers taken out whatever
/// else is held.
fn match_modifiers(mut held: HashSet<Modifier>, own: KeyMods, pressed: bool, elsewhere: KeyMods) -> HashSet<Modifier> {
    for m in own.iter() {
        if !(pressed && elsewhere.contains(m)) {
            held.remove(&m);
        }
    }
    held
}

/// The hotkey a feed fired, if any.
fn fired_index(fed: Option<Fed>) -> Option<usize> {
    match fed {
        Some(Fed { outcome: Outcome::Fire { index }, .. }) => Some(index),
        _ => None,
    }
}

/// Whether hotkeys are off for now: the session is locked, or the focused
/// client inhibits shortcuts (`zwp_keyboard_shortcuts_inhibit`, an X11
/// keyboard grab).
fn hotkeys_blocked<Bd: Backend + 'static>(state: &State<Bd>) -> bool {
    state.protocols.session_lock.locked || crate::protocols::shortcuts_inhibited(state)
}

/// The modifiers held on the seat's own keyboard now, as [`resolve_modifiers`]
/// gives them: what a pointer button, wheel or gesture binding is matched with.
fn held_modifiers<Bd: Backend + 'static>(state: &State<Bd>) -> HashSet<Modifier> {
    crate::virtual_keyboard::seat_modifiers(state).map(|mods| resolve_modifiers(&mods)).unwrap_or_default()
}

/// Feeds a pointer button to sxhkdrc's `buttonN` bindings, before the
/// compositor's own pointer handling (`crate::input::deliver_button`), and
/// says whether the client may still get it. `code` is the evdev code,
/// matched as its X11 number (`route::x11_button`).
///
/// A press is fed only when some chord names that button (sxhkd sees only
/// the buttons it grabs, `src/grab.c` `grab_chord()`), and not while the
/// session is locked, shortcuts are inhibited or the pointer is grabbed (a
/// drag, a popup grab), as for gestures ([`gesture`]). It is withheld by
/// the same rule as a key press (`route::press_route`): when the matcher
/// used it without `~`, or a release chord could fire on its release. A
/// release goes where its press went (`State::hotkey_buttons`) and is fed
/// only when the press was withheld; a release whose press was never seen
/// here is forwarded unfed, as every button was before.
///
/// An sxhkdrc button binding wins over the built-in pointer actions
/// (`pointer_modifier` with `pointer_action1..3`, click to focus) for the
/// same modifiers and button, since this runs first. On X11 both bspwm and
/// sxhkd grab buttons on the root window, and whichever grabs a
/// combination second gets `BadAccess` for it (sxhkd's "the combination is
/// already grabbed", `grab_key_button_checked()`); sxhkd usually starts
/// after bspwm, so its grab is the one refused there, but a binding written
/// in sxhkdrc is the more specific wish.
///
/// Never called from a pointer-grab callback: `deliver_button` runs on the
/// input path, before the seat's pointer (and any grab) gets the event.
pub fn button<Bd: Backend + 'static>(state: &mut State<Bd>, code: u32, pressed: bool) -> Route {
    // Only a press needs the pointer's grab state; a release is fed by its
    // press's record alone.
    let allowed = !hotkeys_blocked(state) && !(pressed && state.pointer.is_grabbed());
    let modifiers = held_modifiers(state);
    let (route, fired) = route_button(&mut state.hotkey_matcher, &mut state.hotkey_buttons, code, &modifiers, pressed, allowed);
    if let Some(index) = fired {
        run(state, index);
    }
    route
}

/// [`button`]'s decision, without the compositor: `allowed` is whether
/// hotkeys may take the event now (not locked, inhibited, or for a press
/// grabbed). Returns where the event goes and the hotkey it fired.
fn route_button(
    matcher: &mut bsp_hotkeys::matcher::Matcher,
    pairing: &mut route::Pairing,
    code: u32,
    modifiers: &HashSet<Modifier>,
    pressed: bool,
    allowed: bool,
) -> (Route, Option<usize>) {
    let number = route::x11_button(code);
    if !pressed {
        // Unlike a key, a release whose press was never seen is not fed:
        // buttons were never fed before sxhkdrc button bindings existed.
        if pairing.release(code) != Some(Route::Swallow) {
            return (Route::Forward, None);
        }
        let fed = match number {
            Some(number) if allowed => {
                Some(matcher.feed_with_replay(&KeyEvent { key: Key::Button(number), modifiers: modifiers.clone(), pressed: false }))
            }
            _ => None,
        };
        return (Route::Swallow, fired_index(fed));
    }
    let (route, fed) = match number {
        Some(number) if allowed && matcher.binds(Key::Button(number)) => {
            let fed = matcher.feed_with_replay(&KeyEvent { key: Key::Button(number), modifiers: modifiers.clone(), pressed: true });
            let release_bound = matcher.release_could_fire(Key::Button(number), modifiers);
            (route::press_route(Some(fed), release_bound), Some(fed))
        }
        _ => (Route::Forward, None),
    };
    (pairing.press(code, route), fired_index(fed))
}

/// Feeds wheel movement to sxhkdrc's `button4`..`button7` bindings (up,
/// down, left, right: `route::wheel_button`), one press and release per
/// whole notch (`route::WheelSteps`, 120 high-resolution units), as the X
/// server turns the wheel into those buttons for sxhkd. Returns whether the
/// horizontal and the vertical scrolling may still go to the client:
/// `false` on an axis whose button a binding takes (by the rule of
/// [`button`]; a `~` binding lets it through), including the fractions of a
/// notch in between, judged by a dry run of the matcher
/// (`Matcher::dry_run`).
///
/// Only a real wheel (`AxisSource::Wheel`/`WheelTilt`) counts: touchpad and
/// other continuous scrolling has no notches to count (on X11 the driver
/// turns it into wheel buttons too, every so many units of travel). Not
/// while the session is locked, shortcuts are inhibited or the pointer is
/// grabbed. Only physical devices come here (`crate::input::on_pointer_axis`):
/// a `zwlr_virtual_pointer_v1` client's scrolling is not matched.
pub fn wheel<Bd: Backend + 'static>(
    state: &mut State<Bd>,
    source: smithay::backend::input::AxisSource,
    horizontal_v120: Option<f64>,
    vertical_v120: Option<f64>,
) -> (bool, bool) {
    use smithay::backend::input::AxisSource;
    let is_wheel = matches!(source, AxisSource::Wheel | AxisSource::WheelTilt);
    let any = horizontal_v120.is_some_and(|v| v != 0.0) || vertical_v120.is_some_and(|v| v != 0.0);
    let bound = (4..=7).any(|number| state.hotkey_matcher.binds(Key::Button(number)));
    // The keyboard, inhibitor and grab are only looked at for a bound wheel.
    let allowed = is_wheel && any && bound && !hotkeys_blocked(state) && !state.pointer.is_grabbed();
    let modifiers = if allowed { held_modifiers(state) } else { HashSet::new() };
    let mut keep = [true, true];
    for (vertical, v120) in [(false, horizontal_v120), (true, vertical_v120)] {
        let (kept, fired) = route_wheel(&mut state.hotkey_matcher, &mut state.wheel_steps, vertical, v120, &modifiers, allowed);
        if let Some(k) = keep.get_mut(usize::from(vertical)) {
            *k = kept;
        }
        // Looked up before any runs: a fast scroll fires several, and one may
        // reload the sxhkdrc (`bspc wm -r`), which gives the numbers to others.
        let fired: Vec<_> = fired.into_iter().filter_map(|index| state.hotkeys.get(index).cloned()).collect();
        for hotkey in fired {
            run_command(state, &hotkey.command, hotkey.dispatch, hotkey.sync);
        }
    }
    let [horizontal, vertical] = keep;
    (horizontal, vertical)
}

/// [`wheel`]'s decision for one axis, without the compositor: whether its
/// scrolling may go to the client, and the hotkeys it fired, in order.
fn route_wheel(
    matcher: &mut bsp_hotkeys::matcher::Matcher,
    steps: &mut route::WheelSteps,
    vertical: bool,
    v120: Option<f64>,
    modifiers: &HashSet<Modifier>,
    allowed: bool,
) -> (bool, Vec<usize>) {
    let Some(v120) = v120.filter(|v| *v != 0.0 && v.is_finite()) else {
        return (true, Vec::new());
    };
    let number = route::wheel_button(vertical, v120);
    if !allowed || !matcher.binds(Key::Button(number)) {
        steps.reset(vertical);
        return (true, Vec::new());
    }
    let event = |pressed| KeyEvent { key: Key::Button(number), modifiers: modifiers.clone(), pressed };
    let notches = steps.add(vertical, v120);
    if notches == 0 {
        let dry = matcher.dry_run(&event(true));
        let route = route::press_route(Some(dry.fed), dry.release_could_fire);
        return (route == Route::Forward, Vec::new());
    }
    let mut fired = Vec::new();
    let mut route = Route::Forward;
    for _ in 0..notches.unsigned_abs() {
        let fed = matcher.feed_with_replay(&event(true));
        fired.extend(fired_index(Some(fed)));
        let release_bound = matcher.release_could_fire(Key::Button(number), modifiers);
        // A notch is a press and a release: the release is fed only after a
        // withheld press, as for a button.
        if route::press_route(Some(fed), release_bound) == Route::Swallow {
            fired.extend(fired_index(Some(matcher.feed_with_replay(&event(false)))));
            route = Route::Swallow;
        }
    }
    (route == Route::Forward, fired)
}

/// The level-0 symbols a pressed key could be matched as, in the order
/// [`pick_keysym`] tries them ([`order_candidates`]), from the active
/// layout, the first layout (what sxhkd reads on X11,
/// `xcb_key_symbols_get_keysym(symbols, keycode, 0)`: group 1, level 0)
/// and Smithay's Latin fallback (`raw_latin_sym_or_raw_current_sym`).
fn key_candidates(keysym: &KeysymHandle<'_>) -> Vec<xkbcommon::xkb::Keysym> {
    use smithay::input::keyboard::Layout;
    let none = xkbcommon::xkb::Keysym::NoSymbol;
    let first_layout = keysym
        .xkb()
        .lock()
        .ok()
        .and_then(|xkb| xkb.raw_syms_for_key_in_layout(keysym.raw_code(), Layout(0)).first().copied())
        .unwrap_or(none);
    let active = keysym.raw_syms().first().copied().unwrap_or(none);
    let latin = keysym.raw_latin_sym_or_raw_current_sym().unwrap_or(none);
    order_candidates(active, first_layout, latin)
}

/// Orders a key's level-0 symbols for [`pick_keysym`]. When the active
/// layout's symbol is ASCII (or has no character: `Return`, `F1`, which
/// is what `raw_latin_sym_or_raw_current_sym` keeps as it is): the active
/// layout's, then the first layout's — so on `us,fr` with `fr` active the
/// key labelled `a` is `a`, not the `q` of `us`. Otherwise the first
/// layout's, the active layout's, then the Latin fallback — so on `fr,us`
/// the `2` key is `eacute`, and on `us,ru` with `ru` active the key that
/// types `ф` is `a`. Repeats and `NoSymbol` are left out: with one
/// layout this is that layout's symbol alone, or nothing.
fn order_candidates(
    active: xkbcommon::xkb::Keysym,
    first_layout: xkbcommon::xkb::Keysym,
    latin: xkbcommon::xkb::Keysym,
) -> Vec<xkbcommon::xkb::Keysym> {
    let ascii = active.key_char().is_none_or(|c| c.is_ascii());
    let ordered = if ascii { vec![active, first_layout] } else { vec![first_layout, active, latin] };
    let mut out = Vec::with_capacity(ordered.len());
    for sym in ordered {
        if sym != xkbcommon::xkb::Keysym::NoSymbol && !out.contains(&sym) {
            out.push(sym);
        }
    }
    out
}

/// Which of a key's candidate symbols ([`order_candidates`]) a hotkey
/// event is fed as: the first one the matcher would match right now
/// (`would_match`: `Matcher::would_match` with the held modifiers, the
/// press or release, and the chain in progress), else the first one, so a
/// key that matches nothing aborts a chain as before. `None` when the key
/// has no symbol at all.
fn pick_keysym(candidates: &[xkbcommon::xkb::Keysym], would_match: impl Fn(xkbcommon::xkb::Keysym) -> bool) -> Option<xkbcommon::xkb::Keysym> {
    candidates.iter().copied().find(|sym| would_match(*sym)).or_else(|| candidates.first().copied())
}

/// Maps Smithay's `ModifiersState` (the seat's live, resolved keyboard
/// modifier state) to the symbolic set `bsp-hotkeys`' `Chord`s compare
/// against — the live-held half of full modifier coverage
/// (`docs/design.md`'s Hotkeys and config row); [`canonicalize_virtual_modifiers`]
/// below is the other half.
///
/// Only ever populates the eight *real* X11/xkb modifiers (`Shift`/
/// `Control`/`Lock`/`Mod1`..`Mod5`) — never `Modifier::Alt`/`Super`/
/// `ModeSwitch`/`Hyper`/`Meta` — because on any real keymap, that is
/// *all there structurally is*: XKB has exactly eight real modifiers,
/// full stop, and every "friendly" name (`alt`, `super`, `mode_switch`,
/// and, on essentially every stock keymap, `hyper`/`meta` too) is
/// always an alias for one of them, never independently-held state.
/// `Mod1`..`Mod5` are read straight off the *fields* Smithay's own
/// `ModifiersState::update_with`
/// (`src/input/keyboard/modifiers_state.rs`) already
/// computes from exactly that real modifier's fixed xkb name (`xkb::
/// MOD_NAME_ALT`/`_NUM`/`_MOD3`/`_LOGO`/`_ISO_LEVEL3_SHIFT` are
/// literally `"Mod1"`/`"Mod2"`/`"Mod3"`/`"Mod4"`/`"Mod5"`) — `alt` and
/// `mod1` are one and the same query, not two independent conditions.
///
/// A chord still written `alt`/`super`/`mode_switch`/`hyper`/`meta`
/// matches this real-bit-only held set through
/// [`canonicalize_virtual_modifiers`] instead of a symmetric query
/// here: it rewrites a loaded chord's modifiers to the real bit they
/// name, once, when the chord is loaded — see its own doc comment for
/// why querying `hyper`/`meta` here too (this function's first,
/// live-tested-and-reverted shape) is actively wrong, not just
/// redundant.
fn resolve_modifiers(mods: &ModifiersState) -> HashSet<Modifier> {
    let mut set = HashSet::new();
    if mods.shift {
        set.insert(Modifier::Shift);
    }
    if mods.ctrl {
        set.insert(Modifier::Control);
    }
    // CapsLock and NumLock are left out: sxhkd masks its `lockfield`
    // (`num_lock | caps_lock | scroll_lock`) off the modifier state before
    // matching (`src/sxhkd.c`), so a chord fires whatever their state.
    if mods.alt {
        set.insert(Modifier::Mod1);
    }
    if mods.iso_level5_shift {
        set.insert(Modifier::Mod3);
    }
    if mods.logo {
        set.insert(Modifier::Mod4);
    }
    if mods.iso_level3_shift {
        set.insert(Modifier::Mod5);
    }
    set
}

/// Rewrites every loaded hotkey's `Hyper`/`Meta` chord modifiers (and every
/// gesture binding's) in place, to whichever real `Shift`/`Control`/`Lock`/
/// `Mod1`..`Mod5` bit the live keymap actually binds them to, then rebuilds
/// `state.hotkey_matcher` (and `state.trigger_matcher`'s bindings) to match — called once after `state.hotkeys`
/// is (re)loaded ([`State::new`](crate::state::State::new), after
/// `seat.add_keyboard`; [`reload`]), not per key event.
///
/// This is the Wayland/xkbcommon equivalent of sxhkd's own *parse-time*
/// `modfield_from_keysym(Hyper_L)`/`modfield_from_keysym(Meta_L)`
/// resolution (`src/parse.c` `parse_modifier()`) — just performed once
/// the keymap is available instead of at parse time, since
/// `bsp-hotkeys` has no keymap of its own (`docs/bsp-hotkeys.md`).
///
/// Necessary, not a style choice: a first attempt at this function
/// resolved `hyper`/`meta` the same way as [`resolve_modifiers`] above
/// — a fresh `mod_name_is_active` query on every key event, inserting
/// `Modifier::Hyper`/`Meta` into the held set directly. Live-testing
/// caught a real bug that approach introduced: on this environment's
/// (and, per `xkbcli compile-keymap`'s stock `pc` ruleset output,
/// essentially every default Linux keymap's) `modifier_map Mod1 {
/// <LALT>, <RALT>, <ALT>, <META> }`, physical `Alt` asserts the virtual
/// `Meta` modifier too — so the held set became `{Mod1, Meta}` while an
/// existing, previously-working `alt + x` chord's modifiers canonicalize
/// to just `{Mod1}`; `bsp-hotkeys::matcher::modifiers_match`'s exact-set
/// comparison (a real bspwm quirk, reproduced deliberately, not
/// smoothed over) correctly judged that a mismatch and broke a binding
/// that had nothing to do with `meta` at all. Real sxhkd never hits
/// this: `modfield_from_keysym` resolves `meta` to a bit *once*, at
/// parse time, so its `modfield` bitmask has no way to carry an "extra"
/// bit a chord's own text never named — this function restores that
/// same one-time-resolution property instead of tracking `hyper`/`meta`
/// as live, independently-held state.
pub fn canonicalize_virtual_modifiers<Bd: Backend + 'static>(state: &mut State<Bd>) {
    state.hotkey_repeat.stop();
    // Without a keyboard there is no keymap to resolve against, but the
    // matchers must still be rebuilt: a fire index points into the freshly
    // loaded vectors, not into what the old matchers were built from.
    if state.seat.get_keyboard().is_none() {
        state.hotkey_matcher = build_matcher(&state.hotkeys);
        state.trigger_matcher.set_bindings(&state.triggers);
        return;
    }
    let (hyper, meta) = crate::virtual_keyboard::seat_hyper_meta(state);
    let resolve = |m: &mut Modifier| {
        let real = match *m {
            Modifier::Hyper => hyper,
            Modifier::Meta => meta,
            _ => None,
        };
        if let Some(real) = real {
            *m = real;
        }
    };
    let chord_modifiers = state.hotkeys.iter_mut().flat_map(|h| h.chords.iter_mut()).flat_map(|c| c.modifiers.iter_mut());
    let trigger_modifiers = state.triggers.iter_mut().flat_map(|t| t.modifiers.iter_mut());
    chord_modifiers.chain(trigger_modifiers).for_each(resolve);
    state.hotkey_matcher = build_matcher(&state.hotkeys);
    state.trigger_matcher.set_bindings(&state.triggers);
}

/// Which real `Shift`/`Control`/`Lock`/`Mod1`..`Mod5` modifier (if any)
/// the live keymap's virtual modifier `name` (e.g. `"Hyper"`) actually
/// depends on — `None` if the keymap doesn't define `name` at all, or
/// (never observed in practice, but structurally possible on an exotic
/// keymap) it depends on more than one real bit at once, which this
/// crate's single-`Modifier` chord slots can't represent. Shared by
/// [`canonicalize_virtual_modifiers`] and
/// `crate::pointer_action::canonicalize_modifier`.
///
/// A virtual modifier's real-bit dependency is *not* exposed as a
/// direct query anywhere in `libxkbcommon`'s public API — unlike a real
/// modifier, it gets its own index into the keymap's modifier table
/// (`Keymap::mod_get_index`), entirely separate from the real
/// modifiers' fixed indices 0..8, so comparing indices for equality
/// (this function's first, live-tested-and-reverted shape) never once
/// matches, even where `mod_name_is_active` proves at runtime that
/// holding a real modifier *does* activate it. So this probes for the
/// answer the same way the keymap resolves it internally: build one
/// throwaway [`xkb::State`] from the same [`Keymap`], assert each real
/// modifier alone in turn (`State::update_mask`), and check whether
/// that alone was enough to activate `name`
/// (`State::mod_index_is_active`) — exactly the computation
/// `mod_name_is_active` performs against the *live* state, just run
/// once per real modifier against a synthetic one instead of the seat's
/// actual held keys.
pub(crate) fn real_bit_for(
    xkb: &std::sync::Mutex<smithay::input::keyboard::Xkb>,
    name: &str,
) -> Option<Modifier> {
    let (keymap, _) = seat_keymap(xkb)?;
    let vidx = keymap.mod_get_index(name);
    if vidx == xkbcommon::xkb::MOD_INVALID {
        return None;
    }
    let mut scratch = xkbcommon::xkb::State::new(&keymap);
    for (real_name, m) in REAL_MODIFIERS {
        let ridx = keymap.mod_get_index(real_name);
        let Some(bit) = 1u32.checked_shl(ridx).filter(|_| ridx != xkbcommon::xkb::MOD_INVALID) else {
            continue;
        };
        scratch.update_mask(bit, 0, 0, 0, 0, 0);
        let active = scratch.mod_index_is_active(vidx, xkbcommon::xkb::STATE_MODS_EFFECTIVE);
        scratch.update_mask(0, 0, 0, 0, 0, 0);
        if active {
            return Some(m);
        }
    }
    None
}

/// The seat's keymap and its active layout index, read under `xkb`'s lock
/// (released on return). The `Keymap` returned is a new reference to it
/// (`State::get_keymap` takes one), valid on its own.
fn seat_keymap(xkb: &std::sync::Mutex<smithay::input::keyboard::Xkb>) -> Option<(xkbcommon::xkb::Keymap, u32)> {
    let guard = xkb.lock().ok()?;
    // SAFETY: `state()` only requires that its returned reference not
    // outlive the `Xkb` it borrows from; the reference is used only on this
    // line, under `guard`. The `Keymap` returned holds its own reference
    // (`State::get_keymap` calls `xkb_keymap_ref`), so it does not borrow
    // from the `Xkb` and may outlive `guard`.
    let keymap = unsafe { guard.state() }.get_keymap();
    Some((keymap, guard.active_layout().0))
}

fn run<Bd: Backend + 'static>(state: &mut State<Bd>, index: usize) {
    let Some(hotkey) = state.hotkeys.get(index) else {
        return;
    };
    let (command, dispatch, sync) = (hotkey.command.clone(), hotkey.dispatch.clone(), hotkey.sync);
    run_command(state, &command, dispatch, sync);
}

/// Runs the gesture or switch binding at `index` into `state.triggers`,
/// the same way a key binding runs.
#[cfg(feature = "real")]
fn run_trigger<Bd: Backend + 'static>(state: &mut State<Bd>, index: usize) {
    let Some(trigger) = state.triggers.get(index) else {
        return;
    };
    tracing::debug!(trigger = ?trigger.trigger, command = %trigger.command, "gesture/switch binding");
    let (command, dispatch, sync) = (trigger.command.clone(), trigger.dispatch.clone(), trigger.sync);
    run_command(state, &command, dispatch, sync);
}

/// Feeds one touchpad gesture event to `state.trigger_matcher` and runs a
/// binding it completes; returns whether the event should still go to
/// clients (`zwp_pointer_gestures_v1`).
///
/// The decision is made on the begin, which carries the finger count: a
/// gesture whose type and finger count some binding names (with the
/// modifiers held at that moment) is swallowed whole, every other one is
/// forwarded whole, updates and end included. Like key bindings
/// ([`filter`]), nothing is swallowed while the session is locked or the
/// focused client inhibits shortcuts; nor while the pointer is grabbed (a
/// drag, a popup grab), whose grab gets the gesture as before. A binding
/// that completes after the session locked mid-gesture is not run, and does
/// not advance its command cycle.
///
/// `device` is an opaque key for the touchpad the event came from
/// ([`crate::devices::device_key`]): each device keeps its own decision.
#[cfg(feature = "real")]
pub fn gesture<Bd: Backend + 'static>(state: &mut State<Bd>, device: u64, event: &bsp_hotkeys::trigger::GestureEvent) -> bool {
    use bsp_hotkeys::trigger::{GestureEvent, GestureOutcome};
    let (held, allowed) = if matches!(event, GestureEvent::Begin { .. }) {
        let held = held_modifiers(state);
        let allowed = !state.protocols.session_lock.locked
            && !state.pointer.is_grabbed()
            && !crate::protocols::shortcuts_inhibited(state);
        (held, allowed)
    } else {
        // Past the begin only "may a completed binding run now" is asked,
        // checked before the matcher advances a command cycle.
        (HashSet::new(), !state.protocols.session_lock.locked)
    };
    match state.trigger_matcher.feed(device, event, &held, allowed) {
        GestureOutcome::Forward => true,
        GestureOutcome::Swallow => false,
        GestureOutcome::Fire { index } => {
            run_trigger(state, index);
            false
        }
    }
}

/// An input device went away: drops the gesture it had in progress, if any
/// (`key` as for [`gesture`]).
#[cfg(feature = "real")]
pub fn device_removed<Bd: Backend + 'static>(state: &mut State<Bd>, key: u64) {
    state.trigger_matcher.remove_device(key);
}

/// A switch (`switch:lid`, `switch:tablet`) changed state: runs its binding.
///
/// Not while the session is locked: sway runs a `bindswitch` binding
/// under a lock only if it was declared `--locked` (`sway/input/switch.c`),
/// and this grammar has no such flag, so the safe default holds. A
/// shortcuts inhibitor does not block it, as it does not block sway's:
/// a switch is no keyboard shortcut. Nothing else happens on a lid switch
/// (logind suspends on its own).
///
/// libinput also sends a toggle when a device is added while its switch is
/// already on (`libinput_switch_state` in `libinput.h`: a "lid closed"
/// event at start-up, and again when the session resumes after a VT switch
/// and the devices are re-added). So a `switch:lid:on` binding runs at
/// compositor start if the lid is already closed, as sway's does; that is
/// what lets it turn the laptop panel off when starting docked. Such a
/// command must be safe to run at any time, and a skipped one (locked
/// session) is not repeated.
#[cfg(feature = "real")]
pub fn switch<Bd: Backend + 'static>(state: &mut State<Bd>, switch: bsp_hotkeys::trigger::Switch, on: bool) {
    if state.protocols.session_lock.locked {
        tracing::debug!(?switch, on, "switch binding skipped: session locked");
        return;
    }
    if let Some(index) = state.trigger_matcher.switch(switch, on) {
        run_trigger(state, index);
    }
}

/// A hotkey command waiting its turn in `State::hotkey_commands`.
#[derive(Debug, Clone)]
pub struct QueuedCommand {
    /// The command text, for the shell.
    command: String,
    /// Where it runs.
    dispatch: Dispatch,
}

/// Runs one binding's command, in key order: at once, unless a synchronous
/// (`;`) command is still running, in which case it waits behind it
/// (`bsp_hotkeys::dispatch::CommandQueue`, at most `SYNC_QUEUE_CAP`
/// commands for at most `SYNC_TIMEOUT`). In-process `bspc` calls keep their
/// place in that order too; only a shell command is waited for, since an
/// in-process call is over when it returns.
///
/// sxhkd: `src/helpers.c` `run()`/`spawn(cmd, sync)`, which `wait()`s for a
/// synchronous command's process; here the event loop never waits: the
/// command's exit comes back through a channel ([`start_sync`]).
fn run_command<Bd: Backend + 'static>(state: &mut State<Bd>, command: &str, dispatch: Dispatch, sync: bool) {
    let shell = !state.hotkeys_inline_bspc || matches!(dispatch, Dispatch::Shell(_));
    let job = QueuedCommand { command: command.to_string(), dispatch };
    match state.hotkey_commands.push(job, sync && shell, std::time::Instant::now()) {
        Ok(jobs) => start_jobs(state, jobs),
        Err(dropped) => tracing::warn!(
            command = %dropped.command,
            "hotkey command dropped: {} commands already wait for a synchronous one",
            state.hotkey_commands.len()
        ),
    }
}

/// Starts the commands the queue released, in order; a synchronous one that
/// cannot be started (or waited for) releases the ones behind it at once.
fn start_jobs<Bd: Backend + 'static>(state: &mut State<Bd>, jobs: Vec<Job<QueuedCommand>>) {
    let mut pending: std::collections::VecDeque<Job<QueuedCommand>> = jobs.into();
    while let Some(Job { item, wait }) = pending.pop_front() {
        match wait {
            None => execute(state, item),
            Some(token) => {
                if !start_sync(state, &item.command, token) {
                    pending.extend(state.hotkey_commands.exited(token, std::time::Instant::now()));
                }
            }
        }
    }
}

/// Runs one command now: in-process for [`Dispatch::InlineBspc`], else
/// through `sh -c`, not waited for.
fn execute<Bd: Backend + 'static>(state: &mut State<Bd>, item: QueuedCommand) {
    // `bspc config hotkeys_inline_bspc false` (`docs/bsp-hotkeys.md`'s
    // "Binding execution" off switch): forces every binding through a
    // shell, even one `dispatch::classify` judged eligible for the
    // in-process fast path — `command` (the binding's text, kept verbatim alongside
    // `dispatch` for exactly this) is what gets run instead of
    // re-joining `InlineBspc`'s already-split tokens.
    if !state.hotkeys_inline_bspc {
        run_shell(&item.command);
        return;
    }
    match item.dispatch {
        Dispatch::InlineBspc(tokens) => run_inline(state, &tokens),
        Dispatch::Shell(command) => run_shell(&command),
    }
}

/// Starts a synchronous command: `sh -c command`, waited for on a helper
/// thread that reports `token` back to the event loop when it exits
/// ([`sync_exit_sender`]), with a timer that lets the queue go on after
/// `SYNC_TIMEOUT`. Returns `false` when it could not be started or waited
/// for: the caller then goes on at once.
fn start_sync<Bd: Backend + 'static>(state: &mut State<Bd>, command: &str, token: u64) -> bool {
    use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
    let Some(tx) = sync_exit_sender(state) else {
        tracing::warn!(command, "cannot wait for a synchronous hotkey command; running it without waiting");
        run_shell(command);
        return false;
    };
    let mut sh = std::process::Command::new("sh");
    sh.arg("-c").arg(command);
    let child = match crate::spawn::clean_signal_mask(&mut sh).spawn() {
        Ok(child) => child,
        Err(err) => {
            tracing::warn!(command, "failed to spawn hotkey command: {err}");
            return false;
        }
    };
    if let Err((child, err)) = wait_on_thread(child, Some("hotkey-sync"), move || {
        let _ = tx.send(token);
    }) {
        tracing::warn!(command, "cannot wait for a synchronous hotkey command: {err}");
        reap(child);
        return false;
    }
    let timeout = state.hotkey_commands.timeout();
    let timer = state.handle.insert_source(Timer::from_duration(timeout), move |_, _, state| {
        if let Some(jobs) = state.hotkey_commands.expire(std::time::Instant::now()) {
            if !jobs.is_empty() {
                tracing::warn!("a synchronous hotkey command still runs after {timeout:?}; the hotkey commands behind it start now");
            }
            start_jobs(state, jobs);
        }
        TimeoutAction::Drop
    });
    if timer.is_err() {
        tracing::warn!(command, "cannot arm the synchronous command's timeout; not waiting for it");
        return false;
    }
    true
}

/// The sending end of the channel a synchronous command's waiter thread
/// reports its exit on; the receiving end, made on first use, releases the
/// commands queued behind it (`CommandQueue::exited`). `None` if the channel
/// cannot be added to the event loop.
fn sync_exit_sender<Bd: Backend + 'static>(state: &mut State<Bd>) -> Option<smithay::reexports::calloop::channel::Sender<u64>> {
    use smithay::reexports::calloop::channel::{channel, Event};
    if let Some(tx) = &state.sync_exit_tx {
        return Some(tx.clone());
    }
    let (tx, rx) = channel::<u64>();
    let inserted = state.handle.insert_source(rx, |event, _, state: &mut State<Bd>| {
        if let Event::Msg(token) = event {
            let jobs = state.hotkey_commands.exited(token, std::time::Instant::now());
            start_jobs(state, jobs);
        }
    });
    if inserted.is_err() {
        return None;
    }
    state.sync_exit_tx = Some(tx.clone());
    Some(tx)
}

/// Parses and runs an in-process `bspc` binding exactly as the control
/// socket would (`crate::ipc::execute_and_broadcast`), satisfying
/// `docs/bsp-hotkeys.md`'s "Binding execution" equivalence requirement
/// by construction — both paths call the same function. `quit`/
/// `subscribe` are not handled by `exec::execute` at all (the control
/// socket special-cases them, `crate::ipc`); `subscribe` bound to a key
/// makes no sense (nothing is listening) and is silently ignored,
/// `quit` is handled here directly.
///
/// `tokens` is `dispatch::classify`'s `InlineBspc` payload, which
/// starts with the literal word `bspc` (it is a tokenized *command
/// line*, `bspc node -f west` in full) — skipped here since
/// `bsp_ipc::command::parse` expects only the arguments *after* that,
/// the same way the real `bspc` binary strips its own `argv[0]` before
/// putting the rest on the wire (`docs/bsp-ipc.md`).
fn run_inline<Bd: Backend + 'static>(state: &mut State<Bd>, tokens: &[String]) {
    let args = tokens.get(1..).unwrap_or_default();
    match bsp_ipc::command::parse(args) {
        Ok(bsp_ipc::command::Command::Quit(status)) => {
            // The process's exit status, as `bspc quit` over the socket sets it.
            crate::state::EXIT_STATUS.store(status.unwrap_or(0), std::sync::atomic::Ordering::Relaxed);
            state.running = false;
        }
        Ok(bsp_ipc::command::Command::Subscribe { .. }) => {
            tracing::warn!("a hotkey bound to `subscribe` has nothing to subscribe; ignored");
        }
        Ok(command) => {
            let _ = crate::ipc::try_hotkeys_inline_bspc(state, &command)
                .or_else(|| crate::pointer_action::try_config(state, &command))
                .or_else(|| crate::xwayland::try_config(state, &command))
                .unwrap_or_else(|| crate::ipc::execute_and_broadcast(state, &command));
        }
        Err(err) => {
            tracing::warn!(command = ?tokens, "hotkey's inline bspc call failed to parse: {}", err.message);
        }
    }
}

/// Waits for `child` on a helper thread so it is reaped when it exits. If
/// no thread can be started, it is reaped only if it has already exited
/// (logged otherwise: it stays a zombie once it exits).
pub fn reap(child: std::process::Child) {
    if let Err((mut child, err)) = wait_on_thread(child, None, || {}) {
        if !matches!(child.try_wait(), Ok(Some(_))) {
            tracing::warn!(pid = child.id(), "cannot start a thread to reap a child process: {err}");
        }
    }
}

/// Waits for `child` on a new thread (named `name`), then runs `then` there.
/// If the thread cannot be started, hands the child back with the error:
/// it is never dropped unwaited inside a closure that did not run.
fn wait_on_thread(
    child: std::process::Child,
    name: Option<&str>,
    then: impl FnOnce() + Send + 'static,
) -> Result<(), (std::process::Child, std::io::Error)> {
    // The thread takes the child from this slot; one that never started
    // leaves it here.
    let slot = std::sync::Arc::new(std::sync::Mutex::new(Some(child)));
    let thread_slot = std::sync::Arc::clone(&slot);
    let mut builder = std::thread::Builder::new();
    if let Some(name) = name {
        builder = builder.name(name.to_string());
    }
    let spawned = builder.spawn(move || {
        let child = thread_slot.lock().ok().and_then(|mut c| c.take());
        if let Some(mut child) = child {
            let _ = child.wait();
        }
        then();
    });
    match spawned {
        Ok(_) => Ok(()),
        Err(err) => match slot.lock().ok().and_then(|mut c| c.take()) {
            Some(child) => Err((child, err)),
            // Unreachable: a thread that did not start took nothing.
            None => Ok(()),
        },
    }
}

/// Spawns `sh -c command`, detached. bspwm's sxhkd: `src/helpers.c`
/// `run()`/`spawn()`/`execute()` for a command that is not synchronous,
/// minus the double-fork-plus-`setsid()` dance those use to fully detach
/// from the parent — `std::process::Command::spawn` already returns
/// without waiting, which is enough to not block the compositor; a helper
/// thread ([`reap`]) waits on it so it never stays a zombie.
fn run_shell(command: &str) {
    let mut sh = std::process::Command::new("sh");
    sh.arg("-c").arg(command);
    match crate::spawn::clean_signal_mask(&mut sh).spawn() {
        Ok(child) => reap(child),
        Err(err) => tracing::warn!(command, "failed to spawn hotkey command: {err}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use bsp_hotkeys::binding::parse_chain;
    use bsp_hotkeys::matcher::Matcher;
    use xkbcommon::xkb::Keysym as K;

    fn matcher(chains: &[&str]) -> Matcher {
        Matcher::new(chains.iter().map(|c| parse_chain(c).unwrap()).collect())
    }

    /// The symbol a key with these level-0 symbols is fed as, with `held`.
    fn pick(m: &Matcher, (active, first, latin): (K, K, K), held: &[Modifier], pressed: bool) -> Option<K> {
        let modifiers: HashSet<Modifier> = held.iter().copied().collect();
        let event = |sym| KeyEvent { key: Key::Keysym(sym), modifiers: modifiers.clone(), pressed };
        pick_keysym(&order_candidates(active, first, latin), |sym| m.would_match(&event(sym)))
    }

    /// Feeds the picked symbol, as `filter` does.
    fn press(m: &mut Matcher, syms: (K, K, K), held: &[Modifier]) -> Option<Outcome> {
        let sym = pick(m, syms, held, true)?;
        Some(m.feed(&KeyEvent { key: Key::Keysym(sym), modifiers: held.iter().copied().collect(), pressed: true }))
    }

    #[test]
    fn one_layout_is_that_layouts_symbol() {
        assert_eq!(order_candidates(K::a, K::a, K::a), vec![K::a]);
        assert_eq!(order_candidates(K::Cyrillic_ef, K::Cyrillic_ef, K::Cyrillic_ef), vec![K::Cyrillic_ef]);
        assert_eq!(order_candidates(K::Return, K::Return, K::Return), vec![K::Return]);
        assert_eq!(order_candidates(K::NoSymbol, K::NoSymbol, K::NoSymbol), Vec::<K>::new());
        let m = matcher(&["super + b"]);
        // Bound or not, it is fed as itself; no symbol is not fed at all.
        assert_eq!(pick(&m, (K::a, K::a, K::a), &[Modifier::Super], true), Some(K::a));
        assert_eq!(pick(&m, (K::NoSymbol, K::NoSymbol, K::NoSymbol), &[], true), None);
    }

    #[test]
    fn us_ru_with_ru_active_matches_the_latin_letter() {
        let m = matcher(&["super + a"]);
        // The key typing `ф`: `a` in `us` (layout 0 and the Latin fallback).
        let key = (K::Cyrillic_ef, K::a, K::a);
        assert_eq!(order_candidates(key.0, key.1, key.2), vec![K::a, K::Cyrillic_ef]);
        assert_eq!(pick(&m, key, &[Modifier::Super], true), Some(K::a));
    }

    #[test]
    fn fr_us_with_fr_active_matches_eacute() {
        let m = matcher(&["super + eacute"]);
        // The `2` key: `eacute` in `fr`, `2` in `us` (the Latin fallback).
        let key = (K::eacute, K::eacute, K::_2);
        assert_eq!(order_candidates(key.0, key.1, key.2), vec![K::eacute, K::_2]);
        assert_eq!(pick(&m, key, &[Modifier::Super], true), Some(K::eacute));
    }

    #[test]
    fn fr_us_with_us_active_follows_the_chain_in_progress() {
        let mut m = matcher(&["super + eacute", "super + w ; 2"]);
        // `us` active: the `2` key is `2`, `eacute` in layout 0; the `w`
        // key is `w`, `z` in layout 0.
        let two = (K::_2, K::eacute, K::_2);
        let w = (K::w, K::z, K::w);
        assert_eq!(order_candidates(two.0, two.1, two.2), vec![K::_2, K::eacute]);
        // Alone, `super` + the `2` key is `super + eacute`.
        assert_eq!(press(&mut m, two, &[Modifier::Super]), Some(Outcome::Fire { index: 0 }));
        // After `super + w`, the `2` key is the chain's `2`.
        assert_eq!(press(&mut m, w, &[Modifier::Super]), Some(Outcome::Continue));
        assert_eq!(pick(&m, two, &[], true), Some(K::_2));
        assert_eq!(press(&mut m, two, &[]), Some(Outcome::Fire { index: 1 }));
        // A key matching nothing is fed as its first candidate and aborts.
        assert_eq!(press(&mut m, w, &[Modifier::Super]), Some(Outcome::Continue));
        assert_eq!(press(&mut m, (K::x, K::x, K::x), &[]), Some(Outcome::Pass));
        assert_eq!(press(&mut m, two, &[]), Some(Outcome::Pass), "the chain was aborted");
    }

    #[test]
    fn us_fr_with_fr_active_fires_the_active_layouts_label() {
        let mut m = matcher(&["super + a", "super + q"]);
        // AZERTY: the key in QWERTY's `q` place types `a`, and the reverse.
        let key_a = (K::a, K::q, K::a);
        let key_q = (K::q, K::a, K::q);
        assert_eq!(press(&mut m, key_a, &[Modifier::Super]), Some(Outcome::Fire { index: 0 }));
        assert_eq!(press(&mut m, key_q, &[Modifier::Super]), Some(Outcome::Fire { index: 1 }));
    }

    #[test]
    fn a_release_is_picked_for_a_release_chord() {
        let m = matcher(&["super + @eacute"]);
        let two = (K::_2, K::eacute, K::_2);
        assert_eq!(pick(&m, two, &[Modifier::Super], false), Some(K::eacute));
        assert_eq!(pick(&m, two, &[Modifier::Super], true), Some(K::_2), "no press chord: the first candidate");
    }

    const RETURN: u32 = 36;
    const X: u32 = 53;
    const W: u32 = 25;

    fn held(m: &[Modifier]) -> HashSet<Modifier> {
        m.iter().copied().collect()
    }

    /// A keymap from xkeyboard-config's `evdev` rules, `pc105`, with exactly
    /// these options (never `XKB_DEFAULT_*`).
    fn names_keymap(layout: &str, variant: &str, options: &str) -> xkbcommon::xkb::Keymap {
        use xkbcommon::xkb;
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        xkb::Keymap::new_from_names(&context, "evdev", "pc105", layout, variant, Some(options.to_owned()), xkb::KEYMAP_COMPILE_NO_FLAGS)
            .unwrap_or_else(|| panic!("no xkb keymap for {layout}({variant}) {options}: is xkeyboard-config installed?"))
    }

    thread_local! {
        /// Plain `us`, what the keycodes below are named after.
        static US: xkbcommon::xkb::Keymap = names_keymap("us", "", "");
    }

    /// `filter`'s view of keycode `code` on `keymap` with `layout` active:
    /// its symbols, what it and the other held keys `others` set
    /// ([`key_mods_in`], as [`KeyModsCache::lookup`] reads them), through
    /// [`prepare_key`], `mods` being the seat's modifiers with the key
    /// already applied (as Smithay hands them over).
    fn prepare_in(keymap: &xkbcommon::xkb::Keymap, layout: u32, code: u32, mods: &[Modifier], pressed: bool, others: &[u32]) -> PreparedKey {
        let sym = |l| {
            keymap.key_get_syms_by_level(xkbcommon::xkb::Keycode::new(code), l, 0).first().copied().unwrap_or(K::NoSymbol)
        };
        let (active, first) = (sym(layout), sym(0));
        let own = key_mods_in(keymap, code, layout);
        let elsewhere = if pressed && !own.is_empty() {
            others.iter().map(|&c| key_mods_in(keymap, c, layout)).fold(KeyMods::NONE, KeyMods::union)
        } else {
            KeyMods::NONE
        };
        prepare_key(active, || order_candidates(active, first, active), own, elsewhere, held(mods), pressed)
    }

    /// `filter`'s decision for keycode `code` on `keymap` with `layout`
    /// active ([`prepare_in`], [`route_key`]).
    #[allow(clippy::too_many_arguments)]
    fn key_in(
        keymap: &xkbcommon::xkb::Keymap,
        layout: u32,
        m: &mut Matcher,
        p: &mut route::Pairing,
        code: u32,
        mods: &[Modifier],
        pressed: bool,
        others: &[u32],
    ) -> (Route, Option<usize>) {
        let k = prepare_in(keymap, layout, code, mods, pressed, others);
        route_key(m, p, code, &k.candidates, &k.modifiers, pressed, false, k.modifier_key)
    }

    /// `filter`'s decision for keycode `code` on plain `us`, whose symbol is
    /// `sym`, `mods` being the seat's modifiers with the key already applied
    /// and no other key held.
    fn key(m: &mut Matcher, p: &mut route::Pairing, code: u32, sym: K, mods: &[Modifier], pressed: bool) -> (Route, Option<usize>) {
        key_with(m, p, code, sym, mods, pressed, &[], false)
    }

    /// [`key`], with the other keys held, `others`, and `blocked`.
    #[allow(clippy::too_many_arguments)]
    fn key_with(m: &mut Matcher, p: &mut route::Pairing, code: u32, sym: K, mods: &[Modifier], pressed: bool, others: &[u32], blocked: bool) -> (Route, Option<usize>) {
        let k = US.with(|us| prepare_in(us, 0, code, mods, pressed, others));
        assert_eq!(k.candidates, vec![sym], "keycode {code} on us");
        route_key(m, p, code, &k.candidates, &k.modifiers, pressed, blocked, k.modifier_key)
    }

    const SUPER_L: u32 = 133;
    const SUPER_R: u32 = 134;
    const SHIFT_L: u32 = 50;
    const CAPS: u32 = 66;
    const NUM_LOCK: u32 = 77;
    const BACKSPACE: u32 = 22;
    const A: u32 = 38;
    const S: Modifier = Modifier::Mod4;

    fn key_mods(m: &[Modifier]) -> KeyMods {
        let bits = REAL_MODIFIERS.iter().enumerate().filter(|(_, (_, r))| m.contains(r)).fold(0u8, |b, (i, _)| b | (1u8 << i));
        KeyMods(bits)
    }

    #[test]
    fn a_modifier_key_is_matched_without_its_own_modifier() {
        let held_super = held(&[S]);
        let own = key_mods(&[S]);
        assert_eq!(match_modifiers(held_super.clone(), own, true, KeyMods::NONE), held(&[]));
        assert_eq!(match_modifiers(held_super.clone(), own, false, KeyMods::NONE), held(&[]));
        // Super_R already held when Super_L goes down: the press keeps it,
        // the release never does.
        assert_eq!(match_modifiers(held_super.clone(), own, true, own), held_super);
        assert_eq!(match_modifiers(held_super.clone(), own, false, own), held(&[]));
        assert_eq!(match_modifiers(held(&[S, Modifier::Shift]), own, true, KeyMods::NONE), held(&[Modifier::Shift]));
        assert_eq!(match_modifiers(held_super.clone(), KeyMods::NONE, true, KeyMods::NONE), held_super);
        // A key setting two modifiers is matched without both; another held
        // key keeps only the one it sets too.
        let two = key_mods(&[S, Modifier::Control]);
        assert_eq!(match_modifiers(held(&[S, Modifier::Control]), two, false, KeyMods::NONE), held(&[]));
        assert_eq!(match_modifiers(held(&[S, Modifier::Control]), two, true, own), held(&[S]));
        assert!(own.contains(Modifier::Super), "an alias of the real modifier");
    }

    #[test]
    fn what_a_key_sets_is_read_from_the_keymap() {
        US.with(|us| {
            assert_eq!(key_mods_in(us, SUPER_L, 0), key_mods(&[S]));
            assert_eq!(key_mods_in(us, SHIFT_L, 0), key_mods(&[Modifier::Shift]));
            assert_eq!(key_mods_in(us, 64, 0), key_mods(&[Modifier::Mod1]), "Alt_L");
            assert_eq!(key_mods_in(us, CAPS, 0), key_mods(&[Modifier::Lock]));
            assert_eq!(key_mods_in(us, NUM_LOCK, 0), key_mods(&[Modifier::Mod2]));
            assert_eq!(key_mods_in(us, A, 0), KeyMods::NONE);
            assert_eq!(key_mods_in(us, BACKSPACE, 0), KeyMods::NONE);
            assert_eq!(key_mods_in(us, 0, 0), KeyMods::NONE, "no such keycode");
        });
        // A key the keymap maps to another modifier than its symbol says.
        let ctrl_caps = names_keymap("us", "", "caps:ctrl_modifier");
        assert_eq!(key_mods_in(&ctrl_caps, CAPS, 0), key_mods(&[Modifier::Control]));
        // AltGr under `lv3:ralt_switch`: `mod5`.
        let altgr = names_keymap("us", "", "lv3:ralt_switch");
        assert_eq!(key_mods_in(&altgr, 108, 0), key_mods(&[Modifier::Mod5]));
        // A layout toggle sets no modifier: not a modifier key by what it
        // sets, still always forwarded by its symbol, as before.
        let toggle = names_keymap("us,ru", "", "grp:caps_toggle");
        assert_eq!(key_mods_in(&toggle, CAPS, 0), KeyMods::NONE);
        let k = prepare_in(&toggle, 0, CAPS, &[], true, &[]);
        assert!(k.modifier_key);
        assert_eq!(k.candidates, vec![K::ISO_Next_Group]);
    }

    #[test]
    fn a_tap_of_super_fires_a_release_binding_and_reaches_the_client() {
        let mut m = matcher(&["@Super_L"]);
        let mut p = route::Pairing::default();
        assert_eq!(key(&mut m, &mut p, SUPER_L, K::Super_L, &[S], true), (Route::Forward, None));
        assert_eq!(key(&mut m, &mut p, SUPER_L, K::Super_L, &[], false), (Route::Forward, Some(0)));
        // Shift held first: the press is `shift + Super_L`, which sxhkd's
        // grab of `Super_L` alone does not take, so the release is not fed.
        key(&mut m, &mut p, SHIFT_L, K::Shift_L, &[Modifier::Shift], true);
        assert_eq!(key(&mut m, &mut p, SUPER_L, K::Super_L, &[Modifier::Shift, S], true), (Route::Forward, None));
        key(&mut m, &mut p, SHIFT_L, K::Shift_L, &[S], false);
        assert_eq!(key(&mut m, &mut p, SUPER_L, K::Super_L, &[], false), (Route::Forward, None));
        // Pressed while hotkeys are blocked: not fed, so nothing fires.
        assert_eq!(key_with(&mut m, &mut p, SUPER_L, K::Super_L, &[S], true, &[], true), (Route::Forward, None));
        assert_eq!(key(&mut m, &mut p, SUPER_L, K::Super_L, &[], false), (Route::Forward, None));
    }

    #[test]
    fn a_key_between_super_and_its_release_still_fires_the_release_binding() {
        // sxhkd: the release's state minus Super's own modifier is empty
        // whatever was typed in between, so `@Super_L` fires.
        let mut m = matcher(&["@Super_L", "super + a"]);
        let mut p = route::Pairing::default();
        assert_eq!(key(&mut m, &mut p, SUPER_L, K::Super_L, &[S], true), (Route::Forward, None));
        assert_eq!(key(&mut m, &mut p, A, K::a, &[S], true), (Route::Swallow, Some(1)));
        assert_eq!(key(&mut m, &mut p, A, K::a, &[S], false), (Route::Swallow, None));
        assert_eq!(key(&mut m, &mut p, SUPER_L, K::Super_L, &[], false), (Route::Forward, Some(0)));
        // An unbound key in between goes to the client, and the release
        // still fires.
        let mut m = matcher(&["@Super_L"]);
        key(&mut m, &mut p, SUPER_L, K::Super_L, &[S], true);
        assert_eq!(key(&mut m, &mut p, A, K::a, &[S], true), (Route::Forward, None));
        assert_eq!(key(&mut m, &mut p, A, K::a, &[S], false), (Route::Forward, None));
        assert_eq!(key(&mut m, &mut p, SUPER_L, K::Super_L, &[], false), (Route::Forward, Some(0)));
    }

    #[test]
    fn super_with_a_release_of_super_never_fires_as_in_sxhkd() {
        let mut m = matcher(&["super + @Super_L"]);
        let mut p = route::Pairing::default();
        assert_eq!(key(&mut m, &mut p, SUPER_L, K::Super_L, &[S], true), (Route::Forward, None));
        assert_eq!(key(&mut m, &mut p, SUPER_L, K::Super_L, &[], false), (Route::Forward, None));
        // With Super_R held, the press is `super + Super_L` (sxhkd's grab
        // takes it), but the release still has Super's modifier taken out.
        key(&mut m, &mut p, SUPER_R, K::Super_R, &[S], true);
        assert_eq!(key_with(&mut m, &mut p, SUPER_L, K::Super_L, &[S], true, &[SUPER_R], false), (Route::Forward, None));
        assert_eq!(key(&mut m, &mut p, SUPER_L, K::Super_L, &[S], false), (Route::Forward, None));
        assert_eq!(key(&mut m, &mut p, SUPER_R, K::Super_R, &[], false), (Route::Forward, None));
    }

    #[test]
    fn a_press_binding_on_super_fires_and_still_reaches_the_client() {
        let mut m = matcher(&["Super_L", "super + a"]);
        let mut p = route::Pairing::default();
        assert_eq!(key(&mut m, &mut p, SUPER_L, K::Super_L, &[S], true), (Route::Forward, Some(0)));
        // `super + a` is unchanged.
        assert_eq!(key(&mut m, &mut p, A, K::a, &[S], true), (Route::Swallow, Some(1)));
        assert_eq!(key(&mut m, &mut p, A, K::a, &[S], false), (Route::Swallow, None));
        assert_eq!(key(&mut m, &mut p, SUPER_L, K::Super_L, &[], false), (Route::Forward, None));
    }

    #[test]
    fn modifier_keys_do_not_break_a_chain() {
        let mut m = matcher(&["super + w ; shift + h", "@Super_L ; x"]);
        let mut p = route::Pairing::default();
        key(&mut m, &mut p, SUPER_L, K::Super_L, &[S], true);
        assert_eq!(key(&mut m, &mut p, W, K::w, &[S], true), (Route::Swallow, None));
        assert_eq!(key(&mut m, &mut p, W, K::w, &[S], false), (Route::Swallow, None));
        // Super's release is fed (a release chord binds it) but the started
        // chain waits for a press: it stays.
        assert_eq!(key(&mut m, &mut p, SUPER_L, K::Super_L, &[], false), (Route::Forward, None));
        // A bare Shift, bound nowhere, is ignored.
        assert_eq!(key(&mut m, &mut p, SHIFT_L, K::Shift_L, &[Modifier::Shift], true), (Route::Forward, None));
        assert_eq!(key(&mut m, &mut p, 43, K::h, &[Modifier::Shift], true), (Route::Swallow, Some(0)));
        assert_eq!(key(&mut m, &mut p, SHIFT_L, K::Shift_L, &[], false), (Route::Forward, None));
        // A chain started by a modifier key's release.
        key(&mut m, &mut p, SUPER_L, K::Super_L, &[S], true);
        assert_eq!(key(&mut m, &mut p, SUPER_L, K::Super_L, &[], false), (Route::Forward, None));
        assert_eq!(key(&mut m, &mut p, X, K::x, &[], true), (Route::Swallow, Some(1)));
    }

    #[test]
    fn a_release_chord_withholds_the_press_too() {
        // `super + @Return`: the client must see neither half, or it is left
        // with Return held down and auto-repeating.
        let mut m = matcher(&["super + @Return"]);
        let mut p = route::Pairing::default();
        assert_eq!(key(&mut m, &mut p, RETURN, K::Return, &[Modifier::Super], true), (Route::Swallow, None));
        assert_eq!(key(&mut m, &mut p, RETURN, K::Return, &[Modifier::Super], false), (Route::Swallow, Some(0)));
        // Without super the press is not bound: both halves go to the client.
        assert_eq!(key(&mut m, &mut p, RETURN, K::Return, &[], true), (Route::Forward, None));
        assert_eq!(key(&mut m, &mut p, RETURN, K::Return, &[], false), (Route::Forward, None));
        // Super let go before Return: the release is still withheld, and
        // fires nothing.
        key(&mut m, &mut p, RETURN, K::Return, &[Modifier::Super], true);
        assert_eq!(key(&mut m, &mut p, RETURN, K::Return, &[], false), (Route::Swallow, None));
        // Super pressed after Return: the press went to the client, so the
        // release does too, and does not fire (sxhkd never sees it).
        key(&mut m, &mut p, RETURN, K::Return, &[], true);
        assert_eq!(key(&mut m, &mut p, RETURN, K::Return, &[Modifier::Super], false), (Route::Forward, None));
    }

    /// The hotkeys of an sxhkdrc and their matcher.
    fn loaded(sxhkdrc: &str) -> (Vec<LoadedHotkey>, Matcher) {
        let hotkeys = bsp_hotkeys::config::load_bindings(sxhkdrc).hotkeys;
        let matcher = build_matcher(&hotkeys);
        (hotkeys, matcher)
    }

    /// Presses `sym` and returns the hotkey it fires and the hold that starts.
    fn hold(hotkeys: &[LoadedHotkey], m: &mut Matcher, sym: K, mods: &[Modifier]) -> Option<(usize, HeldHotkey)> {
        let modifiers: HashSet<Modifier> = mods.iter().copied().collect();
        let fed = m.feed_with_replay(&KeyEvent { key: Key::Keysym(sym), modifiers: modifiers.clone(), pressed: true });
        let index = fired_index(Some(fed))?;
        let key = PreparedKey { candidates: vec![sym], modifiers, modifier_key: false };
        Some((index, HeldHotkey { id: 1, code: 1, key, chords: hotkeys[index].chords.clone() }))
    }

    #[test]
    fn a_held_hotkey_fires_again_and_goes_through_its_cycle() {
        let (hotkeys, mut m) = loaded("super + j\n\techo j\nsuper + k\n\techo {a,b}\n");
        let (index, held) = hold(&hotkeys, &mut m, K::j, &[S]).unwrap();
        for _ in 0..3 {
            assert_eq!(fire_again(&mut m, &hotkeys, &held), Some(index));
        }
        let (first, held) = hold(&hotkeys, &mut m, K::k, &[S]).unwrap();
        let commands: Vec<&str> = std::iter::once(first)
            .chain((0..3).map_while(|_| fire_again(&mut m, &hotkeys, &held)))
            .map(|i| hotkeys[i].command.as_str())
            .collect();
        assert_eq!(commands, ["echo a", "echo b", "echo a", "echo b"]);
    }

    #[test]
    fn the_key_that_ends_a_chain_repeats_only_while_the_chain_stays_open() {
        // `h` is also a hotkey of its own, which the held `h` must not start.
        let (hotkeys, mut m) = loaded("super + r ; h\n\techo once\nsuper + s : h\n\techo again\nh\n\techo alone\n");
        assert!(hold(&hotkeys, &mut m, K::r, &[S]).is_none(), "the chain starts");
        let (index, held) = hold(&hotkeys, &mut m, K::h, &[]).unwrap();
        assert_eq!(hotkeys[index].command, "echo once");
        assert_eq!(fire_again(&mut m, &hotkeys, &held), None);
        assert!(hold(&hotkeys, &mut m, K::s, &[S]).is_none(), "the locked chain starts");
        let (index, held) = hold(&hotkeys, &mut m, K::h, &[]).unwrap();
        assert_eq!(hotkeys[index].command, "echo again");
        assert_eq!(fire_again(&mut m, &hotkeys, &held), Some(index));
        assert_eq!(fire_again(&mut m, &hotkeys, &held), Some(index));
    }

    #[test]
    fn only_the_current_hold_repeats() {
        let key = || PreparedKey { candidates: vec![K::j], modifiers: HashSet::new(), modifier_key: false };
        let mut repeat = HotkeyRepeat::default();
        let first = repeat.hold(44, key(), Vec::new());
        assert!(repeat.is_current(first) && repeat.holds(44) && !repeat.holds(45));
        let second = repeat.hold(45, key(), Vec::new());
        assert!(!repeat.is_current(first) && repeat.is_current(second));
        repeat.stop();
        assert!(!repeat.is_current(second) && !repeat.holds(45));
    }

    #[test]
    fn a_byte_that_is_not_utf8_costs_no_other_hotkey() {
        let (text, bad) = decode(b"# caf\xe9\nsuper + a\n\techo a\nsuper + b\n\techo \xff\n".to_vec());
        assert_eq!(bad, [1, 5]);
        let commands: Vec<String> = bsp_hotkeys::config::load_bindings(&text).hotkeys.into_iter().map(|h| h.command).collect();
        assert_eq!(commands, ["echo a", "echo \u{fffd}"]);
        assert_eq!(decode("# caf\u{e9}\n".into()), ("# caf\u{e9}\n".to_string(), vec![]));
    }

    #[test]
    fn a_fired_press_withholds_its_release() {
        let mut m = matcher(&["super + a"]);
        let mut p = route::Pairing::default();
        assert_eq!(key(&mut m, &mut p, 38, K::a, &[Modifier::Super], true), (Route::Swallow, Some(0)));
        // Before, this release reached the client (a release with no press).
        assert_eq!(key(&mut m, &mut p, 38, K::a, &[], false), (Route::Swallow, None));
    }

    #[test]
    fn a_forwarded_press_keeps_its_release_when_a_chain_starts_meanwhile() {
        let mut m = matcher(&["super + w ; h"]);
        let mut p = route::Pairing::default();
        assert_eq!(key(&mut m, &mut p, X, K::x, &[], true), (Route::Forward, None));
        assert_eq!(key(&mut m, &mut p, W, K::w, &[Modifier::Super], true), (Route::Swallow, None));
        // Before, the chain in progress swallowed this release.
        assert_eq!(key(&mut m, &mut p, X, K::x, &[Modifier::Super], false), (Route::Forward, None));
        assert_eq!(key(&mut m, &mut p, W, K::w, &[Modifier::Super], false), (Route::Swallow, None));
        assert_eq!(key(&mut m, &mut p, 43, K::h, &[], true), (Route::Swallow, Some(0)));
    }

    #[test]
    fn a_release_follows_its_press_across_a_reload_and_a_lock() {
        let mut m = matcher(&["super + a"]);
        let mut p = route::Pairing::default();
        key(&mut m, &mut p, 38, K::a, &[Modifier::Super], true);
        // Reloaded to nothing: the release is still withheld.
        let mut m = matcher(&[]);
        assert_eq!(key(&mut m, &mut p, 38, K::a, &[], false), (Route::Swallow, None));
        // A forwarded press, then a reload that binds its release: forwarded,
        // and fires nothing.
        key(&mut m, &mut p, 38, K::a, &[], true);
        let mut m = matcher(&["@a"]);
        assert_eq!(key(&mut m, &mut p, 38, K::a, &[], false), (Route::Forward, None));
        // Withheld, then the session locks: still withheld, nothing fires.
        let mut m = matcher(&["super + @a"]);
        key(&mut m, &mut p, 38, K::a, &[Modifier::Super], true);
        assert_eq!(route_key(&mut m, &mut p, 38, &[K::a], &held(&[Modifier::Super]), false, true, false), (Route::Swallow, None));
        // Pressed while locked, released after: forwarded both times.
        assert_eq!(route_key(&mut m, &mut p, 38, &[K::a], &held(&[Modifier::Super]), true, true, false), (Route::Forward, None));
        assert_eq!(key(&mut m, &mut p, 38, K::a, &[Modifier::Super], false), (Route::Forward, None));
    }

    #[test]
    fn a_release_with_no_press_seen_is_decided_by_the_matcher_as_before() {
        let mut m = matcher(&["@a"]);
        let mut p = route::Pairing::default();
        assert_eq!(key(&mut m, &mut p, 38, K::a, &[], false), (Route::Swallow, Some(0)));
        assert_eq!(key(&mut m, &mut p, X, K::x, &[], false), (Route::Forward, None));
    }

    #[test]
    fn a_replayed_chord_runs_and_forwards_the_press_and_its_release() {
        let mut m = matcher(&["~super + a", "super + @a"]);
        let mut p = route::Pairing::default();
        assert_eq!(key(&mut m, &mut p, 38, K::a, &[Modifier::Super], true), (Route::Forward, Some(0)));
        // The release follows the press to the client, and the release chord
        // does not fire (sxhkd's replay ends its grab, so it never sees it).
        assert_eq!(key(&mut m, &mut p, 38, K::a, &[Modifier::Super], false), (Route::Forward, None));
        // A replayed chain step goes to the client too.
        let mut m = matcher(&["~super + w ; h"]);
        assert_eq!(key(&mut m, &mut p, W, K::w, &[Modifier::Super], true), (Route::Forward, None));
        assert_eq!(key(&mut m, &mut p, W, K::w, &[Modifier::Super], false), (Route::Forward, None));
        assert_eq!(key(&mut m, &mut p, 43, K::h, &[], true), (Route::Swallow, Some(0)));
    }

    #[test]
    fn a_replayed_release_chord_keeps_its_press_and_release_withheld() {
        // `~@a`: forwarding only the release would hand the client a
        // release without a press.
        let mut m = matcher(&["super + ~@a"]);
        let mut p = route::Pairing::default();
        assert_eq!(key(&mut m, &mut p, 38, K::a, &[Modifier::Super], true), (Route::Swallow, None));
        assert_eq!(key(&mut m, &mut p, 38, K::a, &[Modifier::Super], false), (Route::Swallow, Some(0)));
    }

    const BTN_LEFT: u32 = 0x110;
    const BTN_RIGHT: u32 = 0x111;
    const BTN_MIDDLE: u32 = 0x112;

    fn btn(m: &mut Matcher, p: &mut route::Pairing, code: u32, mods: &[Modifier], pressed: bool) -> (Route, Option<usize>) {
        route_button(m, p, code, &held(mods), pressed, true)
    }

    #[test]
    fn a_bound_button_is_withheld_whole() {
        let mut m = matcher(&["super + button1", "super + @button3", "~button2"]);
        let mut p = route::Pairing::default();
        assert_eq!(btn(&mut m, &mut p, BTN_LEFT, &[Modifier::Super], true), (Route::Swallow, Some(0)));
        assert_eq!(btn(&mut m, &mut p, BTN_LEFT, &[], false), (Route::Swallow, None));
        // Other modifiers: the click is the client's (and the pointer actions').
        assert_eq!(btn(&mut m, &mut p, BTN_LEFT, &[], true), (Route::Forward, None));
        assert_eq!(btn(&mut m, &mut p, BTN_LEFT, &[Modifier::Super], false), (Route::Forward, None));
        // A release binding withholds the press.
        assert_eq!(btn(&mut m, &mut p, BTN_RIGHT, &[Modifier::Super], true), (Route::Swallow, None));
        assert_eq!(btn(&mut m, &mut p, BTN_RIGHT, &[Modifier::Super], false), (Route::Swallow, Some(1)));
        // `~`: runs and still clicks.
        assert_eq!(btn(&mut m, &mut p, BTN_MIDDLE, &[], true), (Route::Forward, Some(2)));
        assert_eq!(btn(&mut m, &mut p, BTN_MIDDLE, &[], false), (Route::Forward, None));
        // A release whose press was never seen is forwarded unfed.
        assert_eq!(btn(&mut m, &mut p, BTN_RIGHT, &[Modifier::Super], false), (Route::Forward, None));
    }

    #[test]
    fn buttons_are_left_alone_when_not_allowed_or_not_bound() {
        let mut m = matcher(&["super + button1"]);
        let mut p = route::Pairing::default();
        // Locked, inhibited or grabbed.
        assert_eq!(route_button(&mut m, &mut p, BTN_LEFT, &held(&[Modifier::Super]), true, false), (Route::Forward, None));
        assert_eq!(btn(&mut m, &mut p, BTN_LEFT, &[Modifier::Super], false), (Route::Forward, None));
        // Withheld, then locked before the release: still withheld, not run.
        btn(&mut m, &mut p, BTN_LEFT, &[Modifier::Super], true);
        assert_eq!(route_button(&mut m, &mut p, BTN_LEFT, &held(&[Modifier::Super]), false, false), (Route::Swallow, None));
        // An unbound button does not touch a chain in progress.
        let mut m = matcher(&["super + w ; button1"]);
        assert_eq!(key(&mut m, &mut p, W, K::w, &[Modifier::Super], true), (Route::Swallow, None));
        assert_eq!(btn(&mut m, &mut p, BTN_RIGHT, &[], true), (Route::Forward, None));
        assert_eq!(btn(&mut m, &mut p, BTN_RIGHT, &[], false), (Route::Forward, None));
        assert_eq!(btn(&mut m, &mut p, BTN_LEFT, &[], true), (Route::Swallow, Some(0)));
    }

    #[test]
    fn wheel_notches_fire_button_4_to_7() {
        let mut m = matcher(&["super + button4", "~super + button5"]);
        let mut w = route::WheelSteps::default();
        let sup = held(&[Modifier::Super]);
        // One notch up: fired, and the scroll is withheld.
        assert_eq!(route_wheel(&mut m, &mut w, true, Some(-120.0), &sup, true), (false, vec![0]));
        // Two at once fire twice.
        assert_eq!(route_wheel(&mut m, &mut w, true, Some(-240.0), &sup, true), (false, vec![0, 0]));
        // Quarter notches: withheld, firing on the fourth.
        for _ in 0..3 {
            assert_eq!(route_wheel(&mut m, &mut w, true, Some(-30.0), &sup, true), (false, vec![]));
        }
        assert_eq!(route_wheel(&mut m, &mut w, true, Some(-30.0), &sup, true), (false, vec![0]));
        // Down is `~`: it fires and still scrolls.
        assert_eq!(route_wheel(&mut m, &mut w, true, Some(120.0), &sup, true), (true, vec![1]));
        // Without super, or not allowed, or sideways (unbound): just scrolls.
        assert_eq!(route_wheel(&mut m, &mut w, true, Some(-120.0), &held(&[]), true), (true, vec![]));
        assert_eq!(route_wheel(&mut m, &mut w, true, Some(-120.0), &sup, false), (true, vec![]));
        assert_eq!(route_wheel(&mut m, &mut w, false, Some(-120.0), &sup, true), (true, vec![]));
        assert_eq!(route_wheel(&mut m, &mut w, true, None, &sup, true), (true, vec![]));
    }

    #[test]
    fn chords_naming_lock_or_mod2_never_fire() {
        let mut m = matcher(&["lock + a", "mod2 + a", "super + b"]);
        let mut p = route::Pairing::default();
        let caps_num = ModifiersState { caps_lock: true, num_lock: true, ..Default::default() };
        let mods: Vec<Modifier> = resolve_modifiers(&caps_num).into_iter().collect();
        assert_eq!(key(&mut m, &mut p, 38, K::a, &mods, true), (Route::Forward, None));
        let with_super = ModifiersState { logo: true, caps_lock: true, num_lock: true, ..Default::default() };
        let mods: Vec<Modifier> = resolve_modifiers(&with_super).into_iter().collect();
        assert_eq!(key(&mut m, &mut p, 56, K::b, &mods, true), (Route::Swallow, Some(2)));
        let loaded = bsp_hotkeys::config::load("lock + a\n\ttrue\nsuper + mod2 + a\n\ttrue\nsuper + a\n\ttrue\n");
        assert_eq!(loaded.iter().map(names_lock_modifier).collect::<Vec<_>>(), vec![true, true, false]);
    }

    #[test]
    fn lock_modifiers_do_not_change_the_resolved_set() {
        let plain = ModifiersState { logo: true, ..Default::default() };
        let locked = ModifiersState { logo: true, caps_lock: true, num_lock: true, ..Default::default() };
        assert_eq!(resolve_modifiers(&plain), resolve_modifiers(&locked));
        assert_eq!(resolve_modifiers(&locked), HashSet::from([Modifier::Mod4]));
    }

    /// `us,us(colemak)` with the Caps key `Caps_Lock` in the first layout
    /// and a plain `BackSpace` in the second. Stock xkeyboard-config gives
    /// that `BackSpace` the action `LockMods(Lock)` (`<CAPS>` is in
    /// `modifier_map Lock`, and the compat interpret `Any+Exactly(Lock)`
    /// matches it), so there it really toggles Caps Lock and is a modifier
    /// key; here its actions are written out, `NoAction` in the second.
    fn caps_backspace_keymap() -> xkbcommon::xkb::Keymap {
        use xkbcommon::xkb;
        let text = r#"xkb_keymap {
            xkb_keycodes { include "evdev+aliases(qwerty)" };
            xkb_types { include "complete" };
            xkb_compat { include "complete" };
            xkb_symbols {
                include "pc+us+us(colemak):2+inet(evdev)"
                replace key <CAPS> {
                    symbols[1] = [ Caps_Lock ], actions[1] = [ LockMods(modifiers=Lock) ],
                    symbols[2] = [ BackSpace ], actions[2] = [ NoAction() ]
                };
            };
        };"#;
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        xkb::Keymap::new_from_string(&context, text.to_owned(), xkb::KEYMAP_FORMAT_TEXT_V1, xkb::KEYMAP_COMPILE_NO_FLAGS)
            .expect("the us,us(colemak) test keymap compiles: is xkeyboard-config installed?")
    }

    #[test]
    fn a_key_that_is_a_modifier_only_in_another_layout_is_an_ordinary_key() {
        let keymap = caps_backspace_keymap();
        // Colemak active: the Caps key is `BackSpace`, sets nothing, and is
        // matched as `BackSpace` before the first layout's `Caps_Lock`.
        let k = prepare_in(&keymap, 1, CAPS, &[S], true, &[SUPER_L]);
        assert_eq!(k, PreparedKey { candidates: vec![K::BackSpace, K::Caps_Lock], modifiers: held(&[S]), modifier_key: false });
        let mut m = matcher(&["super + BackSpace"]);
        let mut p = route::Pairing::default();
        // The binding fires and the client sees neither half.
        assert_eq!(key_in(&keymap, 1, &mut m, &mut p, CAPS, &[S], true, &[SUPER_L]), (Route::Swallow, Some(0)));
        assert_eq!(key_in(&keymap, 1, &mut m, &mut p, CAPS, &[S], false, &[SUPER_L]), (Route::Swallow, None));
        // Without the binding it is typed: both halves reach the client.
        assert_eq!(key_in(&keymap, 1, &mut m, &mut p, CAPS, &[], true, &[]), (Route::Forward, None));
        assert_eq!(key_in(&keymap, 1, &mut m, &mut p, CAPS, &[], false, &[]), (Route::Forward, None));
        // The first layout active: the same key is Caps Lock, a modifier
        // key, matched as `Caps_Lock` only, so the second layout's
        // `BackSpace` binding does not fire on it.
        let k = prepare_in(&keymap, 0, CAPS, &[S], true, &[SUPER_L]);
        assert_eq!(k, PreparedKey { candidates: vec![K::Caps_Lock], modifiers: held(&[S]), modifier_key: true });
        assert_eq!(key_in(&keymap, 0, &mut m, &mut p, CAPS, &[S], true, &[SUPER_L]), (Route::Forward, None));
        assert_eq!(key_in(&keymap, 0, &mut m, &mut p, CAPS, &[S], false, &[SUPER_L]), (Route::Forward, None));
        // The real BackSpace key still fires it in either layout.
        assert_eq!(key_in(&keymap, 0, &mut m, &mut p, BACKSPACE, &[S], true, &[SUPER_L]), (Route::Swallow, Some(0)));
        assert_eq!(key_in(&keymap, 0, &mut m, &mut p, BACKSPACE, &[S], false, &[SUPER_L]), (Route::Swallow, None));
    }

    #[test]
    fn caps_as_control_fires_a_release_binding_on_caps_lock() {
        // `caps:ctrl_modifier`: the key's symbol is `Caps_Lock`, but it sets
        // `control`, which Smithay has applied when the filter runs.
        let keymap = names_keymap("us", "", "caps:ctrl_modifier");
        let k = prepare_in(&keymap, 0, CAPS, &[Modifier::Control], true, &[]);
        assert_eq!(k, PreparedKey { candidates: vec![K::Caps_Lock], modifiers: held(&[]), modifier_key: true });
        let mut m = matcher(&["@Caps_Lock", "ctrl + @Caps_Lock", "ctrl + a"]);
        let mut p = route::Pairing::default();
        // A tap fires `@Caps_Lock`; the client gets both halves.
        assert_eq!(key_in(&keymap, 0, &mut m, &mut p, CAPS, &[Modifier::Control], true, &[]), (Route::Forward, None));
        assert_eq!(key_in(&keymap, 0, &mut m, &mut p, CAPS, &[], false, &[]), (Route::Forward, Some(0)));
        // Held as Control: `ctrl + a` fires, and the release of Caps still
        // fires `@Caps_Lock` (as `@Super_L` after `super + a`), never
        // `ctrl + @Caps_Lock`.
        key_in(&keymap, 0, &mut m, &mut p, CAPS, &[Modifier::Control], true, &[]);
        assert_eq!(key_in(&keymap, 0, &mut m, &mut p, A, &[Modifier::Control], true, &[CAPS]), (Route::Swallow, Some(2)));
        assert_eq!(key_in(&keymap, 0, &mut m, &mut p, A, &[Modifier::Control], false, &[CAPS]), (Route::Swallow, None));
        assert_eq!(key_in(&keymap, 0, &mut m, &mut p, CAPS, &[], false, &[]), (Route::Forward, Some(0)));
    }

    #[test]
    fn a_tap_of_super_on_plain_us_fires_its_release_binding() {
        let mut m = matcher(&["@Super_L", "super + @Super_R"]);
        let mut p = route::Pairing::default();
        US.with(|us| {
            let k = prepare_in(us, 0, SUPER_L, &[S], true, &[]);
            assert_eq!(k, PreparedKey { candidates: vec![K::Super_L], modifiers: held(&[]), modifier_key: true });
            assert_eq!(key_in(us, 0, &mut m, &mut p, SUPER_L, &[S], true, &[]), (Route::Forward, None));
            assert_eq!(key_in(us, 0, &mut m, &mut p, SUPER_L, &[], false, &[]), (Route::Forward, Some(0)));
            // Super_R pressed while Super_L is held keeps `mod4` on its press
            // (`held_elsewhere`) but not on its release: `super + @Super_R`
            // never fires, as in sxhkd.
            key_in(us, 0, &mut m, &mut p, SUPER_L, &[S], true, &[]);
            let k = prepare_in(us, 0, SUPER_R, &[S], true, &[SUPER_L]);
            assert_eq!(k.modifiers, held(&[S]));
            assert_eq!(key_in(us, 0, &mut m, &mut p, SUPER_R, &[S], true, &[SUPER_L]), (Route::Forward, None));
            assert_eq!(key_in(us, 0, &mut m, &mut p, SUPER_R, &[S], false, &[SUPER_L]), (Route::Forward, None));
            assert_eq!(key_in(us, 0, &mut m, &mut p, SUPER_L, &[], false, &[]), (Route::Forward, Some(0)));
        });
    }

    #[test]
    fn locking_keys_are_always_forwarded_and_leave_a_chain_alone() {
        let mut p = route::Pairing::default();
        US.with(|us| {
            for code in [CAPS, NUM_LOCK] {
                assert!(prepare_in(us, 0, code, &[], true, &[]).modifier_key, "keycode {code}");
            }
            // Bound: it fires and still reaches the client, both halves.
            let mut m = matcher(&["Num_Lock"]);
            assert_eq!(key_in(us, 0, &mut m, &mut p, NUM_LOCK, &[], true, &[]), (Route::Forward, Some(0)));
            assert_eq!(key_in(us, 0, &mut m, &mut p, NUM_LOCK, &[], false, &[]), (Route::Forward, None));
            // Mid-chain, bound nowhere, Caps Lock and Num Lock go to the
            // client and the chain goes on.
            let mut m = matcher(&["super + w ; h"]);
            assert_eq!(key_in(us, 0, &mut m, &mut p, W, &[S], true, &[SUPER_L]), (Route::Swallow, None));
            assert_eq!(key_in(us, 0, &mut m, &mut p, W, &[S], false, &[SUPER_L]), (Route::Swallow, None));
            for code in [CAPS, NUM_LOCK] {
                assert_eq!(key_in(us, 0, &mut m, &mut p, code, &[], true, &[]), (Route::Forward, None), "keycode {code}");
                assert_eq!(key_in(us, 0, &mut m, &mut p, code, &[], false, &[]), (Route::Forward, None), "keycode {code}");
            }
            assert_eq!(key_in(us, 0, &mut m, &mut p, 43, &[], true, &[]), (Route::Swallow, Some(0)));
        });
    }
}
