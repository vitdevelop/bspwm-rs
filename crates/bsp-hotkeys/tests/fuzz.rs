//! Property-based fuzzing of the sxhkdrc parser (design.md, The hardening):
//! arbitrary file contents must never panic, and brace expansion must
//! stay bounded.

use bsp_hotkeys::{config, dispatch, expand, lexer};
use proptest::prelude::*;

const PIECES: &[&str] = &[
    "super", "alt", "ctrl", "shift", "mod4", "hyper", "{", "}", "{a,b,c}", "{1-9}", "{,shift + }",
    "{,}", "{a-", "-}", "_", "@", "~", ":", ";", "+", " + ", "Return", "space", "XF86AudioMute",
    "button1", "\n", "\n\t", "\\\n", "#", "# comment\n", "bspc node -f {west,east}", "bspc desktop -f ^{1-9}",
    "\\", "\\{", "\u{0}", "gesture:swipe:", "gesture:hold:3", "gesture:pinch:{2,3}:{in,out}", "switch:lid:on",
    "switch:", ":left", ":4", "é", "  ", "{{a,b},{c,d}}", "}{", "{a,b", "a,b}",
];

fn arb_text() -> impl Strategy<Value = String> {
    prop::collection::vec(
        prop_oneof![
            8 => prop::sample::select(PIECES).prop_map(String::from),
            1 => ".{0,8}",
        ],
        0..24,
    )
    .prop_map(|v| v.concat())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(4000))]

    #[test]
    fn lexer_never_panics(s in arb_text()) {
        let _ = lexer::parse(&s);
    }

    #[test]
    fn expand_never_panics(chain in arb_text(), cmd in arb_text()) {
        prop_assert!(expand::expand(&chain, &cmd).len() <= expand::MAX_EXPANSIONS);
    }

    #[test]
    fn load_never_panics(s in arb_text()) {
        let _ = config::load(&s);
    }

    #[test]
    fn classify_never_panics(s in arb_text()) {
        let _ = dispatch::classify(&s);
    }

    #[test]
    fn trigger_parse_never_panics(s in arb_text()) {
        let _ = bsp_hotkeys::trigger::parse(&s);
    }

    #[test]
    fn parse_chain_never_panics(s in arb_text()) {
        let _ = bsp_hotkeys::binding::parse_chain(&s);
    }

    /// `Matcher::would_match` agrees with the `feed` that follows: a fire
    /// was predicted, and a predicted match is never passed on.
    #[test]
    fn would_match_agrees_with_feed(events in prop::collection::vec((0usize..6, any::<bool>(), any::<bool>()), 0..40)) {
        use bsp_hotkeys::binding::{parse_chain, Key, Modifier};
        use bsp_hotkeys::matcher::{KeyEvent, Matcher, Outcome};
        let chains = ["super + a", "super + a ; b", "b", "super + r : b", "@c", "super + Escape ; a ; c"]
            .iter()
            .filter_map(|c| parse_chain(c).ok())
            .collect();
        let mut m = Matcher::new(chains);
        let keys = ["a", "b", "c", "Escape", "Shift_L", "d"];
        for (key, super_held, pressed) in events {
            let Some(Key::Keysym(sym)) = parse_chain(keys[key]).ok().and_then(|c| c.first().and_then(|ch| ch.key)) else {
                continue;
            };
            let modifiers = if super_held { [Modifier::Super].into_iter().collect() } else { Default::default() };
            let event = KeyEvent { key: Key::Keysym(sym), modifiers, pressed };
            let predicted = m.would_match(&event);
            let outcome = m.feed(&event);
            if matches!(outcome, Outcome::Fire { .. }) {
                prop_assert!(predicted, "{event:?}");
            }
            if predicted {
                prop_assert_ne!(outcome, Outcome::Pass, "{:?}", event);
            }
        }
    }

    /// `Matcher::dry_run` says what feeding a copy would: the same `Fed`,
    /// and the same `release_could_fire` afterwards, over random chains
    /// (chains, locks, release chords, `~`, `Escape`, a bare modifier,
    /// command cycles) and events, and it changes nothing.
    #[test]
    fn dry_run_is_feeding_a_copy(
        chosen in prop::collection::vec(0usize..14, 1..6),
        events in prop::collection::vec((0usize..7, 0u8..4, any::<bool>()), 0..50),
    ) {
        use bsp_hotkeys::binding::{parse_chain, Modifier};
        use bsp_hotkeys::matcher::{Cycle, KeyEvent, Matcher};
        const CHAINS: [&str; 14] = [
            "super + a", "super + a ; b", "b", "super + r : b", "@c", "super + Escape ; a ; c", "~super + b",
            "super + b ; @c", "super + ~@c", "a ; @a", "shift + a : ~b", "Shift_L", "@Super_L ; a", "button4",
        ];
        let mut chains: Vec<_> = chosen.iter().filter_map(|&i| parse_chain(CHAINS[i]).ok()).collect();
        let mut cycles = vec![None; chains.len()];
        // Two hotkeys sharing a chain and a command cycle, as `{a,b}`
        // commands expand to.
        if let Some(first) = chains.first().cloned() {
            chains.push(first.clone());
            chains.push(first);
            cycles.push(Some(Cycle { delay: 0, period: 2 }));
            cycles.push(Some(Cycle { delay: 1, period: 2 }));
        }
        let mut m = Matcher::with_cycles(chains, cycles);
        let keys = ["a", "b", "c", "Escape", "Shift_L", "Super_L", "button4"];
        for (key, mods, pressed) in events {
            let Some(k) = parse_chain(keys[key]).ok().and_then(|c| c.first().and_then(|ch| ch.key)) else {
                continue;
            };
            let modifiers: std::collections::HashSet<Modifier> = match mods {
                0 => Default::default(),
                1 => [Modifier::Mod4].into_iter().collect(),
                2 => [Modifier::Shift].into_iter().collect(),
                _ => [Modifier::Mod4, Modifier::Shift].into_iter().collect(),
            };
            let event = KeyEvent { key: k, modifiers: modifiers.clone(), pressed };
            let dry = m.dry_run(&event);
            prop_assert_eq!(m.dry_run(&event), dry, "asking twice changes nothing");
            let mut copy = m.clone();
            let fed = copy.feed_with_replay(&event);
            prop_assert_eq!(dry.fed, fed, "{:?}", event);
            prop_assert_eq!(dry.release_could_fire, copy.release_could_fire(k, &modifiers), "{:?}", event);
            prop_assert_eq!(m.feed_with_replay(&event), fed);
        }
    }

    /// The pairing rule (`route`) over random presses and releases, with
    /// reloads and locks in between: a client sees a key's release exactly
    /// when it saw that key's press, both halves of a modifier key reach it,
    /// and `feed_with_replay` agrees with `feed`.
    #[test]
    fn a_client_never_sees_half_a_key_press(events in prop::collection::vec((0usize..7, any::<bool>(), 0u8..8), 0..60)) {
        use bsp_hotkeys::binding::{parse_chain, Key, Modifier};
        use bsp_hotkeys::matcher::{is_modifier_key, KeyEvent, Matcher};
        use bsp_hotkeys::route::{self, Pairing, Route};
        let build = |set: bool| -> Matcher {
            let chains: &[&str] = if set {
                &["super + @a", "~super + b", "super + b ; @c", "super + ~@c", "d", "super + r : a", "@Super_L", "super + @Super_L", "Shift_L"]
            } else {
                &["@b", "super + a ; d", "Super_L ; @Super_L"]
            };
            Matcher::new(chains.iter().filter_map(|c| parse_chain(c).ok()).collect())
        };
        let mut m = build(true);
        let mut pairing = Pairing::default();
        let mut held = std::collections::HashSet::new();
        let mut client_down = std::collections::HashSet::new();
        let keys = ["a", "b", "c", "d", "Escape", "Super_L", "Shift_L"];
        for (key, super_held, action) in events {
            let Some(Key::Keysym(sym)) = parse_chain(keys[key]).ok().and_then(|c| c.first().and_then(|ch| ch.key)) else {
                continue;
            };
            // 0: reload to the other set, 1: reload back; otherwise a key event.
            match action {
                0 => { m = build(false); continue; }
                1 => { m = build(true); continue; }
                _ => {}
            }
            let blocked = action == 2;
            let code = key as u32;
            let pressed = !held.contains(&code);
            let modifier_key = is_modifier_key(Key::Keysym(sym));
            let mut modifiers: std::collections::HashSet<Modifier> = if super_held { [Modifier::Mod4].into_iter().collect() } else { Default::default() };
            // A modifier key is matched without the modifier it sets (on
            // the stock keymap, which `bsp-compositor`'s filter reads), as
            // the filter does.
            let own = match keys[key] {
                "Super_L" => Some(Modifier::Mod4),
                "Shift_L" => Some(Modifier::Shift),
                _ => None,
            };
            if let Some(own) = own {
                modifiers.remove(&own);
            }
            let event = KeyEvent { key: Key::Keysym(sym), modifiers: modifiers.clone(), pressed };
            let mut copy = m.clone();
            let route = if pressed {
                held.insert(code);
                let fed = (!blocked).then(|| m.feed_with_replay(&event));
                if let Some(fed) = fed {
                    prop_assert_eq!(copy.feed(&event), fed.outcome);
                }
                let bound = !blocked && m.release_could_fire(Key::Keysym(sym), &modifiers);
                let taken = route::press_route(fed, bound);
                if modifier_key { pairing.press_modifier(code, taken) } else { pairing.press(code, taken) }
            } else {
                held.remove(&code);
                let fed = (pairing.feeds_release(code) && !blocked).then(|| m.feed_with_replay(&event));
                match pairing.release(code) {
                    None if modifier_key => Route::Forward,
                    press => route::release_route(press, fed),
                }
            };
            if modifier_key {
                prop_assert_eq!(route, Route::Forward, "a modifier key is always forwarded: {:?}", event);
            }
            if route == Route::Forward {
                if pressed {
                    client_down.insert(code);
                } else {
                    prop_assert!(client_down.remove(&code), "a release the client gets without its press: {event:?}");
                }
            } else if !pressed {
                prop_assert!(!client_down.contains(&code), "a release withheld from a client that saw the press: {event:?}");
            }
        }
    }
}
