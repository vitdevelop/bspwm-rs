//! Loads a whole sxhkdrc file's worth of hotkeys in one call, tying
//! [`crate::lexer`], [`crate::expand`], [`crate::binding`] and
//! [`crate::dispatch`] together.
//!
//! bspwm's sxhkd: `src/parse.c` `load_config()`, which does the same
//! job as one big imperative loop reading straight from the file
//! (`docs/design.md` Architecture: reading the file is `bsp-compositor`'s
//! job, this crate stays I/O-free and takes the contents as a `&str`).

use std::path::PathBuf;

use crate::binding::{self, Chord};
use crate::dispatch::{self, Dispatch};
use crate::expand;
use crate::lexer;
use crate::matcher::Cycle;

/// Resolves the sxhkdrc path sxhkd itself would use, given
/// `XDG_CONFIG_HOME` and `HOME` (`None` for an unset variable): `$XDG_
/// CONFIG_HOME/sxhkd/sxhkdrc` if set, else `$HOME/.config/sxhkd/
/// sxhkdrc`. `None` only when neither variable is set — matches sxhkd's
/// own fallback order, but a real `HOME`-less environment is not one
/// sxhkd itself handles gracefully either (it calls `getenv("HOME")`
/// unchecked, `src/sxhkd.c`).
///
/// bspwm's sxhkd: `src/sxhkd.c` `main()`'s config-path block,
/// `CONFIG_HOME_ENV`/`CONFIG_PATH` (`src/sxhkd.h`). Takes the two
/// variables as parameters rather than reading the environment itself,
/// so it can be tested without touching real process state — the
/// actual `std::env::var` calls belong to `bsp-compositor`, the I/O
/// boundary (mirrors `bsp_ipc::wire::resolve_socket_path`).
#[must_use]
pub fn resolve_path(xdg_config_home: Option<&str>, home: Option<&str>) -> Option<PathBuf> {
    if let Some(config_home) = xdg_config_home {
        return Some(PathBuf::from(config_home).join("sxhkd/sxhkdrc"));
    }
    home.map(|h| PathBuf::from(h).join(".config/sxhkd/sxhkdrc"))
}

/// One fully loaded hotkey: its chord chain, ready for
/// [`crate::matcher::Matcher`], and where its command should run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedHotkey {
    /// The chord chain a `Matcher` should track for this hotkey.
    pub chords: Vec<Chord>,
    /// The expanded command text, verbatim — kept alongside `dispatch`
    /// (not just implied by it) so a caller honoring `bspc config
    /// hotkeys_inline_bspc false` (`docs/bsp-hotkeys.md`'s "Binding
    /// execution" off switch) can always fall back to running the
    /// *exact* original text through a shell, even for a
    /// [`Dispatch::InlineBspc`] binding — re-joining its already-split
    /// tokens back into a command line could lose original quoting.
    pub command: String,
    /// Where (and, for [`Dispatch::InlineBspc`], how) to run its
    /// command.
    pub dispatch: Dispatch,
    /// Set when the chord has no `{}` sequence but the command has one:
    /// the expanded hotkeys share a chain and take turns firing.
    pub cycle: Option<Cycle>,
}

