//! Node, desktop and monitor selectors: `[REFERENCE#]DESCRIPTOR(.MODIFIER)*`.
//!
//! bspwm: `src/query.c` (`node_from_desc()`, `desktop_from_desc()`,
//! `monitor_from_desc()`, `*_matches()`), `src/parse.c`
//! (`parse_*_modifiers()`), and `doc/bspwm.1.asciidoc`'s Selectors section,
//! which is the grammar this module's parser follows.
//!
//! Only *parsing* every selector form is complete; *resolving* a parsed
//! selector against live state ([`resolve_node`]/[`resolve_desktop`]/
//! [`resolve_monitor`]) covers the structural subset
//! that needs no pointer, EWMH-primary or focus-history state — none of
//! which exist yet (`docs/bsp-ipc.md`, IPC scope). A selector that
//! parses but names an unsupported descriptor or modifier resolves to
//! [`ResolveError::Unsupported`].

use crate::value::CycleDir;
use bsp_core::id::{DesktopId, MonitorId};
use bsp_core::tree::Direction;

/// Node flags a `.modifier` can test (`[!](hidden|sticky|private|locked|marked|urgent)`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeFlag {
    /// `hidden`.
    Hidden,
    /// `sticky`.
    Sticky,
    /// `private`.
    Private,
    /// `locked`.
    Locked,
    /// `marked`.
    Marked,
    /// `urgent`.
    Urgent,
}

// ---- Descriptors -----------------------------------------------------

/// A node selector's descriptor: `DIR|CYCLE_DIR|PATH|any|first_ancestor|
/// last|newest|older|newer|focused|pointed|biggest|smallest|<node_id>`.
#[derive(Debug, Clone, PartialEq)]
pub enum NodeDescriptor {
    /// A compass direction.
    Dir(Direction),
    /// `next`/`prev` in depth-first in-order traversal.
    Cycle(CycleDir),
    /// `@[DESKTOP_SEL:][[/]JUMP](/JUMP)*`.
    Path(Path),
    /// `any`.
    Any,
    /// `first_ancestor`.
    FirstAncestor,
    /// `last`.
    Last,
    /// `newest`.
    Newest,
    /// `older`.
    Older,
    /// `newer`.
    Newer,
    /// `focused`.
    Focused,
    /// `pointed`.
    Pointed,
    /// `biggest`.
    Biggest,
    /// `smallest`.
    Smallest,
    /// A literal node id: the stable, never-reused id `bsp-ipc` mints for
    /// each node (bspwm's `node_t.id`, generated via `xcb_generate_id()`),
    /// *not* `bsp-core`'s arena [`bsp_core::id::NodeId`], which is reused
    /// after a node is freed and is only ever meaningful within one
    /// [`bsp_core::tree::Tree`] — see `crate::registry`.
    Id(u32),
}

/// A path selector's jump list: `PATH := @[DESKTOP_SEL:][[/]JUMP](/JUMP)*`.
#[derive(Debug, Clone, PartialEq)]
pub struct Path {
    /// An optional desktop to start the path from.
    pub desktop: Option<Box<DesktopSelector>>,
    /// `true` if the path starts with `/` (from the desktop's root rather
    /// than its focused node).
    pub from_root: bool,
    /// The jumps to make, in order.
    pub jumps: Vec<Jump>,
}

/// One step in a [`Path`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Jump {
    /// `first`/`1`: the first child.
    First,
    /// `second`/`2`: the second child.
    Second,
    /// `brother`: the sibling.
    Brother,
    /// `parent`: the parent.
    Parent,
    /// A compass direction: the node holding that edge.
    Dir(Direction),
}

/// A desktop selector's descriptor.
#[derive(Debug, Clone, PartialEq)]
pub enum DesktopDescriptor {
    /// `next`/`prev`.
    Cycle(CycleDir),
    /// `any`.
    Any,
    /// `last`.
    Last,
    /// `newest`.
    Newest,
    /// `older`.
    Older,
    /// `newer`.
    Newer,
    /// `focused`.
    Focused,
    /// `MONITOR_SEL:^<n>` (the parser gives a bare `^<n>` as [`Self::Lookup`]).
    Nth {
        /// The monitor to index within; `None` counts across every monitor.
        monitor: Option<Box<MonitorSelector>>,
        /// The 1-based index.
        n: u16,
    },
    /// `MONITOR_SEL:focused`: that monitor's focused desktop.
    FocusedOn(Box<MonitorSelector>),
    /// A literal desktop id (the parser gives bare text as [`Self::Lookup`]).
    Id(DesktopId),
    /// `%name`: the first desktop of that name, the whole selector after `%`
    /// being the name (bspwm `locate_desktop()`).
    Name(String),
    /// Bare text: a `^<n>` index, else an id, else a name, each tried in
    /// turn when the one before finds nothing (bspwm `desktop_from_desc()`).
    Lookup(String),
}

