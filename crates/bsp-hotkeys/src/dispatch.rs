//! Classifies a binding's already-expanded command text
//! ([`crate::expand::ExpandedBinding::command`]): a plain `bspc` call
//! with only literal arguments can skip a process spawn entirely and go
//! straight into `bsp-ipc`'s command parser; anything else needs a real
//! shell.
//!
//! bspwm has no equivalent here — sxhkd always spawns `sh -c` for every
//! single binding, no exceptions (`src/helpers.c` `run()`). This module
//! implements `docs/bsp-hotkeys.md`'s own "Binding execution" decision
//! instead, not a ported bspwm behavior: skip spawning `sh` and `bspc`
//! on every press of a frequent key, and apply commands in key-press
//! order with no process races.
//!
//! This crate only classifies and tokenizes; it does not depend on
//! `bsp-ipc` and does not dispatch anything itself. Actually running
//! the in-process path (handing [`Dispatch::InlineBspc`]'s tokens to
//! `bsp_ipc::command::parse`) is `bsp-compositor`'s job, the one crate
//! that already depends on both (`docs/design.md` Architecture: this
//! crate's only dependency is `xkbcommon`).

/// Where a binding's command should run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Dispatch {
    /// A `bspc` call with only literal arguments, already split into
    /// words — ready for `bsp_ipc::command::parse`.
    InlineBspc(Vec<String>),
    /// Needs a real shell: not a `bspc` call, uses a shell feature, or
    /// the tokenizer could not confidently split it (an unbalanced
    /// quote) — kept as the original, unmodified text for `sh -c`.
    Shell(String),
}

/// Classifies `command`.
///
/// Eligible for [`Dispatch::InlineBspc`] only when *every* condition
/// holds: the first word is exactly `bspc` (not a path to it, and not
/// `bspc-rs` — matching what a real, shared `sxhkdrc` actually
/// contains, `docs/migrating.md`), no *unquoted* shell metacharacter
/// appears anywhere in the rest, and every quote is balanced. A
/// metacharacter inside a quoted argument (`bspc rule -a "Firefox:*:*"
/// …`) does not disqualify it — a real shell would treat it as inert
/// there too.
pub fn classify(command: &str) -> Dispatch {
    if !starts_with_bare_bspc(command) {
        return Dispatch::Shell(command.to_string());
    }
    match tokenize(command) {
        Some(tokens) => Dispatch::InlineBspc(tokens),
        None => Dispatch::Shell(command.to_string()),
    }
}

fn starts_with_bare_bspc(command: &str) -> bool {
    command
        .split_whitespace()
        .next()
        .is_some_and(|first| first == "bspc")
}

/// Splits `s` on unquoted whitespace, honoring single and double
/// quotes (stripped from the output), and bails to `None` ("needs a
/// shell") the moment an unquoted shell metacharacter, a `$`, `` ` `` or
/// `\` inside double quotes, an unquoted word starting with `#`, or an
/// unbalanced quote is found. Deliberately conservative: a missed optimization is harmless
/// (the shell path still works), a wrong split is not.
fn tokenize(s: &str) -> Option<Vec<String>> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut quote: Option<char> = None;

    for c in s.chars() {
        match quote {
            // `$`, `` ` `` and `\` still expand inside double quotes.
            Some('"') if matches!(c, '$' | '`' | '\\') => return None,
            Some(q) => {
                if c == q {
                    quote = None;
                } else {
                    current.push(c);
                }
            }
            None if c == '\'' || c == '"' => {
                quote = Some(c);
                in_token = true;
            }
            None if c.is_whitespace() => {
                if in_token {
                    tokens.push(std::mem::take(&mut current));
                    in_token = false;
                }
            }
            None if is_shell_metacharacter(c) => return None,
            // An unquoted word starting with `#` begins a shell comment.
            None if c == '#' && !in_token => return None,
            None => {
                current.push(c);
                in_token = true;
            }
        }
    }
    if quote.is_some() {
        return None;
    }
    if in_token {
        tokens.push(current);
    }
    Some(tokens)
}

