//! `bsp-hotkeys`: the bundled sxhkdrc-compatible parser and chord matcher.
//!
//! The hotkeys and config (`docs/design.md` roadmap) is in progress. Done so far: the
//! pure grammar and matcher, matching sxhkd's own
//! (`github.com/baskerville/sxhkd`, tag `0.6.2`) `src/parse.c`/
//! `src/types.c` byte for byte — line grouping ([`lexer`]), `{}`/range
//! expansion ([`expand`]), parsing an expanded chain string into
//! modifier/keysym chords ([`binding`], using `xkbcommon` for keysym
//! *name* lookup only — the one dependency `docs/design.md` allows this
//! crate beyond the standard library), and the chord-chain state
//! machine ([`matcher`]) — plus [`dispatch`], this project's own
//! extension classifying a command as an in-process `bspc` call or a
//! spawned shell command (`docs/bsp-hotkeys.md`'s "Binding execution"),
//! and [`config::load`] tying all of the above into one call over a
//! whole sxhkdrc file's contents, and [`trigger`], this project's
//! touchpad-gesture and switch bindings (`gesture:swipe:3:left`,
//! `switch:lid:on`). All of it is wired into `bsp-compositor`
//! (`hotkeys.rs`), which also reloads sxhkdrc (`SIGUSR1`, `bspc wm -r`).
//! [`route`] states when the compositor forwards a key or button event to
//! the focused client (X11 decides that through sxhkd's passive grabs) and
//! maps evdev buttons and wheel notches to sxhkd's `buttonN`.
#![deny(missing_docs)]
#![forbid(unsafe_code)]

pub mod binding;
pub mod config;
pub mod dispatch;
pub mod expand;
pub mod lexer;
pub mod matcher;
pub mod route;
mod token;
pub mod trigger;