/// A monitor selector's descriptor.
#[derive(Debug, Clone, PartialEq)]
pub enum MonitorDescriptor {
    /// A compass direction.
    Dir(Direction),
    /// `next`/`prev`.
    Cycle(CycleDir),
    /// `any`.
    Any,
    /// `last`.
    Last,
    /// `newest`.
    Newest,
    /// `older`.
    Older,
    /// `newer`.
    Newer,
    /// `focused`.
    Focused,
    /// `pointed`.
    Pointed,
    /// `primary`.
    Primary,
    /// `^<n>` (the parser gives it as [`Self::Lookup`]).
    Nth(u16),
    /// A literal monitor id (the parser gives bare text as [`Self::Lookup`]).
    Id(MonitorId),
    /// `%name`: the monitor of that name, the whole selector after `%` being
    /// the name (bspwm `locate_monitor()`).
    Name(String),
    /// Bare text: a `^<n>` index, else an id, else a name, each tried in
    /// turn when the one before finds nothing (bspwm `monitor_from_desc()`).
    Lookup(String),
}

// ---- Modifiers ---------------------------------------------------------

/// `.modifier` constraints on a node selector. Every field is `None`
/// (unconstrained), `Some(true)` (`.modifier`) or `Some(false)`
/// (`.!modifier`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NodeModifiers {
    /// `focused`.
    pub focused: Option<bool>,
    /// `active`.
    pub active: Option<bool>,
    /// `automatic` (in automatic, not manual/preselected, insertion mode).
    pub automatic: Option<bool>,
    /// `local` (in the reference desktop).
    pub local: Option<bool>,
    /// `leaf`.
    pub leaf: Option<bool>,
    /// `window` (holds a client).
    pub window: Option<bool>,
    /// `same_class` as the reference window.
    pub same_class: Option<bool>,
    /// `descendant_of` the reference node.
    pub descendant_of: Option<bool>,
    /// `ancestor_of` the reference node.
    pub ancestor_of: Option<bool>,
    /// `tiled` ([`bsp_core::node::ClientState::Tiled`]). Each state, layer
    /// and split type has its own option, as in bspwm's `node_select_t`, so
    /// `.!floating.!fullscreen` excludes both.
    pub tiled: Option<bool>,
    /// `pseudo_tiled`.
    pub pseudo_tiled: Option<bool>,
    /// `floating`.
    pub floating: Option<bool>,
    /// `fullscreen`.
    pub fullscreen: Option<bool>,
    /// `below` ([`bsp_core::node::Layer::Below`]).
    pub below: Option<bool>,
    /// `normal`.
    pub normal: Option<bool>,
    /// `above`.
    pub above: Option<bool>,
    /// `horizontal` ([`bsp_core::tree::SplitType::Horizontal`]).
    pub horizontal: Option<bool>,
    /// `vertical`.
    pub vertical: Option<bool>,
    /// Required (or excluded) [`NodeFlag`]s, at most one entry per flag.
    pub flags: Vec<(NodeFlag, bool)>,
}

/// `.modifier` constraints on a desktop selector.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DesktopModifiers {
    /// `focused`.
    pub focused: Option<bool>,
    /// `active`.
    pub active: Option<bool>,
    /// `occupied`.
    pub occupied: Option<bool>,
    /// `urgent`.
    pub urgent: Option<bool>,
    /// `local` (on the reference monitor).
    pub local: Option<bool>,
    /// `tiled`/`monocle`, the effective layout.
    pub layout: Option<(bsp_core::tree::Layout, bool)>,
    /// `user_tiled`/`user_monocle`, the user-requested layout.
    pub user_layout: Option<(bsp_core::tree::Layout, bool)>,
}

/// `.modifier` constraints on a monitor selector.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MonitorModifiers {
    /// `focused`.
    pub focused: Option<bool>,
    /// `occupied` (focused desktop is occupied).
    pub occupied: Option<bool>,
}

