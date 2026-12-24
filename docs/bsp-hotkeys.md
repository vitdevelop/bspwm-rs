# bsp-hotkeys

The bundled replacement for sxhkd: it reads your existing `sxhkdrc` and matches key presses inside the compositor, since Wayland clients cannot grab keys globally.

## Scope

- sxhkdrc syntax: modifiers, keysyms, `{a,b,c}` expansion, `{1-9}` ranges, `_` for an empty choice, comments, line continuation.
- Chords (`super + w ; h`), key release bindings (`@`), and replay (`~`).
- Pointer button bindings (`super + button1`, the wheel as `button4`..`button7`), see "Key and button routing".
- Synchronous commands (a command line starting with `;`), see "Synchronous commands".
- Pointer bindings for moving and resizing floating windows, as bspwm's `pointer_action` settings do.
- Commands run through `sh -c`, like sxhkd; commands that are plain `bspc` calls go straight to `bsp-ipc`'s command parser, skipping the process spawn.
- Config reload on `SIGUSR1`, matching sxhkd.
- An extension over sxhkd: touchpad-gesture and lid/tablet-mode switch bindings (`gesture:swipe:3:left`, `switch:lid:on`), see "Gesture and switch bindings".

## Gesture and switch bindings

Not in sxhkd. A binding's chain can name a touchpad gesture or a switch instead of a key chord; the command side, `{}` expansion and command cycling work as for key bindings, and `SIGUSR1` reloads them with the rest of the file.

```
# 3-finger swipe left/right: next/previous desktop on this monitor
gesture:swipe:3:{left,right}
    bspc desktop -f {next,prev}.local

# 4 fingers, each direction: swap with the neighbour that way
gesture:swipe:4:{left,right,up,down}
    bspc node -s {west,east,north,south}

# modifiers held when the gesture begins
super + gesture:pinch:4:{in,out}
    bspc node -t {tiled,fullscreen}

gesture:hold:3
    rofi -show drun

# lid closed / opened: the internal panel off / on, its windows on the other
# screen (safe to run at any time: refused when it is the only screen)
switch:lid:{on,off}
    bspc output eDP-1 --{off,on}

# tablet mode on / off
switch:tablet:{on,off}
    {onboard,pkill onboard}
```

| Word | Fires |
| --- | --- |
| `gesture:swipe:N:left\|right\|up\|down` | Once per swipe of `N` fingers, as soon as its travel along the dominant axis reaches `trigger::SWIPE_THRESHOLD` (100 units, libinput's accelerated pointer units; a third of Hyprland's 300-unit workspace swipe; sway has no distance threshold and decides at the end) |
| `gesture:pinch:N:in\|out` | Once per pinch, as soon as its scale drops below 0.9 (`in`) or rises above 1.1 (`out`), sway's own `min_scale_delta` of 0.1 |
| `gesture:hold:N` | When an `N`-finger hold ends without libinput cancelling it (moving the fingers cancels it) |
| `switch:lid:on\|off` | Lid closed (`on`) or opened (`off`) |
| `switch:tablet:on\|off` | Tablet mode entered (`on`) or left (`off`) |

- Modifiers (`super + gesture:…`) are matched exactly, like a chord's, against what is held when the gesture begins; a switch takes none. Release (`@`), replay (`~`) and chains (`;`, `:`) do not apply; such a chain, an unknown word or a finger count of 0 is skipped like an unknown keysym.
- Ordinary sxhkd files load exactly as before: sxhkd splits a chain at `:`, so `gesture:swipe:3:left` was four chords starting with the non-keysym `gesture` and was dropped. Only a chain naming a `gesture:`/`switch:` word is read as one.
- Who gets the gesture: if any binding names its type and finger count (with the modifiers held at its begin), the whole gesture, begin to end, goes to the compositor and none of it to clients, even when its direction is unbound. Every other gesture reaches clients through `zwp_pointer_gestures_v1` as before. A gesture begun while the session is locked, the pointer is grabbed or the focused client inhibits shortcuts goes to clients (or the lock screen, or the grab); a binding that would complete after the session locks is not run.
- Switch bindings do not run while the session is locked: sway runs a `bindswitch` under a lock only when it is declared `--locked`, and this grammar has no such flag. A shortcuts inhibitor does not block them. Nothing else happens on a switch: logind already suspends on a closed lid.
- A switch binding also runs when libinput reports a switch that is already on as its device is added (`libinput_switch_state` in `libinput.h`: a `SWITCH_TOGGLE` with state on is sent for a device added while its switch is on). So `switch:lid:on` and `switch:tablet:on` run at compositor start when the lid is already closed or the machine is already in tablet mode, and probably again when the session resumes after a VT switch (the devices are added again). sway does the same, and it is what lets `switch:lid:on` turn the laptop panel off when starting docked. Write such a command so it is safe to run at any time: turn an output off or on, not a screen locker, which would lock the session at every start with the lid shut. (`bspc output NAME --off` moves its windows to another screen and is refused for the only one that is on; `wlopm` only darkens it.) A binding skipped because the session is locked is not repeated.
- Binding `gesture:hold:1` or `gesture:hold:2` swallows the holds libinput uses to stop kinetic scrolling (a finger resting on the touchpad stops a coasting scroll), so clients no longer see them and a fling keeps coasting. Use 3 or more fingers for hold bindings.
- Each touchpad keeps its own gesture: the swallow-or-forward decision and the recogniser are per device, so two touchpads (or a touchpad and a second one on a dock) cannot mix their gestures.
- Only the DRM backend (`--features real`) sees gestures and switches; the nested backend has none.

