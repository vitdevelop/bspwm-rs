//! Keeps `docs/man/bspc-rs.1` in step with the parser and the executor: the
//! page must name every top-level domain, every long option and every
//! `config` setting.
//!
//! Nothing here is a hand-kept list of what exists. Candidate words are the
//! string literals in the non-test part of `src/command.rs` and `src/exec.rs`;
//! the parser and the executor then say which of them are real:
//!
//! - a domain is a word `command::parse` does not answer with
//!   "Unknown domain or command";
//! - a long option is any `"--…"` literal in the parser;
//! - a setting is a word `bspc config WORD` does not answer with
//!   "Unknown setting".
//!
//! The settings `bsp-compositor` handles before the executor sees them are
//! not visible from this crate and are listed in [`COMPOSITOR_SETTINGS`].

use bsp_core::desktop::Desktop;
use bsp_core::geometry::Rect;
use bsp_core::id::{DesktopId, MonitorId, WindowId};
use bsp_core::monitor::Monitor;
use bsp_core::node::Client as CoreClient;
use bsp_core::settings::Settings;
use bsp_core::wm::Wm;
use bsp_ipc::adapter::FakeAdapter;
use bsp_ipc::command;
use bsp_ipc::exec::{self, ExecCtx};
use bsp_ipc::registry::NodeRegistry;
use bsp_ipc::wire::Reply;

const COMMAND_RS: &str = include_str!("../src/command.rs");
const EXEC_RS: &str = include_str!("../src/exec.rs");

/// `bspc config` settings answered by `bsp-compositor` itself
/// (`ipc::try_hotkeys_inline_bspc`, `pointer_action::try_config`,
/// `xwayland::try_config`), never by `exec::execute`.
const COMPOSITOR_SETTINGS: &[&str] = &[
    "hotkeys_inline_bspc",
    "pointer_modifier",
    "pointer_action1",
    "pointer_action2",
    "pointer_action3",
    "click_to_focus",
    "pointer_motion_interval",
    "swallow_first_click",
    "ignore_ewmh_struts",
    "ignore_ewmh_focus",
];

fn page() -> String {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/man/bspc-rs.1");
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("cannot read {path}: {e}"))
}

/// The source before its `#[cfg(test)]` module.
fn non_test(source: &str) -> &str {
    source.split("#[cfg(test)]").next().unwrap_or(source)
}

/// Every `"…"` literal in `source` whose content is made only of `allowed`
/// characters and starts with `prefix`, sorted and deduplicated. Text
/// between two `"` is looked at from every quote, so an escaped quote
/// elsewhere cannot shift which spans count as literals.
fn literals(source: &str, prefix: &str, allowed: impl Fn(char) -> bool) -> Vec<String> {
    let mut out: Vec<String> = source
        .match_indices('"')
        .filter_map(|(i, _)| {
            let rest = &source[i + 1..];
            let end = rest.find(|c: char| !allowed(c))?;
            (rest[end..].starts_with('"') && end > prefix.len() && rest.starts_with(prefix)).then(|| rest[..end].to_string())
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

fn word_char(c: char) -> bool {
    c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'
}

/// Whether `needle` occurs in `hay` with no word character right before it
/// and neither a word character nor a roff hyphen (`\-`) right after it.
fn has_word(hay: &str, needle: &str) -> bool {
    hay.match_indices(needle).any(|(i, _)| {
        let before = hay[..i].chars().next_back();
        let after = &hay[i + needle.len()..];
        !before.is_some_and(word_char) && !after.starts_with(word_char) && !after.starts_with("\\-")
    })
}

fn fixture() -> (Wm, NodeRegistry, FakeAdapter) {
    let settings = Settings::default();
    let mut wm = Wm::new(settings.clone());
    let mut registry = NodeRegistry::new();
    let mut m = Monitor::new(MonitorId(1), Some("eDP-1"), Rect::new(0, 0, 800, 600), &settings);
    let mut d = Desktop::new(DesktopId(1), Some("I"), &settings);
    let n = d.tree.new_client_node(&settings, CoreClient::new(WindowId(1), 1));
    d.tree.insert_node(&settings, n, None);
    m.add_desktop(d);
    m.arrange(0, &settings);
    registry.register(DesktopId(1), n);
    wm.add_monitor(m);
    wm.focus_monitor(0);
    wm.monitors[0].focused = Some(0);
    (wm, registry, FakeAdapter::new())
}

fn domains() -> Vec<String> {
    literals(non_test(COMMAND_RS), "", word_char)
        .into_iter()
        .filter(|w| match command::parse(std::slice::from_ref(w)) {
            Ok(_) => true,
            Err(e) => !e.message.starts_with("Unknown domain or command"),
        })
        .collect()
}

fn long_options() -> Vec<String> {
    literals(non_test(COMMAND_RS), "--", |c| c.is_ascii_lowercase() || c == '-')
}

fn settings() -> Vec<String> {
    let (mut wm, mut registry, mut adapter) = fixture();
    let mut ctx = ExecCtx { wm: &mut wm, registry: &mut registry, adapter: &mut adapter };
    let mut out: Vec<String> = literals(non_test(EXEC_RS), "", word_char)
        .into_iter()
        .filter(|w| {
            let Ok(cmd) = command::parse(&["config".to_string(), w.clone()]) else {
                return false;
            };
            !matches!(exec::execute(&mut ctx, &cmd).0, Reply::Fail(msg) if msg.contains("Unknown setting"))
        })
        .collect();
    out.extend(COMPOSITOR_SETTINGS.iter().map(|s| s.to_string()));
    out
}

#[test]
fn the_probes_find_what_is_known_to_exist() {
    // Guards the probes themselves: a broken scan would find nothing and
    // the tests below would pass vacuously.
    let d = domains();
    for known in ["node", "desktop", "monitor", "query", "wm", "rule", "config", "subscribe", "quit", "output", "input"] {
        assert!(d.iter().any(|w| w == known), "domain probe missed {known}: {d:?}");
    }
    assert_eq!(d.len(), 11, "unexpected domains: {d:?}");
    let o = long_options();
    for known in ["--focus", "--vrr", "--scroll-factor", "--one-shot", "--respawn"] {
        assert!(o.iter().any(|w| w == known), "option scan missed {known}");
    }
    let s = settings();
    for known in ["window_gap", "split_ratio", "cursor_hide_timeout", "directional_focus_tightness"] {
        assert!(s.iter().any(|w| w == known), "setting probe missed {known}");
    }
    assert!(!s.iter().any(|w| w == "north"), "a non-setting passed the probe");
}

#[test]
fn the_man_page_names_every_domain() {
    let page = page();
    let missing: Vec<_> = domains().into_iter().filter(|d| !has_word(&page, d)).collect();
    assert!(missing.is_empty(), "docs/man/bspc-rs.1 does not mention the domains {missing:?}");
}

#[test]
fn the_man_page_names_every_long_option() {
    let page = page();
    let missing: Vec<_> = long_options()
        .into_iter()
        .filter(|o| !has_word(&page, &o.replace('-', "\\-")))
        .collect();
    assert!(missing.is_empty(), "docs/man/bspc-rs.1 does not mention the options {missing:?} (write them as \\-\\-name)");
}

#[test]
fn the_man_page_names_every_setting() {
    let page = page();
    let missing: Vec<_> = settings().into_iter().filter(|s| !has_word(&page, s)).collect();
    assert!(missing.is_empty(), "docs/man/bspc-rs.1 does not mention the settings {missing:?}");
}