// ---- Selectors -----------------------------------------------------------

/// A full node selector: `[REFERENCE#]DESCRIPTOR(.MODIFIER)*`.
#[derive(Debug, Clone, PartialEq)]
pub struct NodeSelector {
    /// The selector its descriptor is relative to (default: `focused`).
    pub reference: Option<Box<NodeSelector>>,
    /// What node(s) to consider.
    pub descriptor: NodeDescriptor,
    /// Constraints every candidate must satisfy.
    pub modifiers: NodeModifiers,
}

/// A full desktop selector.
#[derive(Debug, Clone, PartialEq)]
pub struct DesktopSelector {
    /// The selector its descriptor is relative to.
    pub reference: Option<Box<DesktopSelector>>,
    /// What desktop(s) to consider.
    pub descriptor: DesktopDescriptor,
    /// Constraints every candidate must satisfy.
    pub modifiers: DesktopModifiers,
}

/// A full monitor selector.
#[derive(Debug, Clone, PartialEq)]
pub struct MonitorSelector {
    /// The selector its descriptor is relative to.
    pub reference: Option<Box<MonitorSelector>>,
    /// What monitor(s) to consider.
    pub descriptor: MonitorDescriptor,
    /// Constraints every candidate must satisfy.
    pub modifiers: MonitorModifiers,
}

/// Pops every trailing `.modifier` token at or after byte `from` of `s`
/// (right to left, as bspwm's `parse_*_modifiers()` does on the string it is
/// given), calling `apply` with each token with its leading `!` (if any)
/// stripped and the polarity as a `bool`. Returns `s` without those tokens,
/// or `None` if `apply` rejected a token (an unrecognized modifier).
fn strip_modifiers(s: &str, from: usize, mut apply: impl FnMut(&str, bool) -> bool) -> Option<&str> {
    let mut end = s.len();
    while let Some(dot) = s[from..end].rfind('.') {
        let dot = from + dot;
        let tok = &s[dot + 1..end];
        let (name, positive) = match tok.strip_prefix('!') {
            Some(rest) => (rest, false),
            None => (tok, true),
        };
        if !apply(name, positive) {
            return None;
        }
        end = dot;
    }
    Some(&s[..end])
}

/// Sets the option for `key`, as bspwm's one `OPTION_TRUE`/`OPTION_FALSE`
/// field per value does: a later (further left) token overrides an earlier one.
fn set_option<K: PartialEq>(options: &mut Vec<(K, bool)>, key: K, positive: bool) {
    match options.iter_mut().find(|(k, _)| *k == key) {
        Some(option) => option.1 = positive,
        None => options.push((key, positive)),
    }
}