/// Characters that change a POSIX shell's behavior when unquoted:
/// variable/command substitution (`$`, `` ` ``), subshells (`(`/`)`),
/// background/sequencing/piping (`&`/`;`/`|`), redirects (`<`/`>`),
/// multiple commands (newline), home-directory expansion (`~`),
/// globbing (`*`/`?`/`[`), and escaping (`\`) — anything that could
/// make the literally-typed argument mean something other than itself.
fn is_shell_metacharacter(c: char) -> bool {
    matches!(
        c,
        '$' | '`' | '(' | ')' | '&' | '|' | ';' | '<' | '>' | '\n' | '~' | '*' | '?' | '[' | '\\'
    )
}

/// Splits sxhkd's synchronous marker off a command line: `(true, rest)`
/// when it begins with `;`, `rest` being the text after the `;` and the
/// blanks that follow it; `(false, command)` otherwise.
///
/// sxhkd: `src/types.c` `make_hotkey()`: `if (command[0] ==
/// SYNCHRONOUS_CHAR) { command = lgraph(command+1); hk->sync = true; }`,
/// `SYNCHRONOUS_CHAR` being `';'` (`src/types.h`); `lgraph()`
/// (`src/helpers.c`) skips the characters `isgraph()` rejects. Here only
/// ASCII blanks and control characters are skipped: in sxhkd's C locale
/// `isgraph()` also rejects every non-ASCII byte, which would cut a
/// command starting with a non-ASCII word (and is undefined for a
/// negative `char`).
#[must_use]
pub fn split_sync(command: &str) -> (bool, &str) {
    match command.strip_prefix(';') {
        Some(rest) => (true, rest.trim_start_matches(|c: char| c.is_ascii_whitespace() || c.is_ascii_control())),
        None => (false, command),
    }
}

/// How many hotkey commands may wait behind a synchronous one
/// ([`CommandQueue`]); later ones are dropped with a warning.
pub const SYNC_QUEUE_CAP: usize = 32;

/// How long a synchronous command may hold the commands behind it before
/// the queue goes on without it ([`CommandQueue::expire`]).
pub const SYNC_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// A command [`CommandQueue`] says to start now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job<T> {
    /// The command.
    pub item: T,
    /// `Some(token)` for a synchronous command: nothing else starts until
    /// [`CommandQueue::exited`] is called with this token (or the timeout
    /// passes, [`CommandQueue::expire`]).
    pub wait: Option<u64>,
}

/// Runs hotkey commands in the order their keys fired, holding every later
/// one while a synchronous (`;`) command runs — without blocking: the
/// caller starts what [`Self::push`]/[`Self::exited`]/[`Self::expire`]
/// return, and reports the synchronous command's exit.
///
/// sxhkd: `src/helpers.c` `spawn()`: for a synchronous command the forked
/// child `execute()`s the command itself, and sxhkd's `wait(NULL)` returns
/// only when it exits; for any other command the child forks again and
/// exits at once, so the same `wait(NULL)` returns immediately. sxhkd is
/// single-threaded, so while it waits no other hotkey is handled — and the
/// keyboard stays frozen, since its keys are grabbed with
/// `XCB_GRAB_MODE_SYNC` and only its next `xcb_allow_events()` thaws them.
/// A Wayland compositor cannot stop like that (every client would freeze),
/// so here keys keep being matched and only the commands wait, up to
/// [`SYNC_QUEUE_CAP`] of them and for at most [`SYNC_TIMEOUT`] per
/// synchronous command; neither limit exists in sxhkd.
#[derive(Debug, Clone)]
pub struct CommandQueue<T> {
    /// The synchronous command being waited for: its token and start time.
    waiting: Option<(u64, std::time::Instant)>,
    /// Commands held behind it, each with whether it is synchronous.
    queue: std::collections::VecDeque<(T, bool)>,
    next_token: u64,
    cap: usize,
    timeout: std::time::Duration,
}

