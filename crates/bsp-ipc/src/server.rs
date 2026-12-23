//! Non-blocking Unix socket listener and connections, driven by the
//! compositor's event loop.
//!
//! bspwm: `src/bspwm.c` `main()`'s `select`/`accept`/`recv` loop and
//! `src/subscribe.c` (`add_subscriber()`, `put_status()`,
//! `prune_dead_subscribers()`). One `recv()` is treated as one whole
//! request (bspwm never loops reading more for a single command,
//! `src/bspwm.c`: `recv(cli_fd, msg, sizeof(msg)-1, 0)`), and every
//! command but `subscribe` gets exactly one reply before the connection
//! closes.
//!
//! This module provides the raw building blocks — [`Listener`],
//! [`Connection`], [`Subscribers`] — as plain, non-blocking, `poll`-driven
//! types with no event loop of their own: `bsp-ipc` stays free of
//! `calloop` (`docs/design.md`, Architecture), so wiring a `Listener`'s
//! and every open `Connection`'s file descriptor into the compositor's
//! actual event loop is `bsp-compositor`'s job (nested compositor), which does not
//! exist yet. What is here is fully usable and tested against real Unix
//! sockets today.

use std::collections::HashMap;
use std::fs;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};

use crate::command::SubscriberMask;
use crate::report::EventKind;
use crate::wire::{self, Reply};

/// The control socket, bound and listening in non-blocking mode.
pub struct Listener {
    inner: UnixListener,
    path: PathBuf,
    /// The socket file's `(device, inode)` once bound: only that file is
    /// removed on drop, never one another instance bound at the same path.
    file_id: Option<(u64, u64)>,
}

impl Listener {
    /// Binds and listens on `path`, removing a stale socket file left
    /// behind by a previous run first, and setting the socket's mode to
    /// `0600` (`docs/design.md`, Session/security: "created in
    /// `XDG_RUNTIME_DIR` with mode 0600, in a directory only you can
    /// read" — the directory permission is the caller's responsibility,
    /// typically already `0700` for `XDG_RUNTIME_DIR`).
    ///
    /// Fails with [`io::ErrorKind::AddrInUse`] when a running server (another
    /// instance on another VT) answers at `path`: its socket is left alone.
    pub fn bind(path: &Path) -> io::Result<Self> {
        use std::os::unix::fs::MetadataExt;
        if path.exists() {
            if UnixStream::connect(path).is_ok() {
                return Err(io::Error::new(io::ErrorKind::AddrInUse, "another instance is listening there"));
            }
            fs::remove_file(path)?;
        }
        let inner = UnixListener::bind(path)?;
        inner.set_nonblocking(true)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        let file_id = fs::metadata(path).ok().map(|m| (m.dev(), m.ino()));
        Ok(Self {
            inner,
            path: path.to_path_buf(),
            file_id,
        })
    }