impl NodeSelector {
    /// Parses a full node selector string.
    ///
    /// bspwm: `node_from_desc()`: the reference ends at the last `#` (one
    /// inside a path's `DESKTOP_SEL`, as in `newest#@prev#older:/1/2`, moves
    /// to the `#` before the `@` or is dropped), and the modifiers are those
    /// after the last `:` not inside the reference, else after the reference.
    pub fn parse(s: &str) -> Option<NodeSelector> {
        let path = s.rfind('@');
        let mut hash = s.rfind('#');
        let mut colon = s.rfind(':');
        if let (Some(p), Some(h), Some(c)) = (path, hash, colon) {
            if p < h && h < c {
                hash = (p > 0 && s.as_bytes()[p - 1] == b'#').then(|| p - 1);
            }
        }
        let (reference, start) = match hash {
            Some(h) => (Some(Box::new(NodeSelector::parse(&s[..h])?)), h + 1),
            None => (None, 0),
        };
        // A `:` before the reference's `#` is the reference's own
        // (`@next.occupied:/#any.descendant_of.window`).
        if colon.zip(hash).is_some_and(|(c, h)| c < h) {
            colon = None;
        }
        let mut modifiers = NodeModifiers::default();
        let rest = strip_modifiers(s, colon.unwrap_or(start), |name, positive| {
            match name {
                "focused" => modifiers.focused = Some(positive),
                "active" => modifiers.active = Some(positive),
                "automatic" => modifiers.automatic = Some(positive),
                "local" => modifiers.local = Some(positive),
                "leaf" => modifiers.leaf = Some(positive),
                "window" => modifiers.window = Some(positive),
                "same_class" => modifiers.same_class = Some(positive),
                "descendant_of" => modifiers.descendant_of = Some(positive),
                "ancestor_of" => modifiers.ancestor_of = Some(positive),
                "tiled" => modifiers.tiled = Some(positive),
                "pseudo_tiled" => modifiers.pseudo_tiled = Some(positive),
                "floating" => modifiers.floating = Some(positive),
                "fullscreen" => modifiers.fullscreen = Some(positive),
                "below" => modifiers.below = Some(positive),
                "normal" => modifiers.normal = Some(positive),
                "above" => modifiers.above = Some(positive),
                "horizontal" => modifiers.horizontal = Some(positive),
                "vertical" => modifiers.vertical = Some(positive),
                "hidden" => set_option(&mut modifiers.flags, NodeFlag::Hidden, positive),
                "sticky" => set_option(&mut modifiers.flags, NodeFlag::Sticky, positive),
                "private" => set_option(&mut modifiers.flags, NodeFlag::Private, positive),
                "locked" => set_option(&mut modifiers.flags, NodeFlag::Locked, positive),
                "marked" => set_option(&mut modifiers.flags, NodeFlag::Marked, positive),
                "urgent" => set_option(&mut modifiers.flags, NodeFlag::Urgent, positive),
                _ => return false,
            }
            true
        })?;

        let descriptor = parse_node_descriptor(&rest[start..])?;
        // `strip_modifiers` pops right to left; restore left-to-right
        // order (cosmetic — a set of AND'd constraints, order is
        // otherwise meaningless).
        modifiers.flags.reverse();

        Some(NodeSelector {
            reference,
            descriptor,
            modifiers,
        })
    }
}

fn parse_node_descriptor(s: &str) -> Option<NodeDescriptor> {
    if let Some(path) = s.strip_prefix('@') {
        return parse_path(path).map(NodeDescriptor::Path);
    }
    Some(match s {
        "north" => NodeDescriptor::Dir(Direction::North),
        "west" => NodeDescriptor::Dir(Direction::West),
        "south" => NodeDescriptor::Dir(Direction::South),
        "east" => NodeDescriptor::Dir(Direction::East),
        "next" => NodeDescriptor::Cycle(CycleDir::Next),
        "prev" => NodeDescriptor::Cycle(CycleDir::Prev),
        "any" => NodeDescriptor::Any,
        "first_ancestor" => NodeDescriptor::FirstAncestor,
        "last" => NodeDescriptor::Last,
        "newest" => NodeDescriptor::Newest,
        "older" => NodeDescriptor::Older,
        "newer" => NodeDescriptor::Newer,
        "focused" => NodeDescriptor::Focused,
        "pointed" => NodeDescriptor::Pointed,
        "biggest" => NodeDescriptor::Biggest,
        "smallest" => NodeDescriptor::Smallest,
        _ => NodeDescriptor::Id(crate::value::parse_id(s)?),
    })
}

/// bspwm: `node_from_desc()`'s `@` case: the `DESKTOP_SEL` ends at the last
/// `:`, and the jumps are split with `strtok()`, which skips empty ones.
fn parse_path(s: &str) -> Option<Path> {
    let (desktop_str, rest) = match s.rsplit_once(':') {
        Some((d, r)) => (Some(d), r),
        None => (None, s),
    };
    let desktop = match desktop_str {
        Some(d) => Some(Box::new(DesktopSelector::parse(d)?)),
        None => None,
    };
    let (from_root, jumps_str) = match rest.strip_prefix('/') {
        Some(r) => (true, r),
        None => (false, rest),
    };
    let mut jumps = Vec::new();
    if !jumps_str.is_empty() {
        for part in jumps_str.split('/').filter(|part| !part.is_empty()) {
            jumps.push(match part {
                "first" | "1" => Jump::First,
                "second" | "2" => Jump::Second,
                "brother" => Jump::Brother,
                "parent" => Jump::Parent,
                "north" => Jump::Dir(Direction::North),
                "west" => Jump::Dir(Direction::West),
                "south" => Jump::Dir(Direction::South),
                "east" => Jump::Dir(Direction::East),
                _ => return None,
            });
        }
    }
    Some(Path {
        desktop,
        from_root,
        jumps,
    })
}