impl<T> Default for CommandQueue<T> {
    fn default() -> Self {
        Self::new(SYNC_QUEUE_CAP, SYNC_TIMEOUT)
    }
}

impl<T> CommandQueue<T> {
    /// An empty queue holding at most `cap` commands, waiting at most
    /// `timeout` for each synchronous one.
    #[must_use]
    pub fn new(cap: usize, timeout: std::time::Duration) -> Self {
        Self { waiting: None, queue: std::collections::VecDeque::new(), next_token: 0, cap, timeout }
    }

    /// A hotkey fired `item` (`sync`: it is a synchronous command that must
    /// end before the next one starts). Returns the commands to start now,
    /// in order — `item` itself unless a synchronous command is running —
    /// or `Err(item)` when the queue is full and `item` is dropped.
    pub fn push(&mut self, item: T, sync: bool, now: std::time::Instant) -> Result<Vec<Job<T>>, T> {
        if self.waiting.is_some() && self.queue.len() >= self.cap {
            return Err(item);
        }
        self.queue.push_back((item, sync));
        Ok(self.drain(now))
    }

    /// The synchronous command `token` ended (or could not be started).
    /// Returns the commands to start now; nothing for a token not waited
    /// for (one that already timed out).
    pub fn exited(&mut self, token: u64, now: std::time::Instant) -> Vec<Job<T>> {
        if self.waiting.is_some_and(|(t, _)| t == token) {
            self.waiting = None;
            return self.drain(now);
        }
        Vec::new()
    }

    /// Gives up waiting for the synchronous command once it has run for
    /// the timeout: returns the commands to start now (none when nothing
    /// waited behind it), or `None` when there is nothing to give up yet.
    pub fn expire(&mut self, now: std::time::Instant) -> Option<Vec<Job<T>>> {
        match self.waiting {
            Some((_, since)) if now.saturating_duration_since(since) >= self.timeout => {
                self.waiting = None;
                Some(self.drain(now))
            }
            _ => None,
        }
    }

    /// The token of the synchronous command being waited for.
    #[must_use]
    pub fn waiting(&self) -> Option<u64> {
        self.waiting.map(|(t, _)| t)
    }

    /// How many commands wait behind it.
    #[must_use]
    pub fn len(&self) -> usize {
        self.queue.len()
    }

    /// Whether no command waits.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    /// The per-command timeout.
    #[must_use]
    pub fn timeout(&self) -> std::time::Duration {
        self.timeout
    }