## Binding execution

Decision: a binding that is one `bspc` call with only literal arguments runs in-process; everything else runs through `sh -c`, as sxhkd does. `dispatch::classify` (below) implements the classification; actually running the in-process path is left to `bsp-compositor` (`bsp-ipc::command::parse` then `exec::execute`, not `bsp-core` directly — `bsp-core` has no command grammar of its own, that's `bsp-ipc`'s job).

| Command shape | Path | Example |
| --- | --- | --- |
| Single `bspc` call, literal arguments | Parsed once at load, sent straight to `bsp-ipc::command::parse` | `bspc node -f west` |
| Any shell feature: `$VAR`, `$(…)`, pipes, `&&`, `\|\|`, `;`, redirects | `sh -c`, spawned | `bspc node -f west \|\| bspc monitor -f west` |
| Anything that is not `bspc` | `sh -c`, spawned | `alacritty` |

- Why: skips spawning `sh` and `bspc` on every press of frequent keys, and applies commands in key-press order with no process races.
- Equivalence: the in-process path must produce the same state change, events and `subscribe` output as the socket path; a test runs each binding both ways and compares. Not implemented yet — needs a real `bsp-compositor` integration to compare against, not just this crate's classification.
- Off switch: `bspc config hotkeys_inline_bspc false` forces every binding through the shell. Default is `true`. Implemented and live-verified in `bsp-compositor` (`docs/bsp-compositor.md` Hotkeys and config progress) — `dispatch::classify` itself has no such switch (it has no access to `bsp-core::Settings`) and stays unaware of it by design; honoring it is `bsp-compositor`'s job, checking the setting before acting on a `Dispatch::InlineBspc` result. `LoadedHotkey::command` (`config::load`'s output type) keeps the binding's expanded command text verbatim alongside `dispatch` for exactly this: a caller forcing the shell path for an otherwise-`InlineBspc` binding needs the *original* text, not a re-join of `dispatch`'s already-split tokens (lossy for a token that itself contained a literal quote character).

## Key and button routing

sxhkd never decides what a client sees: X11 does, through sxhkd's passive grabs (`src/grab.c` `grab_key_button_checked()`, `XCB_GRAB_MODE_SYNC`) and the `xcb_allow_events()` it answers each event with (`src/sxhkd.c` `key_button_event()`: `REPLAY_*` for a `~` chord, `SYNC_*` otherwise). A passive grab activates on a press and lasts until the release, so a client sees both halves of a press or neither. `route` states that rule for a compositor that forwards or withholds each event itself:

- A press is withheld when the matcher used it (`Continue`/`Fire`) without `~`, or when a release (`@`) chord could fire on its release (`Matcher::release_could_fire`, asked after the feed): `super + @Return` withholds the press of Return, or the client sees Return held down forever and auto-repeats it. A `~` chord forwards the press, and so its release (`route::press_route`); sxhkd's `XCB_ALLOW_REPLAY_KEYBOARD` hands the client the rest of the grab too, so a release chord on the same key does not fire there either.
- A release goes where its press went (`route::Pairing`, kept by the compositor per keycode or evdev button code across reloads, session locks, keymap changes and aborted chains) and is fed to the matcher only when its press was withheld (`route::release_feeds`): on X11 only the grab that took the press delivers the release to sxhkd. A release whose press was never seen is decided by the matcher as before (keys) or forwarded unfed (buttons).
- `~@` (replayed release) fires but forwards nothing: the press was withheld, and a lone release would mean nothing to the client.
- A modifier key always reaches the client, both halves (`Pairing::press_modifier`): on X11 the server's modifier state reaches every client in its later events whatever sxhkd grabbed, while a Wayland client learns it only from the `wl_keyboard.modifiers` that goes out with a forwarded key event. Its press is still fed to the matcher, and its release when an ordinary key's would be (the press started, advanced or fired a chain, or a release chord could fire on its release), so `Super_L`, `@Super_L` and chains fire. Which keys are modifier keys, and which modifiers each sets, `bsp-compositor` reads from the keymap for the keycode in the active layout (the real modifiers its press sets, latches or locks, as sxhkd's `modfield_from_keycode()` reads the X modifier map), so Caps Lock under `caps:ctrl_modifier` sets `control`, and a key that is a modifier only in another layout is an ordinary key; a key that sets none but whose active-layout symbol is one `matcher::is_modifier_key` names (a layout group key) is still always forwarded. Both halves are matched without the modifiers the key itself sets: sxhkd's `parse_event()` (`src/parse.c`) takes the key's own modifiers (`modfield_from_keycode()`) out of a release's state, and X reports a press with the state from before the key, while Smithay has already applied the key. So `@Super_L` fires on a tap of Super, also with another key (`super + a`) typed in between, as in sxhkd; `super + @Super_L` never fires, as in sxhkd; `super + Super_L` fires only while the other Super key is held. A bare modifier, bound nowhere, still leaves a chain in progress alone.
- Pointer buttons are matched as their X11 number (`route::x11_button`, xf86-input-libinput's `btn_linux2xorg()`), and a wheel notch (120 high-resolution units, `route::WheelSteps`) as a press and release of button 4 (up), 5 (down), 6 (left) or 7 (right) (`route::wheel_button`), as the X server emulates them for core clients. A button press is fed only when some chord names that button (sxhkd sees only what it grabs), so unbound clicks never end a chain.
- The lock modifiers (`Modifier::is_lock`: `lock`, `mod2`) are dropped from the held set before matching, as sxhkd's `key_button_event()` masks `num_lock | caps_lock | scroll_lock` off the event (`get_lock_fields()`): Caps Lock and Num Lock never break a chord, and a chord naming `lock` or `mod2` never fires (the compositor warns about it at load).

## Synchronous commands

sxhkd: a command line starting with `;` is synchronous (`src/types.c` `make_hotkey()`: `hk->sync`, the `;` and the blanks after it removed by `lgraph()`); `src/helpers.c` `spawn(cmd, sync)` then `wait()`s for the command's own process instead of a double-fork's intermediate one, so sxhkd handles nothing until it exits (and, holding a synchronous grab, freezes the keyboard). `dispatch::split_sync` strips the marker at load (`LoadedHotkey::sync`, `LoadedTrigger::sync`); `dispatch::CommandQueue` keeps commands in key order without blocking: while a synchronous command runs, later hotkey commands (in-process `bspc` calls included) queue behind it, at most `SYNC_QUEUE_CAP` (32, later ones dropped), and after `SYNC_TIMEOUT` (10 s) the queue goes on without it. Keys are still matched meanwhile; only commands wait. A blocked Wayland compositor would freeze every client, so neither sxhkd's stop nor its unlimited wait is reproduced.

## Modules

| Module | Holds |
| --- | --- |
| `lexer` | Groups an sxhkdrc file's lines into raw (chain, command) pairs |
| `expand` | `{}`/range expansion of a raw pair into concrete (chain, command) pairs |
| `binding` | Parses an expanded chain string into `Chord`s: modifiers, keysym/button, press/release/replay/lock-chain |
| `token` (private) | The `get_token` splitter `expand` and `binding` both need, on different separators |
| `matcher` | Chord-chain state machine fed by key/button events; reports `Pass`/`Continue`/`Fire { index }` |
| `dispatch` | Classifies a command as an in-process `bspc` call or a shell command (`Dispatch::InlineBspc`/`Shell`); synchronous commands (`split_sync`, `CommandQueue`) |
| `route` | Whether a key or button event goes to the client (`press_route`, `release_route`, `Pairing`), evdev button and wheel mapping to `buttonN` (`x11_button`, `wheel_button`, `WheelSteps`) |
| `config` | Loads a whole sxhkdrc file in one call (`config::load`, `config::load_bindings`), plus its path resolution (`config::resolve_path`) |
| `trigger` | Gesture and switch bindings: parsing `gesture:`/`switch:` chains, the gesture recogniser (`Recognizer`) and the binding table with the swallow decision (`TriggerMatcher`) |

## Hotkeys and config progress

`lexer`, `expand`, `binding` and `matcher` are done and fully unit-tested against sxhkd 0.6.2's own source (`github.com/baskerville/sxhkd`, `src/parse.c`/`src/types.c`): `load_config()`'s line-grouping state machine (comment/chain/command classification, indentation trimming, `\` line continuation, which drops the `\` and the next line's leading whitespace), `process_hotkey()`/`extract_chunks()`/`render_next()`'s `{}`/range expansion, `parse_chain()`/`parse_modifier()`/`parse_button()`'s chord parsing, and `find_hotkey()`/`match_chord()`'s chain-matching state machine — reproduced field for field and branch for branch, including easy-to-miss bspwm quirks kept rather than "fixed":

- The *leftmost* `{}` group in a string is the fastest-changing one when several appear together (the reverse of a typical odometer).
- A `\`-continued line's own first character still decides whether it continues a chain or a command, so an indented continuation silently misclassifies.
- `:` (versus `;`) between two chords in a chain sets the *preceding* chord's `lock_chain`, not the next one's.
- A chord name's `~` (replay) and `@` (release) prefixes must appear in that order; `@~w` tries to parse `~w` as a keysym name and fails, it does not parse as a released, replayed `w`.
- A chord's modifiers must match the held set *exactly* — holding one extra, unrelated modifier breaks an otherwise-matching chord; `any` is a wildcard only when it is a chord's entire modifier list.
- When an event breaks an in-progress chain, that same event is retried immediately against every hotkey from scratch (not just swallowed) — if it happens to match some other, unrelated single-chord hotkey that was only being ignored because a chain was in progress, that hotkey fires on this same keypress.

Chord parsing resolves keysym *names* via `xkbcommon::xkb::keysym_from_name` (sxhkd keeps its own name table, `nks_dict`; this crate's one allowed dependency beyond the standard library is `xkbcommon`, precisely for this). `alt`/`super`/`hyper`/`meta`/`mode_switch` are kept as symbolic `Modifier` variants rather than resolved to a bitmask, since bspwm itself resolves them *dynamically* against the current keyboard mapping (`modfield_from_keysym()`) — there is no fixed bit to hardcode, and doing so needs a live keymap that belongs to `bsp-compositor`'s seat, not this crate. `matcher` is kept free of X11-specific side effects for the same reason: no passive key grabs (Wayland has none), no `alarm()`-driven chain timeout (a timer is `bsp-compositor`'s event loop's job), no `status_fifo` reporting, and a fixed `Escape` abort key (sxhkd's default `abort_chord`) instead of a configurable one.

`Modifier::canonical` (`binding.rs`) collapses `Alt`/`Super`/`ModeSwitch` onto the real `Mod1`/`Mod4`/`Mod5` bit they name on essentially every keymap in practical use — the same real-bit identity `alt`/`super`/`mode_switch` and `mod1`/`mod4`/`mod5` have on X11 itself (sxhkd's own `modfield_from_keysym(Alt_L)`/`(Super_L)` and its hardcoded `mode_switch` → `XCB_MOD_MASK_5`, `src/parse.c` `parse_modifier()`). `matcher::modifiers_match` runs both a chord's modifiers and the live held set through it before comparing, so a chord written `mod1 + x` matches a held set `bsp-compositor` resolved as `alt` (or vice versa) — without it, the exact-set match below would treat them as unrelated modifiers. `hyper`/`meta` are *not* covered by `canonical`, since which real bit (if any) they alias to is genuinely keymap-dependent, not a fixed constant; resolving them is `bsp-compositor::hotkeys::canonicalize_virtual_modifiers`'s job instead (`docs/bsp-compositor.md` Hotkeys and config progress), rewriting a loaded chord's `Hyper`/`Meta` modifiers to whichever real bit the live keymap backs them with, once, when sxhkdrc is loaded.

`dispatch::classify` is this project's own extension, not a ported bspwm behavior (sxhkd always spawns `sh -c`, no exceptions) — see "Binding execution" above for its rules. It only classifies and tokenizes; it stays free of `bsp-ipc` on purpose, so actually dispatching a `Dispatch::InlineBspc` (or honoring `hotkeys_inline_bspc`) is left to `bsp-compositor`. `config::load` ties `lexer`/`expand`/`binding`/`dispatch` together into one call over a whole file; `config::resolve_path` matches sxhkd's own `$XDG_CONFIG_HOME/sxhkd/sxhkdrc` (else `$HOME/.config/sxhkd/sxhkdrc`) lookup (`src/sxhkd.c` `main()`).

**Wired into `bsp-compositor`** (`crate::hotkeys`, `docs/bsp-compositor.md` Nested compositor / Hotkeys progress) and live-verified: sxhkdrc is read at startup, every keyboard event is matched, and a completed chain dispatches either inline or via a spawned shell, confirmed against a running compositor and a real client for all three paths — `Dispatch::Shell`, `Dispatch::InlineBspc`, and a chord using an explicit `shift` modifier. That live test caught two real bugs, both fixed:

- `dispatch::classify`'s `InlineBspc` tokens include the literal leading word `bspc` (it is a tokenized command line); `bsp_ipc::command::parse` expects only the arguments after that, the same way the real `bspc` binary strips its own `argv[0]`. Fixed in `bsp-compositor`, not here — `dispatch::classify` itself is unchanged and correct, this was purely a call-site mismatch.
- Matching a chord's keysym against Smithay's shift-*resolved* symbol (`KeysymHandle::modified_sym()`) made any chord with an explicit `shift` modifier unmatchable: holding Shift turns the incoming symbol from `a` into `A`, which nothing parsed from the sxhkdrc text `a` would ever equal. Fixed by matching on `KeysymHandle::raw_syms()`'s level-0 symbol instead (Smithay's equivalent of bspwm's `parse_event()` always reading column 0), letting the live modifier state and the fixed base symbol act as two independent conditions — exactly `match_chord()`'s own design. Neither of these was a `bsp-hotkeys` bug: this crate's own 64 unit tests, including several exercising `shift`-modified chords with real `xkbcommon` keysym resolution, all passed throughout — the mismatch only existed in how `bsp-compositor` fed it live keyboard state.

**`SIGUSR1` config reload is wired in and live-verified** (`hotkeys::reload`, `docs/bsp-compositor.md` Hotkeys and config progress): re-reading sxhkdrc from scratch and rebuilding the matcher, confirmed by swapping sxhkdrc mid-run and checking the old binding stopped firing while the new one worked. `bspwmrc` is also read and run at startup now (`crate::bspwmrc`, same doc).

**`bspc config hotkeys_inline_bspc` is wired in and live-verified** (`ipc::try_hotkeys_inline_bspc`, `docs/bsp-compositor.md` Hotkeys and config progress): a compositor-local `bool` on `State`, since `bsp-core::Settings`' own module doc comment reserves this kind of compositor-only, non-tree-engine setting for `bsp-compositor` (`docs/bsp-core.md`). Confirmed live over the socket (default `true`, set/get round-trips, an invalid value rejected) and via real key presses in both states: with the flag `true`, a hotkey bound to `bspc config border_width 7` changed `border_width` in-process, no shell spawned; with the flag set `false`, the identical key press left `border_width` unchanged, since forcing the binding through `sh -c "bspc config border_width 7"` fails silently (no real `bspc` binary on `PATH` in this environment) — the expected, distinguishing behavior of the off switch.

**Pointer bindings (`bspc config pointer_modifier`/`pointer_action1..3`/`click_to_focus`) are wired in and live-verified** — entirely in `bsp-compositor` (`crate::pointer_action`, `docs/bsp-compositor.md` Hotkeys and config progress), not this crate: bspwm's `pointer_action` system is X11 passive-grab-driven, not an sxhkdrc concept, so it doesn't touch `bsp-hotkeys`' chord grammar or matcher at all. `binding::Key::Button`/`binding::parse_button` remain genuinely unwired — an sxhkdrc line binding a command to a bare pointer button press (sxhkd's own, separate button-chord feature) still does nothing.

## Public functions

| Function | Signature | Behavior |
| --- | --- | --- |
| `lexer::parse` | `fn(&str) -> Vec<RawBinding>` | Groups a whole sxhkdrc file's lines into raw (chain, command) pairs, before expansion |
| `expand::expand` | `fn(&str, &str) -> Vec<ExpandedBinding>` | Expands every `{}`/range sequence in one raw pair, zipping the chain and command sides index for index. Stops after `MAX_EXPANSIONS` (1024) pairs |
| `expand::MAX_EXPANSIONS` | `usize` | The cap on pairs per binding. Not in sxhkd: the count is the product of every group's size, so ten `{1-9}` groups (3.5 billion pairs) hung loading, and the `expand_never_panics` fuzz test could run for minutes on such a random seed. Real bindings are tens of pairs |
| `binding::parse_chain` | `fn(&str) -> Result<Vec<Chord>, UnknownName>` | Parses an expanded chain string into its chords: modifiers, keysym/button, press/release/replay/lock-chain |
| `Modifier::canonical` | `fn(self) -> Modifier` | Collapses `Alt`/`Super`/`ModeSwitch` onto the real `Mod1`/`Mod4`/`Mod5` bit they name, for comparing a chord's modifiers against a live held set resolved either way |
| `Modifier::is_lock` | `fn(self) -> bool` | `Lock` and `Mod2` (Caps Lock, Num Lock): removed from the held set before matching, as sxhkd removes its lock fields from every event; a chord naming one never fires |
| `Matcher::new` | `fn(Vec<Vec<Chord>>) -> Matcher` | Builds a matcher over every configured chain |
| `Matcher::with_cycles` | `fn(Vec<Vec<Chord>>, Vec<Option<Cycle>>) -> Matcher` | Like `new`, with each chain's command-cycling state (sxhkd's `hk->cycle`) |
| `Matcher::from_hotkeys` | `fn(&[LoadedHotkey]) -> Matcher` | Builds a matcher over loaded hotkeys' chords and cycles; the call `bsp-compositor` should use instead of `new` for cycling to work |
| `Matcher::feed` | `fn(&mut self, &KeyEvent) -> Outcome` | Advances every chain's progress against one input event; reports `Pass`/`Continue`/`Fire { index }`. While a chain is in progress, `Escape` (sxhkd's `abort_chord`) aborts it and is swallowed (`Continue`), and a bare modifier press is `Pass` unless a chord is bound to that keysym. The held `lock`/`mod2` are ignored (`Modifier::is_lock`) |
| `Matcher::feed_with_replay` | `fn(&mut self, &KeyEvent) -> Fed` | `feed`, also reporting in `Fed::replay` whether a matched chord (fired, or a chain step that advanced; also on the fresh retry after an abort) carries `~` — sxhkd's `find_hotkey()` `replay_event` |
| `Matcher::release_could_fire` | `fn(&self, Key, &HashSet<Modifier>) -> bool` | Whether a chain considered in the current state expects, next, a release of that key with exactly those modifiers; changes nothing. The compositor withholds a press when it is true. For a modifier key the modifiers are the held set without the key's own (read from the keymap by `bsp-compositor`) |
| `Matcher::dry_run` | `fn(&self, &KeyEvent) -> DryRun` | What feeding a copy would give, changing nothing: `DryRun::fed`, the `Fed` that `feed_with_replay` would return (the abort and fresh retry included), and `DryRun::release_could_fire`, what `release_could_fire` would then say for the event's key and modifiers. Built on the same scan as `feed` and `would_match`; the compositor asks it for a wheel turn short of a whole notch instead of cloning the matcher |
| `matcher::is_modifier_key` | `fn(Key) -> bool` | Whether a key is a modifier key's symbol (Shift, Control, Alt, Meta, Super, Hyper, Caps/Shift Lock, `Num_Lock`, `Mode_switch`, the ISO level/group keys): a chain in progress ignores a bare one that no chord names. `bsp-compositor` decides from the keymap whether a key is a modifier key and uses this only for a key that sets no real modifier (a layout group key), which it still always forwards |
| `Matcher::binds` | `fn(&self, Key) -> bool` | Whether any chord of any chain names that key or button (sxhkd grabs only those) |
| `Matcher::would_match` | `fn(&self, &KeyEvent) -> bool` | A dry run of `feed`, changing nothing: true exactly when `feed` would match the event to a chord now — fire a hotkey (or step a command cycle), or start or advance a chain, directly or on the fresh retry after the event aborts the chain in progress. False when `feed` would pass it, abort a chain without matching (`Escape` included), or swallow it only because a chain in progress is kept open (locked, or waiting on a press/release of the other kind). Modifiers, press/release and the chain position all count. `feed`, `would_match` and `dry_run` share one non-mutating scan of the chains, which `feed` then applies; `would_match` is a thin wrapper over the same prediction as `dry_run`. `bsp-compositor` asks it for each of a key's symbols (one per keyboard layout) to pick the one to feed |
| `Matcher::abort_chain` | `fn(&mut self)` | Resets every chain to its head and leaves chained/locked mode; the caller drives this from a timeout timer (`Escape` is handled inside `feed`) |
| `dispatch::classify` | `fn(&str) -> Dispatch` | Classifies a command as an in-process `bspc` call (tokenized) or a shell command; `$`, `` ` `` or `\` inside double quotes, and an unquoted word starting with `#`, need the shell |
| `dispatch::split_sync` | `fn(&str) -> (bool, &str)` | `(true, rest)` for a command starting with `;`, `rest` without the `;` and the ASCII blanks after it (sxhkd's `make_hotkey()`/`lgraph()`); `(false, command)` otherwise |
| `dispatch::SYNC_QUEUE_CAP` / `SYNC_TIMEOUT` | `usize` / `Duration` | 32 commands / 10 s, see "Synchronous commands" |
| `CommandQueue::new` / `default` | `fn(usize, Duration) -> CommandQueue<T>` | An empty queue with that cap and per-command timeout (`default`: the two constants above) |
| `CommandQueue::push` | `fn(&mut self, T, bool, Instant) -> Result<Vec<Job<T>>, T>` | A hotkey fired a command (`bool`: synchronous); returns the jobs to start now in order (a synchronous job carries `Job::wait`, a token), or `Err` with the command when it would wait and the queue is full |
| `CommandQueue::exited` | `fn(&mut self, u64, Instant) -> Vec<Job<T>>` | The synchronous job with that token ended (or failed to start); returns the jobs released up to and including the next synchronous one. A stale token releases nothing |
| `CommandQueue::expire` | `fn(&mut self, Instant) -> Option<Vec<Job<T>>>` | Gives up on a synchronous job that has run for the timeout and returns the jobs released (empty when none waited behind it); `None` when there is nothing to give up |
| `CommandQueue::waiting` / `len` / `is_empty` / `timeout` | | The awaited token; how many jobs wait; whether none does; the timeout |
| `route::press_route` | `fn(Option<Fed>, bool) -> Route` | Where a press goes, from its feed (`None`: not fed) and whether a release chord could fire on it: withheld when used without `~` or release-bound, else forwarded |
| `route::release_feeds` | `fn(Option<Route>) -> bool` | Whether a release is fed to the matcher: not when its press was forwarded |
| `route::release_route` | `fn(Option<Route>, Option<Fed>) -> Route` | Where a release goes: where its press went; with no press seen, withheld when the matcher used it without `~` |
| `Pairing::press` / `release` / `get` | `fn(&mut self, u32, Route) -> Route` / `fn(&mut self, u32) -> Option<Route>` / `fn(&self, u32) -> Option<Route>` | Records, takes back or looks up where a held code's press went |
| `Pairing::press_modifier` / `swallow` / `feeds_release` | `fn(&mut self, u32, Route) -> Route` / `fn(&mut self, u32) -> Route` / `fn(&self, u32) -> bool` | Records a modifier key's press as forwarded, its release fed when the route given (where an ordinary key's press would go) is `Swallow`; records a press the compositor took before the matcher (VT switch, emergency quit) as withheld with its release not fed; whether a held code's release is fed (yes with no press recorded) |
| `route::x11_button` | `fn(u32) -> Option<u8>` | evdev button code to X11 button number: left 1, middle 2, right 3, `BTN_SIDE` and up 8 and up (stylus buttons 2, 3, 8); `None` where X drops it |
| `route::wheel_button` | `fn(bool, f64) -> u8` | The wheel button of a scroll direction: 4 up, 5 down, 6 left, 7 right |
| `WheelSteps::add` / `reset` | `fn(&mut self, bool, f64) -> i32` / `fn(&mut self, bool)` | Whole notches (signed) completed by that many v120 units on one axis; a fraction is kept, turning back drops it. `reset` drops it outright |
| `route::V120_PER_NOTCH` | `f64` | 120.0, one wheel notch |
| `config::load` | `fn(&str) -> Vec<LoadedHotkey>` | Loads every hotkey in a whole sxhkdrc file's contents; a chord with no `{}` over a command with one gets a `LoadedHotkey::cycle` on each expanded hotkey; a command starting with `;` is stored without it, with `LoadedHotkey::sync` set |
| `config::resolve_path` | `fn(Option<&str>, Option<&str>) -> Option<PathBuf>` | Resolves the sxhkdrc path from `XDG_CONFIG_HOME`/`HOME` |
| `config::resolve_machine_path` | `fn(Option<&str>, Option<&str>) -> Option<PathBuf>` | The optional second file, `bspwm-rs/sxhkdrc`, for one machine's own bindings |
| `config::load_bindings` | `fn(&str) -> Bindings` | Loads key hotkeys (`Bindings::hotkeys`, the same as `config::load`) and gesture/switch bindings (`Bindings::triggers`, `LoadedTrigger`: modifiers, trigger, command, dispatch, cycle, sync) with the same expansion and cycling; an invalid `gesture:`/`switch:` chain is skipped |
| `trigger::parse` | `fn(&str) -> Option<Result<(Vec<Modifier>, Trigger), InvalidTrigger>>` | Parses an expanded chain as modifiers plus one `gesture:`/`switch:` word; `None` if it names no such word (an ordinary key chain) |
| `trigger::SWIPE_THRESHOLD` / `PINCH_IN_SCALE` / `PINCH_OUT_SCALE` | `f64` | 100.0 / 0.9 / 1.1, see "Gesture and switch bindings" |
| `Gesture::kind` / `Gesture::fingers` | `fn(&self) -> GestureKind` / `fn(&self) -> u32` | A recognised gesture's type and finger count |
| `GestureEvent::kind` | `fn(&self) -> GestureKind` | The type of gesture a begin/update/end belongs to |
| `Recognizer::feed` | `fn(&mut self, &GestureEvent) -> Option<Gesture>` | At most one gesture per begin (an update with a non-finite number is ignored): a swipe past the threshold on its dominant axis, a pinch past a scale threshold, a hold on an uncancelled end; other types' updates and ends are ignored |
| `TriggerMatcher::new` / `set_bindings` | `fn(&[LoadedTrigger]) -> TriggerMatcher` / `fn(&mut self, &[LoadedTrigger])` | Builds the table; `set_bindings` replaces the bindings (a reload) and keeps the gestures in progress and their decisions |
| `TriggerMatcher::binds_gesture` | `fn(&self, GestureKind, u32, &HashSet<Modifier>) -> bool` | Whether a gesture binding of that type and finger count matches the held modifiers |
| `TriggerMatcher::remove_device` | `fn(&mut self, u64)` | Forgets the gesture in progress on a device that went away. The table stays bounded without it: a begin from a 33rd device drops the forwarded gestures (whose updates and end are then forwarded anyway), never a swallowed one; if all 32 are swallowed, the new gesture is forwarded whole without an entry |
| `TriggerMatcher::feed` | `fn(&mut self, u64, &GestureEvent, &HashSet<Modifier>, bool) -> GestureOutcome` | The `u64` is an opaque device key: each device keeps its own decision and recogniser. Decides on a begin (held modifiers and `allowed` decide there; on a later event `allowed` false only keeps a completed binding from firing or advancing its cycle) whether the gesture is swallowed (`Swallow`) or forwarded (`Forward`), keeps that for its updates and end, and reports `Fire { index }` when a swallowed gesture completes a binding, advancing command cycles; an update or end with no begin of its type is forwarded (also for a gesture begun with 32 swallowed gestures already tracked, which gets no entry) |
| `TriggerMatcher::switch` | `fn(&mut self, Switch, bool) -> Option<usize>` | The switch binding to run for a switch turning on/off, advancing command cycles |

## Fuzzing

`tests/fuzz.rs` (proptest) feeds sxhkdrc-shaped random text (brace groups, ranges, escapes, NULs, unicode, `gesture:`/`switch:` words) to `lexer::parse`, `expand::expand`, `config::load`, `dispatch::classify`, `binding::parse_chain` and `trigger::parse`, asserting no panics. It found one: a NUL in a key name panicked inside `xkbcommon`, now an `UnknownName` error. A single huge range such as `{a-\u{10ffff}}` paired with a constant other side expands to about a million bindings, exactly as sxhkd would.