impl DesktopSelector {
    /// Parses a full desktop selector string.
    ///
    /// bspwm: `desktop_from_desc()`: `%` makes the rest a name; otherwise the
    /// last `#` and the last `:` split it, whichever comes later (a `#` before
    /// the `:` is inside the `MONITOR_SEL`, a `:` before the `#` inside the
    /// reference), and the modifiers are those after that split.
    pub fn parse(s: &str) -> Option<DesktopSelector> {
        if let Some(name) = s.strip_prefix('%') {
            return Some(DesktopSelector {
                reference: None,
                descriptor: DesktopDescriptor::Name(name.to_string()),
                modifiers: DesktopModifiers::default(),
            });
        }
        let mut hash = s.rfind('#');
        let mut colon = s.rfind(':');
        if let (Some(h), Some(c)) = (hash, colon) {
            if h < c {
                hash = None;
            } else {
                colon = None;
            }
        }
        let (reference, start) = match hash {
            Some(h) => (Some(Box::new(DesktopSelector::parse(&s[..h])?)), h + 1),
            None => (None, 0),
        };
        let mut modifiers = DesktopModifiers::default();
        let rest = strip_modifiers(s, colon.unwrap_or(start), |name, positive| {
            match name {
                "focused" => modifiers.focused = Some(positive),
                "active" => modifiers.active = Some(positive),
                "occupied" => modifiers.occupied = Some(positive),
                "urgent" => modifiers.urgent = Some(positive),
                "local" => modifiers.local = Some(positive),
                "tiled" => modifiers.layout = Some((bsp_core::tree::Layout::Tiled, positive)),
                "monocle" => modifiers.layout = Some((bsp_core::tree::Layout::Monocle, positive)),
                "user_tiled" => {
                    modifiers.user_layout = Some((bsp_core::tree::Layout::Tiled, positive))
                }
                "user_monocle" => {
                    modifiers.user_layout = Some((bsp_core::tree::Layout::Monocle, positive))
                }
                _ => return false,
            }
            true
        })?;

        let descriptor = parse_desktop_descriptor(&rest[start..])?;

        Some(DesktopSelector {
            reference,
            descriptor,
            modifiers,
        })
    }
}

fn parse_desktop_descriptor(s: &str) -> Option<DesktopDescriptor> {
    Some(match s {
        "next" => DesktopDescriptor::Cycle(CycleDir::Next),
        "prev" => DesktopDescriptor::Cycle(CycleDir::Prev),
        "any" => DesktopDescriptor::Any,
        "last" => DesktopDescriptor::Last,
        "newest" => DesktopDescriptor::Newest,
        "older" => DesktopDescriptor::Older,
        "newer" => DesktopDescriptor::Newer,
        "focused" => DesktopDescriptor::Focused,
        // `MONITOR_SEL:(focused|^<n>)`, split at the last `:`.
        _ => match s.rsplit_once(':') {
            Some((mon, "focused")) => DesktopDescriptor::FocusedOn(Box::new(MonitorSelector::parse(mon)?)),
            Some((mon, n)) => {
                let n = crate::value::parse_index(n)?;
                DesktopDescriptor::Nth { monitor: Some(Box::new(MonitorSelector::parse(mon)?)), n }
            }
            None => DesktopDescriptor::Lookup(s.to_string()),
        },
    })
}

impl MonitorSelector {
    /// Parses a full monitor selector string.
    ///
    /// bspwm: `monitor_from_desc()`: `%` makes the rest a name; otherwise the
    /// reference ends at the last `#` and the modifiers follow the descriptor.
    pub fn parse(s: &str) -> Option<MonitorSelector> {
        if let Some(name) = s.strip_prefix('%') {
            return Some(MonitorSelector {
                reference: None,
                descriptor: MonitorDescriptor::Name(name.to_string()),
                modifiers: MonitorModifiers::default(),
            });
        }
        let (reference, start) = match s.rfind('#') {
            Some(h) => (Some(Box::new(MonitorSelector::parse(&s[..h])?)), h + 1),
            None => (None, 0),
        };
        let mut modifiers = MonitorModifiers::default();
        let rest = strip_modifiers(s, start, |name, positive| {
            match name {
                "focused" => modifiers.focused = Some(positive),
                "occupied" => modifiers.occupied = Some(positive),
                _ => return false,
            }
            true
        })?;

        let descriptor = parse_monitor_descriptor(&rest[start..])?;

        Some(MonitorSelector {
            reference,
            descriptor,
            modifiers,
        })
    }
}