    /// Takes commands from the front until one is synchronous (which is
    /// then waited for) or none is left.
    fn drain(&mut self, now: std::time::Instant) -> Vec<Job<T>> {
        let mut jobs = Vec::new();
        while self.waiting.is_none() {
            let Some((item, sync)) = self.queue.pop_front() else {
                break;
            };
            let wait = sync.then(|| {
                let token = self.next_token;
                self.next_token = self.next_token.wrapping_add(1);
                self.waiting = Some((token, now));
                token
            });
            jobs.push(Job { item, wait });
        }
        jobs
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::time::{Duration, Instant};

    #[test]
    fn split_sync_strips_the_semicolon_and_the_blanks_after_it() {
        assert_eq!(split_sync(";bspc node -c"), (true, "bspc node -c"));
        assert_eq!(split_sync(";  \tsleep 1"), (true, "sleep 1"));
        assert_eq!(split_sync("sleep 1; echo"), (false, "sleep 1; echo"));
        assert_eq!(split_sync(" ;x"), (false, " ;x"), "only a first-character `;`");
        assert_eq!(split_sync(";"), (true, ""));
        assert_eq!(split_sync(";éclair"), (true, "éclair"));
    }

    fn items(jobs: &[Job<&'static str>]) -> Vec<(&'static str, bool)> {
        jobs.iter().map(|j| (j.item, j.wait.is_some())).collect()
    }

    #[test]
    fn commands_start_at_once_while_nothing_synchronous_runs() {
        let mut q = CommandQueue::default();
        let now = Instant::now();
        assert_eq!(items(&q.push("a", false, now).unwrap()), vec![("a", false)]);
        assert_eq!(items(&q.push("b", false, now).unwrap()), vec![("b", false)]);
        assert_eq!(q.waiting(), None);
    }

    #[test]
    fn commands_wait_behind_a_synchronous_one_in_order() {
        let mut q = CommandQueue::default();
        let now = Instant::now();
        let first = q.push("sync1", true, now).unwrap();
        assert_eq!(items(&first), vec![("sync1", true)]);
        let token = first[0].wait.unwrap();
        assert_eq!(q.push("a", false, now).unwrap(), vec![]);
        assert_eq!(q.push("sync2", true, now).unwrap(), vec![]);
        assert_eq!(q.push("b", false, now).unwrap(), vec![]);
        assert_eq!(q.len(), 3);
        // A stale token changes nothing.
        assert_eq!(q.exited(token + 100, now), vec![]);
        // The exit starts everything up to and including the next sync one.
        let next = q.exited(token, now);
        assert_eq!(items(&next), vec![("a", false), ("sync2", true)]);
        let token2 = next[1].wait.unwrap();
        assert_ne!(token, token2);
        assert_eq!(q.exited(token, now), vec![], "already exited");
        assert_eq!(items(&q.exited(token2, now)), vec![("b", false)]);
        assert!(q.is_empty());
        assert_eq!(q.waiting(), None);
    }

    #[test]
    fn a_full_queue_drops_new_commands() {
        let mut q = CommandQueue::new(2, Duration::from_secs(10));
        let now = Instant::now();
        let token = q.push("sync", true, now).unwrap()[0].wait.unwrap();
        assert!(q.push("a", false, now).is_ok());
        assert!(q.push("b", false, now).is_ok());
        assert_eq!(q.push("c", false, now), Err("c"));
        assert_eq!(items(&q.exited(token, now)), vec![("a", false), ("b", false)]);
        // Nothing synchronous runs: no cap applies.
        for _ in 0..5 {
            assert!(q.push("d", false, now).is_ok());
        }
    }

    #[test]
    fn the_queue_goes_on_after_the_timeout() {
        let mut q = CommandQueue::new(8, Duration::from_secs(10));
        let start = Instant::now();
        let token = q.push("hang", true, start).unwrap()[0].wait.unwrap();
        q.push("a", false, start).unwrap();
        assert_eq!(q.expire(start + Duration::from_secs(9)), None);
        assert_eq!(items(&q.expire(start + Duration::from_secs(10)).unwrap()), vec![("a", false)]);
        assert_eq!(q.expire(start + Duration::from_secs(30)), None, "nothing left to give up");
        // The late exit of the abandoned command is ignored.
        assert_eq!(q.exited(token, start + Duration::from_secs(31)), vec![]);
        // A second synchronous command gets its own full timeout.
        let later = start + Duration::from_secs(40);
        q.push("sync2", true, later).unwrap();
        q.push("b", false, later).unwrap();
        assert_eq!(q.expire(later + Duration::from_secs(5)), None);
        assert_eq!(items(&q.expire(later + Duration::from_secs(10)).unwrap()), vec![("b", false)]);
        // A synchronous command alone: given up with nothing behind it.
        let alone = later + Duration::from_secs(60);
        q.push("sync3", true, alone).unwrap();
        assert_eq!(q.expire(alone + Duration::from_secs(10)), Some(vec![]));
        assert_eq!(q.waiting(), None);
    }

    #[test]
    fn an_inline_command_behind_a_synchronous_one_waits_too() {
        // The compositor runs an inline `bspc` call as a non-synchronous job:
        // it still keeps its place in key order.
        let mut q = CommandQueue::default();
        let now = Instant::now();
        let token = q.push("sh: sleep 1", true, now).unwrap()[0].wait.unwrap();
        assert_eq!(q.push("inline: bspc node -f west", false, now).unwrap(), vec![]);
        assert_eq!(items(&q.exited(token, now)), vec![("inline: bspc node -f west", false)]);
    }

    #[test]
    fn a_literal_bspc_call_is_split_for_inline_dispatch() {
        assert_eq!(
            classify("bspc node -f west"),
            Dispatch::InlineBspc(vec![
                "bspc".to_string(),
                "node".to_string(),
                "-f".to_string(),
                "west".to_string(),
            ])
        );
    }

    #[test]
    fn a_quoted_argument_with_spaces_becomes_one_token() {
        assert_eq!(
            classify(r#"bspc rule -a "Firefox:*:*" state=floating"#),
            Dispatch::InlineBspc(vec![
                "bspc".to_string(),
                "rule".to_string(),
                "-a".to_string(),
                "Firefox:*:*".to_string(),
                "state=floating".to_string(),
            ])
        );
    }

    #[test]
    fn a_metacharacter_inside_quotes_does_not_force_a_shell() {
        // The `*` above is inside double quotes; a real shell would not
        // glob it there either.
        assert!(matches!(
            classify(r#"bspc rule -a "Firefox:*:*" state=floating"#),
            Dispatch::InlineBspc(_)
        ));
    }

    #[test]
    fn an_unquoted_shell_feature_falls_back_to_a_shell() {
        let cmd = "bspc node -f west || bspc monitor -f west";
        assert_eq!(classify(cmd), Dispatch::Shell(cmd.to_string()));
    }

    #[test]
    fn anything_that_is_not_bspc_falls_back_to_a_shell() {
        assert_eq!(
            classify("alacritty"),
            Dispatch::Shell("alacritty".to_string())
        );
    }

    #[test]
    fn bspc_rs_is_not_treated_as_bspc() {
        // Real sxhkdrc files say `bspc`, matching stock bspwm — not the
        // path to this project's own client (`docs/migrating.md`).
        let cmd = "bspc-rs node -f west";
        assert_eq!(classify(cmd), Dispatch::Shell(cmd.to_string()));
    }

    #[test]
    fn an_unbalanced_quote_safely_falls_back_to_a_shell() {
        let cmd = r#"bspc rule -a "Firefox state=floating"#;
        assert_eq!(classify(cmd), Dispatch::Shell(cmd.to_string()));
    }

    #[test]
    fn single_quotes_work_like_double_quotes() {
        assert_eq!(
            classify("bspc rule -a 'Firefox:*:*'"),
            Dispatch::InlineBspc(vec![
                "bspc".to_string(),
                "rule".to_string(),
                "-a".to_string(),
                "Firefox:*:*".to_string(),
            ])
        );
    }

    #[test]
    fn empty_command_falls_back_to_a_shell() {
        assert_eq!(classify(""), Dispatch::Shell(String::new()));
    }

    #[test]
    fn dollar_variable_expansion_falls_back_to_a_shell() {
        let cmd = "bspc node -f $DIR";
        assert_eq!(classify(cmd), Dispatch::Shell(cmd.to_string()));
    }

    #[test]
    fn expansions_inside_double_quotes_and_comments_need_a_shell() {
        for cmd in [
            r#"bspc node -d "$(bspc query -D -d next.local)" --follow"#,
            r#"bspc node -d "`bspc query -D -d next`""#,
            r#"bspc rule -a "a\"b""#,
            "bspc node -f west # focus",
        ] {
            assert_eq!(classify(cmd), Dispatch::Shell(cmd.to_string()), "{cmd}");
        }
        // Inert in single quotes, and `#` inside a word is not a comment.
        assert!(matches!(
            classify("bspc rule -a '$x' a#b"),
            Dispatch::InlineBspc(_)
        ));
    }
}