    /// The path this listener is bound at.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Accepts a pending connection, if any. Returns `Ok(None)` rather
    /// than blocking when there is nothing to accept yet.
    pub fn accept(&self) -> io::Result<Option<Connection>> {
        match self.inner.accept() {
            Ok((stream, _addr)) => {
                stream.set_nonblocking(true)?;
                Ok(Some(Connection::new(stream)))
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(None),
            Err(e) => Err(e),
        }
    }
}

impl AsRawFd for Listener {
    fn as_raw_fd(&self) -> RawFd {
        self.inner.as_raw_fd()
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        use std::os::unix::fs::MetadataExt;
        // Only our own socket file: a second instance may have bound the path
        // since (it does not while we answer, but a stale file may be replaced).
        let ours = fs::metadata(&self.path).ok().map(|m| (m.dev(), m.ino()));
        if ours.is_some() && ours == self.file_id {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// One accepted client connection.
pub struct Connection {
    stream: UnixStream,
    /// A reply the socket did not take yet (see [`Connection::send_reply`]).
    queued: Vec<u8>,
}

impl Connection {
    fn new(stream: UnixStream) -> Self {
        Self { stream, queued: Vec::new() }
    }

    /// Attempts one non-blocking read of a whole request. `Ok(None)`
    /// means no data is available yet (try again once the fd is
    /// readable); `Err` with `UnexpectedEof` means the peer closed the
    /// connection.
    ///
    /// bspwm: `src/bspwm.c` `main()`'s `recv(cli_fd, msg, sizeof(msg)-1, 0)`.
    pub fn try_read_request(&mut self) -> io::Result<Option<Vec<String>>> {
        let mut buf = [0u8; 8192];
        match self.stream.read(&mut buf) {
            Ok(0) => Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "client closed the connection",
            )),
            Ok(n) => Ok(Some(wire::decode_request(&buf[..n]))),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Sends a reply and, for anything but `subscribe`, the caller then
    /// drops this `Connection` to close it (bspwm: `process_message()`
    /// `fflush`/`fclose`s the response stream for every domain but
    /// `subscribe`, which `return`s early to keep it open).
    ///
    /// The reply is queued and as much as the socket takes is written at once;
    /// the rest stays queued and [`Connection::flush`] writes it later, so a
    /// reply larger than the socket buffer (a `wm -d` dump, a big `query -T`)
    /// never makes the compositor wait for a slow reader. The connection is
    /// closed after the last byte, which is the caller's job (bspwm writes
    /// through a blocking `FILE *`; waiting is not an option here).
    pub fn send_reply(&mut self, reply: Reply) -> io::Result<()> {
        self.queued.extend_from_slice(&reply.into_bytes());
        self.flush().map(|_| ())
    }

    /// Writes as much of the queued reply as the socket takes now. `Ok(true)` when
    /// nothing is left to write.
    pub fn flush(&mut self) -> io::Result<bool> {
        while !self.queued.is_empty() {
            match self.stream.write(&self.queued) {
                Ok(0) => return Err(io::Error::new(io::ErrorKind::WriteZero, "peer stopped reading")),
                Ok(n) => {
                    self.queued.drain(..n);
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(false),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(true)
    }

    /// Whether part of a reply is still waiting for the socket.
    pub fn has_queued(&self) -> bool {
        !self.queued.is_empty()
    }

    /// One non-blocking write of as much of `buf` as the socket takes now.
    fn write_some(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.stream.write(buf)
    }
}

/// How long a reply may wait for a slow reader before the connection is dropped.
pub const REPLY_WRITE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// How much unread output a subscriber may have queued before it is dropped
/// (a bar script that stopped reading must not grow the compositor forever).
pub const MAX_QUEUED_BYTES: usize = 1 << 20;

impl AsRawFd for Connection {
    fn as_raw_fd(&self) -> RawFd {
        self.stream.as_raw_fd()
    }
}

/// A `subscribe`d connection's state.
///
/// bspwm: `src/types.h` `subscriber_list_t` (`stream`/`fifo_path`/`field`/`count`).
pub struct Subscriber {
    sink: Sink,
    masks: Vec<SubscriberMask>,
    /// Remaining event deliveries before this subscriber is dropped, or
    /// `None` for unlimited (`-c`/`--count`).
    remaining: Option<u32>,
    /// Lines the socket did not take yet, oldest first. A slow reader falls
    /// behind here instead of being dropped; the queue is written out
    /// whenever the next line is delivered.
    queued: Vec<u8>,
    /// The count ran out: nothing more is accepted, and the subscriber is
    /// dropped as soon as what is queued has been written (bspwm blocks
    /// until a FIFO reader has taken it; this does not).
    done: bool,
}

/// Where a subscriber's lines go: its request connection, or a FIFO.
enum Sink {
    Socket(Connection),
    Fifo(FifoSink),
}

impl Sink {
    fn write_some(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Sink::Socket(c) => c.write_some(buf),
            Sink::Fifo(f) => f.write_some(buf),
        }
    }

    /// A FIFO nobody has opened for reading yet.
    fn waiting_for_reader(&self) -> bool {
        matches!(self, Sink::Fifo(f) if f.file.is_none())
    }

    /// Opens a FIFO's write end if a reader has appeared. `false` once the
    /// FIFO is to be given up (no reader in [`FIFO_OPEN_TIMEOUT`], or the
    /// path is no longer ours). Does nothing for a socket or an open FIFO.
    ///
    /// bspwm's `fopen(fifo_path, "w")` lets a reader's `open()` return at
    /// once; so must this, even while no line is queued, or a script that
    /// opens the FIFO before causing its first event would wait forever.
    fn open_if_waiting(&mut self) -> bool {
        match self {
            Sink::Fifo(f) if f.file.is_none() => f.try_open().is_ok(),
            _ => true,
        }
    }
}

/// How long a `subscribe --fifo` FIFO waits for its first reader before it is
/// removed (bspwm waits forever, blocking the whole window manager).
pub const FIFO_OPEN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// bspwm: `src/subscribe.h` `FIFO_TEMPLATE`.
const FIFO_PREFIX: &str = "bspwm_fifo.";

/// The FIFO of a `subscribe --fifo` subscriber, created at `path` and removed
/// again on drop (bspwm: `remove_subscriber()`'s `unlink(sb->fifo_path)`).
pub struct FifoSink {
    path: PathBuf,
    /// `(device, inode)` of the FIFO we created: only that file is unlinked.
    file_id: Option<(u64, u64)>,
    /// The write end, once a reader has opened the other end.
    file: Option<fs::File>,
    created: std::time::Instant,
}

/// `dir/bspwm_fifo.XXXXXX` with the six characters taken from `random`
/// (bspwm: `mktempfifo(FIFO_TEMPLATE)`'s `mkstemp` template).
pub fn fifo_path_in(dir: &Path, random: [u8; 6]) -> PathBuf {
    const CHARS: &[u8; 62] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    let suffix: String = random
        .iter()
        .map(|b| char::from(CHARS[usize::from(*b) % CHARS.len()]))
        .collect();
    dir.join(format!("{FIFO_PREFIX}{suffix}"))
}

impl FifoSink {
    /// Creates a FIFO in `$XDG_RUNTIME_DIR`, or `/tmp` without it (bspwm:
    /// `src/helpers.c` `mktempfifo()`).
    pub fn create() -> io::Result<Self> {
        let dir = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/tmp"));
        Self::create_in(&dir)
    }

    /// Creates a FIFO with an unpredictable name in `dir`, mode `0600`
    /// (bspwm: `0666`). `mknod` fails when the name exists, so a pre-existing
    /// file or symlink is never used; a new name is tried instead.
    pub fn create_in(dir: &Path) -> io::Result<Self> {
        use rustix::fs::{mknodat, FileType, Mode, CWD};
        use std::os::unix::fs::MetadataExt;
        let mut last = io::Error::new(io::ErrorKind::AlreadyExists, "no free FIFO name");
        for _ in 0..16 {
            let mut random = [0u8; 6];
            fs::File::open("/dev/urandom")?.read_exact(&mut random)?;
            let path = fifo_path_in(dir, random);
            match mknodat(CWD, &path, FileType::Fifo, Mode::RUSR | Mode::WUSR, 0) {
                Ok(()) => {
                    let file_id = fs::symlink_metadata(&path).ok().map(|m| (m.dev(), m.ino()));
                    return Ok(Self { path, file_id, file: None, created: std::time::Instant::now() });
                }
                Err(rustix::io::Errno::EXIST) => last = io::Error::from(rustix::io::Errno::EXIST),
                Err(e) => return Err(e.into()),
            }
        }
        Err(last)
    }

    /// Where the FIFO is.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Opens the write end without blocking. `Ok(false)` while no reader has
    /// the FIFO open (`ENXIO`); an error once [`FIFO_OPEN_TIMEOUT`] has passed.
    fn try_open(&mut self) -> io::Result<bool> {
        use rustix::fs::{fstat, open, FileType, Mode, OFlags};
        let flags = OFlags::WRONLY | OFlags::NONBLOCK | OFlags::CLOEXEC | OFlags::NOFOLLOW;
        match open(&self.path, flags, Mode::empty()) {
            Ok(fd) => {
                // Still the FIFO we made, not something put in its place.
                let st = fstat(&fd)?;
                let ours = self.file_id == Some((st.st_dev as u64, st.st_ino as u64));
                if !ours || FileType::from_raw_mode(st.st_mode) != FileType::Fifo {
                    return Err(io::Error::new(io::ErrorKind::PermissionDenied, "FIFO was replaced"));
                }
                self.file = Some(fs::File::from(fd));
                Ok(true)
            }
            Err(rustix::io::Errno::NXIO) => {
                if self.created.elapsed() >= FIFO_OPEN_TIMEOUT {
                    Err(io::Error::new(io::ErrorKind::TimedOut, "no reader opened the FIFO"))
                } else {
                    Ok(false)
                }
            }
            Err(e) => Err(e.into()),
        }
    }

    /// One non-blocking write; `WouldBlock` while there is no reader yet or
    /// the pipe is full, `BrokenPipe` once the reader is gone.
    fn write_some(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.file.is_none() && !self.try_open()? {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        match self.file.as_mut() {
            Some(f) => f.write(buf),
            None => Err(io::ErrorKind::WouldBlock.into()),
        }
    }
}

impl Drop for FifoSink {
    fn drop(&mut self) {
        use std::os::unix::fs::MetadataExt;
        let ours = fs::symlink_metadata(&self.path).ok().map(|m| (m.dev(), m.ino()));
        if ours.is_some() && ours == self.file_id {
            let _ = fs::remove_file(&self.path);
        }
    }
}

impl Subscriber {
    /// Whether this subscriber's masks cover `kind`.
    ///
    /// bspwm: `src/subscribe.h` `subscriber_mask_t` (`SBSC_MASK_MONITOR`/
    /// `SBSC_MASK_DESKTOP`/`SBSC_MASK_NODE` are contiguous bit ranges over
    /// exactly the category's events; `SBSC_MASK_ALL` additionally covers
    /// `pointer_action`, which no single-word category does).
    pub fn wants(&self, kind: EventKind) -> bool {
        use EventKind::*;
        self.masks.iter().any(|m| match m {
            SubscriberMask::All => true,
            SubscriberMask::Report => false,
            SubscriberMask::Monitor => matches!(
                kind,
                MonitorAdd
                    | MonitorRename
                    | MonitorRemove
                    | MonitorSwap
                    | MonitorFocus
                    | MonitorGeometry
            ),
            SubscriberMask::Desktop => matches!(
                kind,
                DesktopAdd
                    | DesktopRename
                    | DesktopRemove
                    | DesktopSwap
                    | DesktopTransfer
                    | DesktopFocus
                    | DesktopActivate
                    | DesktopLayout
            ),
            SubscriberMask::Node => matches!(
                kind,
                NodeAdd
                    | NodeRemove
                    | NodeSwap
                    | NodeTransfer
                    | NodeFocus
                    | NodePresel
                    | NodeStack
                    | NodeActivate
                    | NodeGeometry
                    | NodeState
                    | NodeFlag
                    | NodeLayer
            ),
            SubscriberMask::Event(k) => *k == kind,
        })
    }

    /// Writes as much of the queue as the socket takes without blocking.
    /// `false` if the connection is dead.
    fn flush(&mut self) -> bool {
        if self.queued.is_empty() {
            return self.sink.open_if_waiting();
        }
        while !self.queued.is_empty() {
            match self.sink.write_some(&self.queued) {
                Ok(0) => return false,
                Ok(n) => {
                    self.queued.drain(..n);
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => return false,
            }
        }
        true
    }

    /// Whether this subscriber wants `report` lines.
    pub fn wants_report(&self) -> bool {
        self.masks
            .iter()
            .any(|m| matches!(m, SubscriberMask::All | SubscriberMask::Report))
            || self.masks.is_empty()
    }

    /// Delivers `line` (already newline-terminated) if `wants`/`wants_report`
    /// said yes, decrementing and expiring this subscriber's `--count` as
    /// bspwm's `put_status()` does. Returns `false` if the subscriber
    /// should now be dropped (write failed, or its count ran out).
    fn deliver(&mut self, line: &str) -> bool {
        if self.done {
            return !self.finished();
        }
        self.queued.extend_from_slice(line.as_bytes());
        if !self.flush() || self.queued.len() > MAX_QUEUED_BYTES {
            return false;
        }
        if let Some(r) = &mut self.remaining {
            *r = r.saturating_sub(1);
            if *r == 0 {
                self.done = true;
            }
        }
        !self.finished()
    }

    /// The count ran out and everything is written.
    fn finished(&self) -> bool {
        self.done && self.queued.is_empty()
    }
}

/// The set of open `subscribe` connections, and delivery to them.
///
/// bspwm: `src/bspwm.h` `subscribe_head`/`subscribe_tail`.
#[derive(Default)]
pub struct Subscribers {
    next_id: u64,
    by_id: HashMap<u64, Subscriber>,
}

impl Subscribers {
    /// An empty subscriber set.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a new subscriber, immediately sending the current report
    /// line if it wants `report` (bspwm: `src/subscribe.c`
    /// `add_subscriber()` prints one report line right away). `masks`
    /// empty means "report only" (bspwm: `cmd_subscribe()`, `field == 0`
    /// defaults to `SBSC_MASK_REPORT`).
    pub fn add(
        &mut self,
        connection: Connection,
        masks: Vec<SubscriberMask>,
        count: Option<u32>,
        initial_report: &str,
    ) -> u64 {
        self.add_sink(Sink::Socket(connection), masks, count, initial_report)
    }

    /// [`Subscribers::add`] for `subscribe --fifo`: lines go to `fifo`, which
    /// is removed when the subscriber is dropped (bspwm: `cmd_subscribe()`
    /// with `fifo_path` set). Nothing blocks while no reader has opened it.
    pub fn add_fifo(
        &mut self,
        fifo: FifoSink,
        masks: Vec<SubscriberMask>,
        count: Option<u32>,
        initial_report: &str,
    ) -> u64 {
        self.add_sink(Sink::Fifo(fifo), masks, count, initial_report)
    }

    fn add_sink(
        &mut self,
        sink: Sink,
        masks: Vec<SubscriberMask>,
        count: Option<u32>,
        initial_report: &str,
    ) -> u64 {
        let mut sub = Subscriber {
            sink,
            masks,
            remaining: count,
            queued: Vec::new(),
            done: false,
        };
        let id = self.next_id;
        self.next_id += 1;
        if sub.wants_report() && !sub.deliver(initial_report) {
            return id; // dropped immediately; caller sees it absent from `by_id`
        }
        self.by_id.insert(id, sub);
        id
    }

    /// Delivers `event` to the subscriber `id` alone, whatever its mask, as the
    /// first line of a state it asked for (the active keyboard layout). Drops
    /// it like [`Subscribers::broadcast_event`]; nothing if it is gone already.
    pub fn send_event(&mut self, id: u64, event: &crate::report::Event) {
        let line = format!("{event}\n");
        if self.by_id.get_mut(&id).is_some_and(|sub| !sub.deliver(&line)) {
            self.by_id.remove(&id);
        }
    }

    /// Delivers `event` to every subscriber whose mask covers it,
    /// dropping any that fail or run out of `--count`.
    pub fn broadcast_event(&mut self, event: &crate::report::Event) {
        let line = format!("{event}\n");
        self.by_id
            .retain(|_, sub| sub.done || !sub.wants(event.kind()) || sub.deliver(&line));
    }

    /// Delivers a fresh report line to every `report`-subscribed
    /// connection, dropping any that fail.
    ///
    /// bspwm calls `put_status(SBSC_MASK_REPORT)` after most state
    /// changes; the executor instead reports back whether anything
    /// changed and leaves the call site to the caller (`docs/bsp-ipc.md`,
    /// IPC scope: exact per-call-site triggers were not replicated
    /// one by one).
    pub fn broadcast_report(&mut self, report: &crate::report::Report) {
        let line = report.to_string();
        self.by_id
            .retain(|_, sub| sub.done || !sub.wants_report() || sub.deliver(&line));
    }

    /// Writes every subscriber's queued lines as far as its socket takes them
    /// and drops the ones whose connection is dead. Call it now and then (the
    /// compositor does each event-loop turn while [`Subscribers::has_queued`]),
    /// so lines held back by a full socket buffer are delivered once the reader
    /// catches up, not only when the next event happens to arrive.
    pub fn flush_all(&mut self) {
        self.by_id.retain(|_, sub| sub.flush() && !sub.finished());
    }

    /// Whether any subscriber still has lines waiting for its socket.
    pub fn has_queued(&self) -> bool {
        self.by_id
            .values()
            .any(|sub| !sub.queued.is_empty() || sub.sink.waiting_for_reader())
    }

    /// Number of open subscribers.
    pub fn len(&self) -> usize {
        self.by_id.len()
    }

    /// Whether there are no open subscribers.
    pub fn is_empty(&self) -> bool {
        self.by_id.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::report::Event;
    use std::os::unix::net::UnixStream as ClientStream;

    fn temp_socket_path(name: &str) -> PathBuf {
        let mut p = std::env::temp_dir();
        p.push(format!("bsp-ipc-test-{name}-{}.sock", std::process::id()));
        p
    }
    #[test]
    fn a_second_listener_does_not_take_or_delete_a_live_socket() {
        let path = temp_socket_path("second");
        let first = Listener::bind(&path).unwrap();
        let err = Listener::bind(&path).err().unwrap();
        assert_eq!(err.kind(), io::ErrorKind::AddrInUse);
        assert!(UnixStream::connect(&path).is_ok(), "the first socket still answers");
        drop(first);
        assert!(!path.exists());
        // A stale file (nobody listening) is replaced.
        std::fs::write(&path, b"").unwrap();
        let again = Listener::bind(&path).unwrap();
        assert!(UnixStream::connect(&path).is_ok());
        drop(again);
    }


    #[test]
    fn listener_binds_with_owner_only_permissions() {
        let path = temp_socket_path("perms");
        let listener = Listener::bind(&path).unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        drop(listener);
        assert!(!path.exists());
    }

    #[test]
    fn accept_returns_none_with_no_pending_connection() {
        let path = temp_socket_path("no-pending");
        let listener = Listener::bind(&path).unwrap();
        assert!(listener.accept().unwrap().is_none());
    }

    #[test]
    fn accept_then_read_request_and_send_reply_round_trips() {
        let path = temp_socket_path("roundtrip");
        let listener = Listener::bind(&path).unwrap();
        let mut client = ClientStream::connect(&path).unwrap();
        client.write_all(b"node\0-f\0west\0").unwrap();

        // Give the kernel a moment to deliver; a non-blocking accept/read
        // loop like the real event loop would use.
        let mut conn = None;
        for _ in 0..1000 {
            if let Some(c) = listener.accept().unwrap() {
                conn = Some(c);
                break;
            }
        }
        let mut conn = conn.expect("connection was not accepted");

        let mut args = None;
        for _ in 0..1000 {
            if let Some(a) = conn.try_read_request().unwrap() {
                args = Some(a);
                break;
            }
        }
        assert_eq!(args.unwrap(), vec!["node", "-f", "west"]);

        conn.send_reply(Reply::Ok("done\n".to_string())).unwrap();
        drop(conn);

        let mut buf = Vec::new();
        client.read_to_end(&mut buf).unwrap();
        assert_eq!(buf, b"done\n");
    }

    #[test]
    fn fifo_names_follow_the_template_and_depend_on_the_random_bytes() {
        let a = fifo_path_in(Path::new("/run/user/1000"), [0, 1, 2, 3, 4, 5]);
        assert_eq!(a, Path::new("/run/user/1000/bspwm_fifo.abcdef"));
        let b = fifo_path_in(Path::new("/tmp"), [255; 6]);
        assert_eq!(b, Path::new("/tmp/bspwm_fifo.hhhhhh"));
        assert_ne!(a.file_name(), fifo_path_in(Path::new("/x"), [9; 6]).file_name());
    }

    #[test]
    fn a_keyboard_layout_subscriber_gets_the_current_one_and_then_the_changes() {
        use crate::report::EventKind;
        let layout = |index, name: &str| Event::KeyboardLayout { index, layout: name.into() };
        let wanted = || vec![SubscriberMask::Event(EventKind::KeyboardLayout)];
        let (conn, client) = connected_pair("kbd-layout");
        let mut subs = Subscribers::new();
        let id = subs.add(conn, wanted(), None, "Wreport\n");
        subs.send_event(id, &layout(0, "us"));
        subs.broadcast_event(&layout(1, "ru"));
        subs.broadcast_event(&Event::MonitorRemove { id: 1 });
        drop(subs);
        assert_eq!(io::read_to_string(client).unwrap(), "keyboard_layout 0 us\nkeyboard_layout 1 ru\n");
        // `-c 1`: the current layout is the one line.
        let (conn, client) = connected_pair("kbd-layout-count");
        let mut subs = Subscribers::new();
        let id = subs.add(conn, wanted(), Some(1), "Wreport\n");
        subs.send_event(id, &layout(0, "us(dvorak)"));
        assert!(subs.is_empty());
        assert_eq!(io::read_to_string(client).unwrap(), "keyboard_layout 0 us(dvorak)\n");
    }

    /// A reader that does not wait for a writer (a plain `open` would).
    fn open_reader(path: &Path) -> fs::File {
        use rustix::fs::{open, Mode, OFlags};
        fs::File::from(open(path, OFlags::RDONLY | OFlags::NONBLOCK, Mode::empty()).unwrap())
    }

    fn temp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("bsp-ipc-fifo-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn a_fifo_is_private_and_removed_on_drop() {
        let dir = temp_dir("mode");
        let fifo = FifoSink::create_in(&dir).unwrap();
        let path = fifo.path().to_path_buf();
        let meta = fs::symlink_metadata(&path).unwrap();
        assert!(std::os::unix::fs::FileTypeExt::is_fifo(&meta.file_type()));
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        drop(fifo);
        assert!(!path.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_fifo_does_not_block_before_a_reader_and_then_delivers_in_order() {
        let dir = temp_dir("deliver");
        let fifo = FifoSink::create_in(&dir).unwrap();
        let path = fifo.path().to_path_buf();
        let mut subs = Subscribers::new();
        subs.add_fifo(fifo, vec![SubscriberMask::Node], None, "");
        let ev = |node| Event::NodeAdd { monitor: 1, desktop: 1, ip_id: 0, node };
        // No reader yet: queued, nothing blocks, still subscribed.
        subs.broadcast_event(&ev(1));
        assert_eq!(subs.len(), 1);
        assert!(subs.has_queued());
        let mut reader = open_reader(&path);
        subs.flush_all();
        subs.broadcast_event(&ev(2));
        assert!(!subs.has_queued());
        let mut buf = [0u8; 512];
        let n = reader.read(&mut buf).unwrap();
        let text = String::from_utf8_lossy(&buf[..n]).into_owned();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "{text:?}");
        assert!(lines[0].ends_with(" 1") || lines[0].contains('1'));
        // The reader goes away: the next delivery drops the subscriber and the file.
        drop(reader);
        subs.broadcast_event(&ev(3));
        assert_eq!(subs.len(), 0);
        assert!(!path.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_fifo_with_nothing_queued_is_opened_once_a_reader_appears() {
        let dir = temp_dir("idle");
        let fifo = FifoSink::create_in(&dir).unwrap();
        let path = fifo.path().to_path_buf();
        let mut subs = Subscribers::new();
        subs.add_fifo(fifo, vec![SubscriberMask::Node], None, "");
        // Nothing queued, no reader: still waiting, so the caller keeps flushing.
        subs.flush_all();
        assert_eq!(subs.len(), 1);
        assert!(subs.has_queued(), "waiting for a reader counts as work to do");
        // A reader appears (non-blocking here; a blocking open would wait for
        // the write end): the next flush opens the write end with no event.
        let _reader = open_reader(&path);
        subs.flush_all();
        assert_eq!(subs.len(), 1);
        assert!(!subs.has_queued(), "the write end is open");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_fifo_count_still_delivers_what_was_queued_before_a_reader_came() {
        let dir = temp_dir("count");
        let fifo = FifoSink::create_in(&dir).unwrap();
        let path = fifo.path().to_path_buf();
        let mut subs = Subscribers::new();
        subs.add_fifo(fifo, vec![], Some(1), "Wreport\n");
        assert_eq!(subs.len(), 1, "kept until the line is written");
        let mut reader = open_reader(&path);
        subs.flush_all();
        assert_eq!(subs.len(), 0);
        assert!(!path.exists());
        let mut text = String::new();
        reader.read_to_string(&mut text).unwrap();
        assert_eq!(text, "Wreport\n");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_stalled_fifo_reader_gets_dropped_instead_of_growing_memory() {
        let dir = temp_dir("stall");
        let fifo = FifoSink::create_in(&dir).unwrap();
        let path = fifo.path().to_path_buf();
        let mut subs = Subscribers::new();
        subs.add_fifo(fifo, vec![SubscriberMask::All], None, "");
        let _reader = open_reader(&path);
        let ev = Event::NodeAdd { monitor: 1, desktop: 1, ip_id: 0, node: 1 };
        for _ in 0..200_000 {
            subs.broadcast_event(&ev);
            if subs.is_empty() {
                break;
            }
        }
        assert!(subs.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    fn connected_pair(name: &str) -> (Connection, ClientStream) {
        let path = temp_socket_path(name);
        let listener = Listener::bind(&path).unwrap();
        let client = ClientStream::connect(&path).unwrap();
        let mut conn = None;
        for _ in 0..1000 {
            if let Some(c) = listener.accept().unwrap() {
                conn = Some(c);
                break;
            }
        }
        (conn.unwrap(), client)
    }

    #[test]
    fn subscriber_with_empty_masks_gets_report_only() {
        let (conn, mut client) = connected_pair("report-only");
        let mut subs = Subscribers::new();
        subs.add(conn, vec![], None, "Wreport1\n");
        assert_eq!(subs.len(), 1);

        subs.broadcast_event(&Event::NodeAdd {
            monitor: 1,
            desktop: 1,
            ip_id: 0,
            node: 1,
        });
        subs.broadcast_report(&crate::report::Report {
            prefix: String::new(),
            monitors: vec![],
        });

        let mut buf = [0u8; 256];
        let n = client.read(&mut buf).unwrap();
        // Only the initial report and the broadcast_report call reached
        // the client — the node_add event did not, since an empty mask
        // list means report-only.
        assert_eq!(&buf[..n], b"Wreport1\n\n");
    }

    #[test]
    fn subscriber_with_node_mask_gets_node_events_not_desktop() {
        let (conn, mut client) = connected_pair("node-mask");
        let mut subs = Subscribers::new();
        subs.add(conn, vec![SubscriberMask::Node], None, "");

        subs.broadcast_event(&Event::DesktopFocus {
            monitor: 1,
            desktop: 1,
        });
        subs.broadcast_event(&Event::NodeFocus {
            monitor: 1,
            desktop: 1,
            node: 1,
        });

        let mut buf = [0u8; 256];
        let n = client.read(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"node_focus 0x00000001 0x00000001 0x00000001\n");
    }

    #[test]
    fn subscriber_count_expires_after_n_deliveries() {
        let (conn, mut client) = connected_pair("count");
        let mut subs = Subscribers::new();
        // A mask that does not include `report` (`Event(MonitorFocus)`,
        // not `All`): the initial subscribe-time report bspwm always
        // sends to a `report`-covering subscriber (`src/subscribe.c`
        // `add_subscriber()`) would otherwise consume this `--count 1`
        // budget by itself before the event under test ever fires — which
        // is exactly what `wants_report_subscriber_counts_the_initial_report`
        // below checks.
        subs.add(
            conn,
            vec![SubscriberMask::Event(EventKind::MonitorFocus)],
            Some(1),
            "",
        );

        subs.broadcast_event(&Event::MonitorFocus { id: 1 });
        assert_eq!(subs.len(), 0);

        let mut buf = [0u8; 256];
        let n = client.read(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"monitor_focus 0x00000001\n");
    }

    #[test]
    fn wants_report_subscriber_counts_the_initial_report() {
        // bspwm: `src/subscribe.c` `add_subscriber()` sends the initial
        // report unconditionally for a `report`-covering subscriber and
        // counts it against `--count`; with `count == 1` that alone
        // exhausts the budget, so the subscriber never sees a later event.
        let (conn, mut client) = connected_pair("count-report");
        let mut subs = Subscribers::new();
        subs.add(conn, vec![SubscriberMask::All], Some(1), "Winitial\n");
        assert_eq!(subs.len(), 0);

        let mut buf = [0u8; 256];
        let n = client.read(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"Winitial\n");
    }

    #[test]
    fn subscriber_dropped_when_client_disconnects() {
        let (conn, client) = connected_pair("disconnect");
        drop(client);
        let mut subs = Subscribers::new();
        subs.add(conn, vec![SubscriberMask::All], None, "");
        subs.broadcast_event(&Event::MonitorFocus { id: 1 });
        assert_eq!(subs.len(), 0);
    }

    #[test]
    fn a_slow_subscriber_is_kept_and_gets_every_line_in_order() {
        // The socket buffer fills long before 20000 lines are out; the old
        // `write_all` on a non-blocking socket failed there and dropped the
        // subscriber.
        let (server, mut client) = UnixStream::pair().unwrap();
        server.set_nonblocking(true).unwrap();
        let mut subs = Subscribers::new();
        subs.add(Connection::new(server), vec![SubscriberMask::All], None, "W\n");
        let lines: Vec<String> = (0..20_000).map(|i| format!("node_focus 0x{i:08X} x\n")).collect();
        for (sent, line) in lines.iter().enumerate() {
            subs.by_id.values_mut().for_each(|s| {
                assert!(s.deliver(line), "dropped after {sent} lines");
            });
        }
        assert_eq!(subs.len(), 1);
        // Now the reader catches up; a few more deliveries flush the queue.
        client.set_nonblocking(true).unwrap();
        let mut got = Vec::new();
        let mut buf = [0u8; 65536];
        for _ in 0..10_000 {
            match client.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => got.extend_from_slice(&buf[..n]),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    subs.by_id.values_mut().for_each(|s| {
                        s.flush();
                    });
                    if subs.by_id.values().all(|s| s.queued.is_empty()) {
                        break;
                    }
                }
                Err(e) => panic!("{e}"),
            }
        }
        while let Ok(n) = client.read(&mut buf) {
            if n == 0 {
                break;
            }
            got.extend_from_slice(&buf[..n]);
        }
        let expected: String = std::iter::once("W\n".to_string()).chain(lines).collect();
        assert_eq!(String::from_utf8(got).unwrap(), expected);
    }

    #[test]
    fn a_subscriber_that_never_reads_is_dropped_past_the_queue_limit() {
        let (server, _client) = UnixStream::pair().unwrap();
        server.set_nonblocking(true).unwrap();
        let mut subs = Subscribers::new();
        subs.add(Connection::new(server), vec![SubscriberMask::All], None, "W\n");
        let line = "x".repeat(1000) + "\n";
        let mut alive = true;
        for _ in 0..3000 {
            alive = subs.by_id.values_mut().all(|s| s.deliver(&line));
            if !alive {
                break;
            }
        }
        assert!(!alive, "more than {MAX_QUEUED_BYTES} unread bytes must end the subscription");
    }

    #[test]
    fn queued_lines_are_delivered_by_flush_all_without_another_event() {
        let (server, mut client) = UnixStream::pair().unwrap();
        server.set_nonblocking(true).unwrap();
        let mut subs = Subscribers::new();
        subs.add(Connection::new(server), vec![SubscriberMask::All], None, "W\n");
        let line = "y".repeat(999) + "\n";
        // Fill the socket buffer and beyond; the reader has not read a byte.
        for _ in 0..600 {
            subs.by_id.values_mut().for_each(|s| {
                s.deliver(&line);
            });
        }
        assert!(subs.has_queued(), "the socket buffer cannot hold 600 kB");
        client.set_nonblocking(true).unwrap();
        let mut got = 0usize;
        let mut buf = [0u8; 65536];
        for _ in 0..1000 {
            match client.read(&mut buf) {
                Ok(n) => got += n,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) => panic!("{e}"),
            }
            subs.flush_all();
            if !subs.has_queued() {
                break;
            }
        }
        while let Ok(n) = client.read(&mut buf) {
            if n == 0 {
                break;
            }
            got += n;
        }
        assert!(!subs.has_queued());
        assert_eq!(subs.len(), 1);
        assert_eq!(got, 2 + 600 * 1000);
    }

    #[test]
    fn a_reply_larger_than_the_socket_buffer_is_sent_in_pieces_and_never_blocks() {
        let (server, mut client) = UnixStream::pair().unwrap();
        server.set_nonblocking(true).unwrap();
        let mut conn = Connection::new(server);
        let big = "z".repeat(1 << 20);
        conn.send_reply(Reply::Ok(big.clone())).unwrap();
        assert!(conn.has_queued(), "1 MiB does not fit the socket buffer");
        client.set_nonblocking(true).unwrap();
        let mut got = Vec::new();
        let mut buf = [0u8; 65536];
        for _ in 0..10_000 {
            match client.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => got.extend_from_slice(&buf[..n]),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) => panic!("{e}"),
            }
            if conn.flush().unwrap() && got.len() >= big.len() {
                break;
            }
        }
        while let Ok(n) = client.read(&mut buf) {
            if n == 0 {
                break;
            }
            got.extend_from_slice(&buf[..n]);
        }
        assert_eq!(got.len(), big.len());
        assert!(!conn.has_queued());
    }
}