fn parse_monitor_descriptor(s: &str) -> Option<MonitorDescriptor> {
    Some(match s {
        "north" => MonitorDescriptor::Dir(Direction::North),
        "west" => MonitorDescriptor::Dir(Direction::West),
        "south" => MonitorDescriptor::Dir(Direction::South),
        "east" => MonitorDescriptor::Dir(Direction::East),
        "next" => MonitorDescriptor::Cycle(CycleDir::Next),
        "prev" => MonitorDescriptor::Cycle(CycleDir::Prev),
        "any" => MonitorDescriptor::Any,
        "last" => MonitorDescriptor::Last,
        "newest" => MonitorDescriptor::Newest,
        "older" => MonitorDescriptor::Older,
        "newer" => MonitorDescriptor::Newer,
        "focused" => MonitorDescriptor::Focused,
        "pointed" => MonitorDescriptor::Pointed,
        "primary" => MonitorDescriptor::Primary,
        _ => MonitorDescriptor::Lookup(s.to_string()),
    })
}

/// Why resolving a selector (`resolve_node`/`resolve_desktop`/
/// `resolve_monitor`) could not produce a match.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolveError {
    /// No node matched.
    NoMatch,
    /// A monitor or desktop name (or an index or id, which bspwm then tries as
    /// a name) that names nothing: bspwm's `SELECTOR_BAD_DESCRIPTOR`.
    BadDescriptor(String),
    /// The selector names a descriptor or modifier that needs state this
    /// build does not track yet (focus history, the pointer, or the X11
    /// "primary monitor" concept) — see `docs/bsp-ipc.md`, IPC scope.
    Unsupported(&'static str),
}

pub(crate) mod resolve_impl;
pub use resolve_impl::{resolve_desktop, resolve_monitor, resolve_node, Ctx};

#[cfg(test)]
mod tests {
    use super::*;
    use bsp_core::tree::Direction as D;

    #[test]
    fn parses_bare_descriptor_with_default_modifiers() {
        let sel = NodeSelector::parse("focused").unwrap();
        assert_eq!(sel.descriptor, NodeDescriptor::Focused);
        assert_eq!(sel.modifiers, NodeModifiers::default());
        assert!(sel.reference.is_none());
    }

    #[test]
    fn parses_direction_descriptor() {
        assert_eq!(
            NodeSelector::parse("west").unwrap().descriptor,
            NodeDescriptor::Dir(D::West)
        );
    }

    #[test]
    fn parses_modifiers_in_any_order() {
        let sel = NodeSelector::parse("any.floating.!local").unwrap();
        assert_eq!(sel.descriptor, NodeDescriptor::Any);
        assert_eq!(sel.modifiers.floating, Some(true));
        assert_eq!(sel.modifiers.local, Some(false));
    }

    #[test]
    fn parses_flag_modifier_list() {
        let sel = NodeSelector::parse("focused.sticky.!marked").unwrap();
        assert_eq!(
            sel.modifiers.flags,
            vec![(NodeFlag::Sticky, true), (NodeFlag::Marked, false)]
        );
    }

    #[test]
    fn parses_reference_hash_descriptor() {
        let sel = NodeSelector::parse("west#focused").unwrap();
        assert_eq!(sel.descriptor, NodeDescriptor::Focused);
        let reference = sel.reference.unwrap();
        assert_eq!(reference.descriptor, NodeDescriptor::Dir(D::West));
    }

    #[test]
    fn parses_chained_references() {
        let sel = NodeSelector::parse("west#east#focused").unwrap();
        assert_eq!(sel.descriptor, NodeDescriptor::Focused);
        let mid = sel.reference.unwrap();
        assert_eq!(mid.descriptor, NodeDescriptor::Dir(D::East));
        let inner = mid.reference.unwrap();
        assert_eq!(inner.descriptor, NodeDescriptor::Dir(D::West));
    }

    #[test]
    fn parses_node_id() {
        let sel = NodeSelector::parse("0x00000005").unwrap();
        assert_eq!(sel.descriptor, NodeDescriptor::Id(5));
    }