/// Loads every hotkey in `contents` (a whole sxhkdrc file's text),
/// running each raw binding through `{}`/range expansion and then
/// chord parsing.
///
/// A binding whose chain names an unrecognized modifier, keysym or
/// button is skipped rather than failing the whole file — bspwm itself
/// only ever `warn()`s and moves on (`src/parse.c` `parse_chain()`
/// returning `false`, checked by `process_hotkey()`); this crate has no
/// logging of its own (`docs/design.md` Architecture: it returns plain
/// data), so a skipped binding is simply absent from the result. A
/// caller that wants to warn the user can re-derive which one failed by
/// calling [`crate::binding::parse_chain`] itself on any chain string
/// missing from [`ExpandedBinding`](expand::ExpandedBinding)'s output
/// mapped 1:1 against this function's result.
#[must_use]
pub fn load(contents: &str) -> Vec<LoadedHotkey> {
    let mut hotkeys = Vec::new();
    for raw in lexer::parse(contents) {
        let first = hotkeys.len();
        let mut last_chain = String::new();
        let mut num_same = 0usize;
        for expanded in expand::expand(&raw.chain, &raw.command) {
            if let Ok(chords) = binding::parse_chain(&expanded.chain) {
                hotkeys.push(LoadedHotkey {
                    chords,
                    dispatch: dispatch::classify(&expanded.command),
                    command: expanded.command,
                    cycle: None,
                });
                if expanded.chain == last_chain {
                    num_same += 1;
                }
            }
            last_chain = expanded.chain;
        }
        // `process_hotkey()`: the last `num_same + 1` hotkeys cycle.
        if num_same > 0 {
            let period = num_same + 1;
            let start = hotkeys.len().saturating_sub(period).max(first);
            for (delay, hk) in hotkeys[start..].iter_mut().enumerate() {
                hk.cycle = Some(Cycle { delay, period });
            }
        }
    }
    hotkeys
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::binding::{Key, Modifier};
    use crate::matcher::KeyEvent;

    #[test]
    fn resolve_path_prefers_xdg_config_home() {
        assert_eq!(
            resolve_path(Some("/x"), Some("/home/u")),
            Some(PathBuf::from("/x/sxhkd/sxhkdrc"))
        );
    }

    #[test]
    fn resolve_path_falls_back_to_home_dot_config() {
        assert_eq!(
            resolve_path(None, Some("/home/u")),
            Some(PathBuf::from("/home/u/.config/sxhkd/sxhkdrc"))
        );
    }

    #[test]
    fn resolve_path_is_none_with_neither_variable() {
        assert_eq!(resolve_path(None, None), None);
    }

    #[test]
    fn loads_a_simple_sxhkdrc() {
        let hotkeys = load("super + Return\n\talacritty\n");
        assert_eq!(hotkeys.len(), 1);
        assert_eq!(hotkeys[0].chords[0].modifiers, vec![Modifier::Super]);
        assert_eq!(hotkeys[0].command, "alacritty");
        assert_eq!(
            hotkeys[0].dispatch,
            Dispatch::Shell("alacritty".to_string())
        );
    }

    #[test]
    fn expands_braces_into_one_hotkey_per_combination() {
        let hotkeys = load("super + {h,j,k,l}\n\tbspc node -f {west,south,north,east}\n");
        assert_eq!(hotkeys.len(), 4);
        assert_eq!(
            hotkeys[0].dispatch,
            Dispatch::InlineBspc(vec![
                "bspc".to_string(),
                "node".to_string(),
                "-f".to_string(),
                "west".to_string(),
            ])
        );
    }

    #[test]
    fn command_is_kept_verbatim_even_for_an_inline_bspc_binding() {
        // `command` must not be reconstructable-only from `dispatch`'s
        // already-split tokens — a caller falling back to a shell for
        // an `InlineBspc` binding needs the *original* text.
        let hotkeys = load(
            r#"super + w
	bspc rule -a "Firefox:*:*" state=floating"#,
        );
        assert_eq!(
            hotkeys[0].command,
            r#"bspc rule -a "Firefox:*:*" state=floating"#
        );
    }

    #[test]
    fn an_unknown_keysym_silently_drops_that_one_hotkey() {
        let hotkeys = load("super + Return\n\talacritty\nsuper + not_a_real_key\n\tfoo\n");
        assert_eq!(hotkeys.len(), 1);
    }

    #[test]
    fn comments_and_blank_lines_are_ignored() {
        let hotkeys = load("# a comment\n\nsuper + Return\n\talacritty\n\n");
        assert_eq!(hotkeys.len(), 1);
    }

    #[test]
    fn a_chain_of_chords_keeps_every_chord() {
        let hotkeys = load("super + w ; h\n\tbspc node -f west\n");
        assert_eq!(hotkeys[0].chords.len(), 2);
        assert!(matches!(hotkeys[0].chords[1].key, Some(Key::Keysym(_))));
    }

    #[test]
    fn a_command_sequence_under_one_chord_cycles() {
        let hotkeys = load("super + m\n\tbspc desktop -l {monocle,tiled}\n");
        assert_eq!(hotkeys.len(), 2);
        assert_eq!(hotkeys[0].cycle, Some(Cycle { delay: 0, period: 2 }));
        assert_eq!(hotkeys[1].cycle, Some(Cycle { delay: 1, period: 2 }));
        let mut m = crate::matcher::Matcher::from_hotkeys(&hotkeys);
        let ev = KeyEvent {
            key: hotkeys[0].chords[0].key.unwrap(),
            modifiers: [Modifier::Super].into_iter().collect(),
            pressed: true,
        };
        let fired: Vec<_> = (0..3).map(|_| m.feed(&ev)).collect();
        assert_eq!(
            fired,
            [0, 1, 0].map(|index| crate::matcher::Outcome::Fire { index })
        );
    }

    #[test]
    fn paired_sequences_do_not_cycle() {
        let hotkeys = load("super + {h,j}\n\tbspc node -f {west,south}\n");
        assert!(hotkeys.iter().all(|h| h.cycle.is_none()));
    }
}