    #[test]
    fn parses_path_with_jumps() {
        let sel = NodeSelector::parse("@/first/parent/east").unwrap();
        match sel.descriptor {
            NodeDescriptor::Path(p) => {
                assert!(p.from_root);
                assert!(p.desktop.is_none());
                assert_eq!(p.jumps, vec![Jump::First, Jump::Parent, Jump::Dir(D::East)]);
            }
            other => panic!("expected Path, got {other:?}"),
        }
    }

    #[test]
    fn parses_path_with_desktop_prefix() {
        let sel = NodeSelector::parse("@focused:/1").unwrap();
        match sel.descriptor {
            NodeDescriptor::Path(p) => {
                assert!(p.desktop.is_some());
                assert_eq!(p.jumps, vec![Jump::First]);
            }
            other => panic!("expected Path, got {other:?}"),
        }
    }

    #[test]
    fn rejects_unknown_modifier() {
        assert!(NodeSelector::parse("focused.bogus").is_none());
    }

    #[test]
    fn desktop_selector_parses_nth_with_monitor_prefix() {
        let sel = DesktopSelector::parse("eDP-1:^2").unwrap();
        match sel.descriptor {
            DesktopDescriptor::Nth { monitor, n } => {
                assert_eq!(n, 2);
                assert!(monitor.is_some());
            }
            other => panic!("expected Nth, got {other:?}"),
        }
    }

    #[test]
    fn desktop_selector_parses_percent_escaped_name() {
        let sel = DesktopSelector::parse("%3").unwrap();
        assert_eq!(sel.descriptor, DesktopDescriptor::Name("3".to_string()));
    }

    #[test]
    fn monitor_selector_parses_name() {
        let sel = MonitorSelector::parse("eDP-1").unwrap();
        assert_eq!(sel.descriptor, MonitorDescriptor::Lookup("eDP-1".to_string()));
    }

    #[test]
    fn keeps_one_option_per_state_as_bspwm_does() {
        let sel = NodeSelector::parse("any.!floating.!fullscreen").unwrap();
        assert_eq!((sel.modifiers.floating, sel.modifiers.fullscreen), (Some(false), Some(false)));
        let sel = NodeSelector::parse("any.below.!above.horizontal.!vertical").unwrap();
        assert_eq!((sel.modifiers.below, sel.modifiers.above), (Some(true), Some(false)));
        assert_eq!((sel.modifiers.horizontal, sel.modifiers.vertical), (Some(true), Some(false)));
        // The leftmost of two tokens for one value wins (bspwm parses right to left).
        let sel = NodeSelector::parse("any.hidden.!hidden").unwrap();
        assert_eq!(sel.modifiers.flags, vec![(NodeFlag::Hidden, true)]);
    }

    #[test]
    fn parses_modifiers_on_both_sides_of_a_reference() {
        let sel = NodeSelector::parse("any.local#next.window").unwrap();
        assert_eq!(sel.descriptor, NodeDescriptor::Cycle(CycleDir::Next));
        assert_eq!(sel.modifiers.window, Some(true));
        let reference = sel.reference.unwrap();
        assert_eq!(reference.descriptor, NodeDescriptor::Any);
        assert_eq!(reference.modifiers.local, Some(true));

        let sel = NodeSelector::parse("focused.!floating#east").unwrap();
        assert_eq!(sel.descriptor, NodeDescriptor::Dir(D::East));
        assert_eq!(sel.reference.unwrap().modifiers.floating, Some(false));

        let sel = DesktopSelector::parse("E.!occupied#next").unwrap();
        assert_eq!(sel.descriptor, DesktopDescriptor::Cycle(CycleDir::Next));
        let reference = sel.reference.unwrap();
        assert_eq!(reference.descriptor, DesktopDescriptor::Lookup("E".to_string()));
        assert_eq!(reference.modifiers.occupied, Some(false));
    }

    #[test]
    fn path_desktop_ends_at_the_last_colon() {
        for (s, jumps) in [("@eDP-1:^1:/", vec![]), ("@eDP-1:focused:/first", vec![Jump::First])] {
            let NodeDescriptor::Path(p) = NodeSelector::parse(s).unwrap().descriptor else {
                panic!("expected Path for {s}");
            };
            assert!(p.from_root);
            assert_eq!(p.jumps, jumps);
            assert!(matches!(
                p.desktop.unwrap().descriptor,
                DesktopDescriptor::Nth { monitor: Some(_), n: 1 } | DesktopDescriptor::FocusedOn(_)
            ));
        }
    }

    #[test]
    fn path_keeps_hashes_and_modifiers_of_its_desktop() {
        // bspwm `node_from_desc()`'s own examples.
        let sel = NodeSelector::parse("newest#@prev#older:/1/2").unwrap();
        assert_eq!(sel.reference.unwrap().descriptor, NodeDescriptor::Newest);
        let NodeDescriptor::Path(p) = sel.descriptor else { panic!("expected Path") };
        assert_eq!(p.jumps, vec![Jump::First, Jump::Second]);
        let desktop = p.desktop.unwrap();
        assert_eq!(desktop.descriptor, DesktopDescriptor::Older);
        assert_eq!(desktop.reference.unwrap().descriptor, DesktopDescriptor::Cycle(CycleDir::Prev));

        let sel = NodeSelector::parse("@next.occupied:/#any.descendant_of.window").unwrap();
        assert_eq!(sel.descriptor, NodeDescriptor::Any);
        assert_eq!((sel.modifiers.descendant_of, sel.modifiers.window), (Some(true), Some(true)));
        let NodeDescriptor::Path(p) = sel.reference.unwrap().descriptor else { panic!("expected Path") };
        assert_eq!(p.desktop.unwrap().modifiers.occupied, Some(true));

        let sel = NodeSelector::parse("@next.occupied:/first.leaf").unwrap();
        assert_eq!(sel.modifiers.leaf, Some(true));
    }

    #[test]
    fn desktop_selector_parses_monitor_focused() {
        let sel = DesktopSelector::parse("HDMI-A-1:focused").unwrap();
        let DesktopDescriptor::FocusedOn(monitor) = sel.descriptor else { panic!("expected FocusedOn") };
        assert_eq!(monitor.descriptor, MonitorDescriptor::Lookup("HDMI-A-1".to_string()));
        // Modifiers before the `:` are the monitor's, after it the desktop's.
        let sel = DesktopSelector::parse("HDMI-A-1.occupied:focused.!urgent").unwrap();
        assert_eq!(sel.modifiers.urgent, Some(false));
        let DesktopDescriptor::FocusedOn(monitor) = sel.descriptor else { panic!("expected FocusedOn") };
        assert_eq!(monitor.modifiers.occupied, Some(true));
        // bspwm's examples: a `#` inside the MONITOR_SEL, a `:` inside the reference.
        let sel = DesktopSelector::parse("primary#next:focused").unwrap();
        assert!(sel.reference.is_none());
        let DesktopDescriptor::FocusedOn(monitor) = sel.descriptor else { panic!("expected FocusedOn") };
        assert_eq!(monitor.reference.unwrap().descriptor, MonitorDescriptor::Primary);
        let sel = DesktopSelector::parse("DisplayPort-1:focused#next.local").unwrap();
        assert_eq!(sel.descriptor, DesktopDescriptor::Cycle(CycleDir::Next));
        assert_eq!(sel.modifiers.local, Some(true));
        assert!(matches!(sel.reference.unwrap().descriptor, DesktopDescriptor::FocusedOn(_)));
    }

    #[test]
    fn numeric_text_is_looked_up_not_fixed_as_an_id() {
        assert_eq!(
            DesktopSelector::parse("3").unwrap().descriptor,
            DesktopDescriptor::Lookup("3".to_string())
        );
        assert_eq!(
            MonitorSelector::parse("^2").unwrap().descriptor,
            MonitorDescriptor::Lookup("^2".to_string())
        );
    }

    #[test]
    fn percent_takes_the_rest_as_a_name_only_at_the_start() {
        let sel = DesktopSelector::parse("%a.b#c").unwrap();
        assert_eq!(sel.descriptor, DesktopDescriptor::Name("a.b#c".to_string()));
        assert!(sel.reference.is_none());
        // After a `#`, `%` is part of the text, as in bspwm.
        let sel = DesktopSelector::parse("focused#%3").unwrap();
        assert_eq!(sel.descriptor, DesktopDescriptor::Lookup("%3".to_string()));
        assert_eq!(
            MonitorSelector::parse("%eDP-1.x").unwrap().descriptor,
            MonitorDescriptor::Name("eDP-1.x".to_string())
        );
    }

    #[test]
    fn monitor_selector_parses_primary() {
        assert_eq!(
            MonitorSelector::parse("primary").unwrap().descriptor,
            MonitorDescriptor::Primary
        );
    }
}
