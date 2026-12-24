//! Wires `bsp-ipc`'s control socket into the compositor's calloop event
//! loop: binds the socket, accepts connections, and for each request runs
//! it through `bsp_ipc::exec::execute` (or handles `subscribe`/`quit`
//! directly, which `execute` does not), reconciling the Wayland-visible
//! state afterward via `crate::shell::sync_wayland_from_core` (deferred to the
//! end of the event-loop turn, `State::request_sync`).
//!
//! bspwm's socket handling (`src/bspwm.c` `main()`) is a plain `select()`
//! loop; this is the calloop equivalent, using `Generic` to drive
//! `bsp-ipc`'s own non-blocking `Listener`/`Connection` types
//! (`docs/bsp-ipc.md`) from inside Smithay's event loop.

use std::os::fd::{AsFd, AsRawFd, BorrowedFd, RawFd};

use smithay::reexports::calloop::generic::{FdWrapper, Generic};
use smithay::reexports::calloop::{Interest, Mode, PostAction};

use bsp_ipc::command::Command;
use bsp_ipc::exec::{self, ExecCtx};
use bsp_ipc::server::{Connection, Listener};
use bsp_ipc::wire::{self, Reply};

use crate::state::{Backend, State};

/// Binds the control socket and registers it with the event loop. Logs a
/// warning and leaves IPC disabled if the socket path cannot be resolved
/// (an environment with neither variable) and leaves IPC disabled; a socket that
/// cannot be bound or registered is a start-up failure (bspwm: `src/bspwm.c`
/// `main()` `err("Couldn't bind a name to the socket.\n")`).
pub fn init<Bd: Backend + 'static>(state: &mut State<Bd>) -> Result<(), crate::StartupFailed> {
    let Some(mut path) = wire::socket_path() else {
        tracing::warn!("no BSPWM_SOCKET/XDG_RUNTIME_DIR: control socket disabled");
        return Ok(());
    };
    let bound = match Listener::bind(&path) {
        // Another bspwm-rs answers there: on another VT, or the one this was
        // started in, whose children all have its `BSPWM_SOCKET`. Take a path
        // of our own instead of taking over (or, on exit, deleting) its
        // socket, which left the first session's `bspc` and hotkeys dead.
        Err(err) if err.kind() == std::io::ErrorKind::AddrInUse => {
            let display = std::env::var("WAYLAND_DISPLAY").unwrap_or_else(|_| std::process::id().to_string());
            let own = own_socket_path(&path, std::env::var_os("XDG_RUNTIME_DIR").as_deref(), &display);
            tracing::info!(taken = %path.display(), path = %own.display(), "another instance owns the control socket; using one of our own");
            path = own;
            Listener::bind(&path)
        }
        other => other,
    };
    let listener = match bound {
        Ok(l) => l,
        Err(err) => {
            tracing::error!(path = %path.display(), "failed to bind the control socket: {err}");
            return Err(crate::StartupFailed);
        }
    };
    tracing::info!(path = %listener.path().display(), "control socket listening");
    // Our children (`bspwmrc`, hotkey commands, terminals) find this instance.
    // SAFETY: process environment, set at startup before `bspwmrc` or any
    // hotkey command is spawned and before the X worker thread exists, like
    // `WAYLAND_DISPLAY` just before.
    unsafe {
        std::env::set_var(wire::SOCKET_ENV_VAR, listener.path());
    }

    // SAFETY: `FdWrapper::new()` requires the wrapped value's `AsRawFd`
    // impl to always return a valid fd for the wrapper's lifetime; a
    // `Listener`'s underlying `UnixListener` is only closed when the
    // `Listener` itself (and so this `FdWrapper`) is dropped.
    let wrapped = unsafe { FdWrapper::new(listener) };
    let source = Generic::new(wrapped, Interest::READ, Mode::Level);
    let registered = state.handle.insert_source(source, |_, metadata, state| {
        // SAFETY: the `Listener` inside is not dropped through this
        // reference — only read via `&Listener` methods.
        let listener = unsafe { metadata.get_mut() };
        accept_new_connections(state, listener);
        Ok(PostAction::Continue)
    });
    if let Err(err) = registered {
        tracing::error!("failed to register the control socket with the event loop: {err}");
        return Err(crate::StartupFailed);
    }
    Ok(())
}

/// The control socket of an instance that finds `taken` in use:
/// `bspwm-rs-DISPLAY-socket` in the runtime directory, or without one next to
/// `taken`.
fn own_socket_path(taken: &std::path::Path, runtime_dir: Option<&std::ffi::OsStr>, display: &str) -> std::path::PathBuf {
    let name = format!("bspwm-rs-{display}-socket");
    match runtime_dir.filter(|dir| !dir.is_empty()) {
        Some(dir) => std::path::Path::new(dir).join(name),
        None => taken.with_file_name(name),
    }
}

fn accept_new_connections<Bd: Backend + 'static>(state: &mut State<Bd>, listener: &mut FdWrapper<Listener>) {
    loop {
        match listener.accept() {
            Ok(Some(connection)) => register_connection(state, connection),
            Ok(None) => break,
            Err(err) => {
                tracing::warn!("failed to accept a control socket connection: {err}");
                break;
            }
        }
    }
}

/// Holds an accepted connection until it is either replied to (a normal
/// command) or handed to `Subscribers` (a `subscribe` request), at which
/// point [`ConnSlot::conn`] is emptied and the calloop source removed.
/// Wraps a [`Connection`] instead of using calloop's own `FdWrapper`
/// because `FdWrapper<T>` requires `T: AsRawFd`, and `Option<Connection>`
/// cannot implement it here (`AsRawFd` and `Option` are both foreign to
/// this crate) — this local type can implement [`AsFd`] directly instead,
/// backed by the fd captured at construction time so it stays valid to
/// query even after `conn` is taken (this source is always removed from
/// the event loop, via [`PostAction::Remove`], in the same step that
/// empties it, so the cached fd is never queried once stale).
struct ConnSlot {
    conn: Option<Connection>,
    fd: RawFd,
}

impl ConnSlot {
    fn new(conn: Connection) -> Self {
        let fd = conn.as_raw_fd();
        Self {
            conn: Some(conn),
            fd,
        }
    }
}

impl AsFd for ConnSlot {
    fn as_fd(&self) -> BorrowedFd<'_> {
        // SAFETY: `self.fd` is `self.conn`'s file descriptor for as long
        // as `self.conn` is `Some`, which covers every point this is
        // called from calloop (see this type's doc comment).
        unsafe { BorrowedFd::borrow_raw(self.fd) }
    }
}

fn register_connection<Bd: Backend + 'static>(state: &mut State<Bd>, connection: Connection) {
    let source = Generic::new(ConnSlot::new(connection), Interest::READ, Mode::Level);
    let result = state.handle.insert_source(source, |_, metadata, state| {
        // SAFETY: `on_readable` only ever empties `conn` via `Option::take`
        // (transferring ownership out, not dropping it here) before
        // returning `PostAction::Remove`, which is `register_connection`'s
        // caller's cue that this source's own drop is next and safe.
        let slot = unsafe { metadata.get_mut() };
        Ok(on_readable(state, slot))
    });
    if let Err(err) = result {
        tracing::warn!("failed to register a control socket connection: {err}");
    }
}

fn on_readable<Bd: Backend + 'static>(state: &mut State<Bd>, slot: &mut ConnSlot) -> PostAction {
    let Some(connection) = slot.conn.as_mut() else {
        return PostAction::Remove;
    };
    let args = match connection.try_read_request() {
        Ok(Some(args)) => args,
        Ok(None) => return PostAction::Continue,
        Err(_) => return PostAction::Remove,
    };

    let command = match bsp_ipc::command::parse(&args) {
        Ok(c) => c,
        Err(e) => {
            reply_and_close(state, slot, Reply::Fail(e.message));
            return PostAction::Remove;
        }
    };

    match command {
        Command::Quit(status) => {
            crate::state::EXIT_STATUS.store(status.unwrap_or(0), std::sync::atomic::Ordering::Relaxed);
            state.running = false;
            reply_and_close(state, slot, Reply::Ok(String::new()));
            PostAction::Remove
        }
        Command::Subscribe { fifo: true, count, masks } => {
            // bspwm: `cmd_subscribe()` with `-f`: a FIFO is made, its path is
            // the reply, the client connection is closed, and the events go
            // to the FIFO (opened without blocking, once a reader appears).
            match bsp_ipc::server::FifoSink::create() {
                Ok(sink) => {
                    let path = format!("{}\n", sink.path().display());
                    let report = build_report_line(state);
                    let layout = wants_layout(&masks);
                    let id = state.subscribers.add_fifo(sink, masks, count, &report);
                    if layout {
                        send_keyboard_layout(state, id);
                    }
                    reply_and_close(state, slot, Reply::Ok(path));
                    flush_ipc(state); // arms the retry timer while no reader has opened it
                }
                Err(err) => {
                    tracing::warn!("subscribe --fifo: {err}");
                    reply_and_close(state, slot, Reply::Fail("subscribe --fifo: Can't create FIFO.\n".to_string()));
                }
            }
            PostAction::Remove
        }
        Command::Subscribe { count, masks, .. } => {
            let Some(connection) = slot.conn.take() else {
                return PostAction::Remove;
            };
            let report = build_report_line(state);
            let layout = wants_layout(&masks);
            let id = state.subscribers.add(connection, masks, count, &report);
            if layout {
                send_keyboard_layout(state, id);
            }
            PostAction::Remove
        }
        other => {
            let reply = try_hotkeys_inline_bspc(state, &other)
                .or_else(|| crate::pointer_action::try_config(state, &other))
                .or_else(|| crate::xwayland::try_config(state, &other))
                .unwrap_or_else(|| execute_and_broadcast(state, &other));
            reply_and_close(state, slot, reply);
            PostAction::Remove
        }
    }
}

/// `bspc config hotkeys_inline_bspc` (`docs/bsp-hotkeys.md`'s "Binding
/// execution" off switch): a compositor-only setting
/// (`crate::state::State::hotkeys_inline_bspc`'s doc comment explains
/// why it isn't part of `bsp_core::wm::Wm::settings`), so `bsp_ipc::exec`
/// has never heard of it and would otherwise reply with its "Unknown
/// setting" fallback. Intercepted here, before a command would otherwise
/// reach `execute_and_broadcast`, and reused as-is by
/// `crate::hotkeys::run_inline` so a hotkey bound to this exact command
/// behaves identically to the socket path (the same "Binding execution"
/// equivalence requirement [`execute_and_broadcast`] documents).
///
/// `Some` when `command` was this setting (handled, whether get or set);
/// `None` for anything else, meaning the caller should fall through to
/// its usual handling.
pub(crate) fn try_hotkeys_inline_bspc<Bd: Backend + 'static>(state: &mut State<Bd>, command: &Command) -> Option<Reply> {
    let Command::Config(c) = command else {
        return None;
    };
    if c.name != "hotkeys_inline_bspc" {
        return None;
    }
    Some(match &c.value {
        None => Reply::Ok(format!("{}\n", bool_str(state.hotkeys_inline_bspc))),
        Some(value) => match bsp_ipc::value::parse_bool(value) {
            Some(b) => {
                state.hotkeys_inline_bspc = b;
                Reply::Ok(String::new())
            }
            None => Reply::Fail(format!(
                "config: hotkeys_inline_bspc: Invalid value: '{value}'.\n"
            )),
        },
    })
}

fn bool_str(b: bool) -> String {
    (if b { "true" } else { "false" }).to_string()
}

/// Runs any `Command` but `Subscribe`/`Quit` (the caller handles those)
/// through `bsp_ipc::exec::execute`, reconciles the Wayland-visible
/// state, and broadcasts the resulting events/report to every
/// `subscribe`d connection — every side effect a socket request has,
/// factored out so `crate::hotkeys`' in-process `bspc` dispatch path
/// gets exactly the same behavior (`docs/bsp-hotkeys.md`'s "Binding
/// execution" equivalence requirement).
///
/// `bspc wm -r` (`WmAction::Restart`) is also handled here rather than
/// in `bsp_ipc::exec`: `exec_wm` already produces the right `Reply` for
/// it (`Reply::Ok`, no `Event`s), but a restart is a compositor-only
/// side effect `bsp-ipc` has no way to perform itself. `docs/design.md`
/// Compatibility: restarting a Wayland compositor kills every client,
/// so unlike bspwm's own `wm -r` (which re-execs the whole process),
/// this is a live reload — re-running `bspwmrc` and re-reading sxhkdrc
/// (`crate::bspwmrc::run`, `crate::hotkeys::reload`, the same as
/// `SIGUSR1` does for the latter) — without disturbing any mapped
/// client or `bsp-core` state.
///
/// `bspc wm --spawn`/`--respawn` (`WmAction::Spawn`/`Respawn`) are handled
/// the same way, for the same reason: `exec_wm` cannot fork a process
/// itself, so `crate::spawn::supervised` does it here instead, once
/// `exec_wm` has confirmed the command otherwise succeeded.
pub(crate) fn execute_and_broadcast<Bd: Backend + 'static>(state: &mut State<Bd>, command: &Command) -> Reply {
    let focus_before = crate::input::focus_key(state);
    // What `pointed` refers to for this command.
    let location = state.pointer.current_location();
    state.adapter.pointer = (Some((location.x as i32, location.y as i32)), crate::input::window_under(state, location));
    let (mut reply, mut events) = {
        let mut ctx = ExecCtx {
            wm: &mut state.wm,
            registry: &mut state.registry,
            adapter: &mut state.adapter,
        };
        exec::execute(&mut ctx, command)
    };
    apply_pending_kills(state);
    // `bspc output`/`bspc input` only validate and queue (`crate::hardware`);
    // the real change happens here, where `Output`s and the backend live.
    if let Err(msg) = apply_hardware_changes(state, &mut events) {
        if matches!(reply, Reply::Ok(_)) {
            reply = Reply::Fail(msg);
        }
    }
    // A command that only reads (`query`, `config KEY`) changed nothing: no
    // reconcile, no report, no redraw. Status bars poll `query` often.
    if command.is_read_only() && events.is_empty() {
        return reply;
    }
    // The windows follow the tree, and the pointer the focus, in the one sync
    // at the end of this event-loop turn (or before the next input event), so
    // a burst of commands in one turn reconciles once.
    state.request_warp(focus_before);
    crate::cursor_hide::settings_changed(state);
    for event in &events {
        state.subscribers.broadcast_event(event);
    }
    let report = build_report(state);
    state.subscribers.broadcast_report(&report);
    state.backend_data.queue_redraw();

    if matches!(reply, Reply::Ok(_)) {
        if requests_restart(command) {
            crate::bspwmrc::run();
            crate::hotkeys::reload(state);
        }
        for (spec, force) in requested_spawns(command) {
            if let Err(msg) = crate::spawn::supervised(state, spec.name.as_deref(), &spec.argv, force) {
                reply = Reply::Fail(msg);
            }
        }
    }

    reply
}

/// Sends `events` to every `subscribe`d connection, then a fresh report line
/// (bspwm puts a report after every change that alters what a bar shows).
/// Does nothing for an empty list.
pub(crate) fn broadcast_events<Bd: Backend + 'static>(state: &mut State<Bd>, events: &[bsp_ipc::report::Event]) {
    if events.is_empty() {
        return;
    }
    for event in events {
        state.subscribers.broadcast_event(event);
    }
    let report = build_report(state);
    state.subscribers.broadcast_report(&report);
}

/// Whether `keyboard_layout` was asked for by name. Such a subscriber gets the
/// current layout at once, as a `report` one gets a report line; `all` does not,
/// so its first line stays bspwm's.
fn wants_layout(masks: &[bsp_ipc::command::SubscriberMask]) -> bool {
    use bsp_ipc::{command::SubscriberMask, report::EventKind};
    masks.contains(&SubscriberMask::Event(EventKind::KeyboardLayout))
}

/// The active layout of the seat's own keyboard, not of a virtual one that is
/// typing. `None` without a seat keyboard.
fn active_layout<Bd: Backend + 'static>(state: &State<Bd>) -> Option<u32> {
    crate::virtual_keyboard::seat_modifiers(state).map(|mods| mods.serialized.layout_effective)
}

fn layout_event<Bd: Backend + 'static>(state: &State<Bd>, index: u32) -> bsp_ipc::report::Event {
    let default_layout = std::env::var("XKB_DEFAULT_LAYOUT").unwrap_or_default();
    let layout = state.adapter.hw.input.xkb.layout_label(&default_layout, index);
    bsp_ipc::report::Event::KeyboardLayout { index, layout }
}

fn send_keyboard_layout<Bd: Backend + 'static>(state: &mut State<Bd>, id: u64) {
    if let Some(index) = active_layout(state) {
        let event = layout_event(state, index);
        state.subscribers.send_event(id, &event);
    }
}

/// Tells `keyboard_layout` subscribers about a change since the last call.
/// Called every event-loop turn, so whatever changed the layout (an XKB `grp:`
/// option, `bspc input keyboard --layout`) is noticed.
pub(crate) fn report_keyboard_layout<Bd: Backend + 'static>(state: &mut State<Bd>) {
    let active = active_layout(state);
    if active == state.reported_layout {
        return;
    }
    state.reported_layout = active;
    if let Some(index) = active {
        let event = layout_event(state, index);
        state.subscribers.broadcast_event(&event);
    }
}

/// Runs one of `bsp_ipc::exec`'s bspwm-shaped operations (`focus_node`,
/// `activate_node`, `transfer_node` ...) on the live state, so a focus, map or
/// unmap the compositor itself causes changes the tree exactly as the matching
/// `bspc` command would, and reports what bspwm reports.
pub(crate) fn with_ops<Bd: Backend + 'static, R>(
    state: &mut State<Bd>,
    f: impl FnOnce(&mut ExecCtx<crate::adapter::WindowAdapter>, &mut Vec<bsp_ipc::report::Event>) -> R,
) -> R {
    state.wm.sync_history();
    let layouts = bsp_ipc::exec::layout_snapshot(&state.wm);
    let mut events = Vec::new();
    let result = {
        let mut ctx = ExecCtx { wm: &mut state.wm, registry: &mut state.registry, adapter: &mut state.adapter };
        f(&mut ctx, &mut events)
    };
    state.wm.sync_history();
    state.registry.sync_with(&state.wm);
    bsp_ipc::exec::push_layout_changes(&state.wm, &layouts, &mut events);
    bsp_ipc::exec::push_geometry_changes(&mut state.wm, &state.registry, &mut events);
    broadcast_events(state, &events);
    // The operation may have raised a window (focus, state, layer): the
    // stacking is applied by the one sync at the end of the event-loop turn.
    state.request_sync();
    result
}

/// Kills the clients of the windows `bspc node -k` queued.
///
/// bspwm: `xcb_kill_client()`. An X11 window's client is killed through the X
/// server (never the whole Xwayland, which every X11 client shares). A Wayland
/// window's client is disconnected, which destroys all its windows, so a client
/// with several toplevels loses them all, as an X11 client would. The nodes
/// leave the tree when the surfaces are destroyed (`shell::unmap_window`).
fn apply_pending_kills<Bd: Backend + 'static>(state: &mut State<Bd>) {
    use smithay::reexports::wayland_server::backend::DisconnectReason;
    use smithay::reexports::wayland_server::Resource;
    use smithay::wayland::seat::WaylandFocus;
    for window in std::mem::take(&mut state.adapter.pending_kills) {
        if let Some(x11) = window.x11_surface() {
            tracing::debug!(window = x11.window_id(), display = ?state.xwayland.display, "killing an X11 client");
            if !crate::xwayland::kill_client(state, x11.window_id()) {
                let _ = x11.close();
            }
        } else if let Some(client) = window.wl_surface().and_then(|s| s.client()) {
            tracing::debug!("killing a Wayland client");
            state.display_handle.backend_handle().kill_client(client.id(), DisconnectReason::ConnectionClosed);
        }
    }
}

/// Applies the output/input changes `crate::hardware::HwModel` queued
/// while `bsp_ipc::exec` ran: mode/scale/position on the Smithay
/// `Output` (and the backend, for a mode), then the matching `bsp-core`
/// monitor's rectangle via `exec::set_monitor_rectangle` (the same path
/// `bspc monitor -g` takes); input changes through `apply_input_changes`.
/// Returns the first failure's message
/// (later changes are still attempted).
/// The Wayland transform for `t`.
fn wl_transform(t: bsp_ipc::command::OutputTransform) -> smithay::utils::Transform {
    use bsp_ipc::command::OutputTransform as T;
    use smithay::utils::Transform;
    match t {
        T::Normal => Transform::Normal,
        T::Rotate90 => Transform::_90,
        T::Rotate180 => Transform::_180,
        T::Rotate270 => Transform::_270,
        T::Flipped => Transform::Flipped,
        T::Flipped90 => Transform::Flipped90,
        T::Flipped180 => Transform::Flipped180,
        T::Flipped270 => Transform::Flipped270,
    }
}

fn apply_hardware_changes<Bd: Backend + 'static>(
    state: &mut State<Bd>,
    events: &mut Vec<bsp_ipc::report::Event>,
) -> Result<(), String> {
    use bsp_ipc::command::OutputAction;
    use smithay::output::Scale;

    let mut outputs: std::collections::VecDeque<_> = std::mem::take(&mut state.adapter.hw.pending_outputs).into();
    let mut first_error: Option<String> = None;

    while let Some((name, action)) = outputs.pop_front() {
        // Virtual outputs come and go here; nothing else applies to a name that
        // does not exist yet.
        match &action {
            OutputAction::CreateHeadless(mode) => {
                crate::headless::create(state, *mode, events);
                continue;
            }
            OutputAction::Remove => {
                if let Err(msg) = crate::headless::remove(state, &name, events) {
                    first_error.get_or_insert(msg);
                }
                continue;
            }
            OutputAction::SetEnabled(on) => {
                // Turning it on or off reports its own events: what came before
                // goes out first.
                let before = std::mem::take(events);
                if !before.is_empty() {
                    broadcast_events(state, &before);
                }
                let done = if *on { crate::lifecycle::turn_on(state, &name) } else { crate::lifecycle::turn_off(state, &name) };
                if let Err(msg) = done {
                    first_error.get_or_insert(msg);
                }
                // The settings an output comes back with go before the rest.
                for change in std::mem::take(&mut state.adapter.hw.pending_outputs).into_iter().rev() {
                    outputs.push_front(change);
                }
                continue;
            }
            _ => {}
        }
        let Some(output) = state.space.outputs().find(|o| o.name() == name).cloned() else {
            continue;
        };
        match action {
            // A virtual output has no hardware to program: the mode is the state.
            OutputAction::SetMode(mode) if crate::headless::is_headless(&output) => {
                let wl_mode = smithay::output::Mode { size: (mode.width, mode.height).into(), refresh: mode.refresh_mhz };
                output.add_mode(wl_mode);
                output.set_preferred(wl_mode);
                output.change_current_state(Some(wl_mode), None, None, None);
            }
            OutputAction::CreateHeadless(_) | OutputAction::Remove | OutputAction::SetEnabled(_) => {}
            OutputAction::SetMode(mode) => match state.backend_data.set_output_mode(&output, mode) {
                Ok(wl_mode) => output.change_current_state(Some(wl_mode), None, None, None),
                Err(msg) => {
                    // The model already took the requested mode: put back the
                    // one still in use, or it is reported as current.
                    if let (Some(current), Some(hw)) = (output.current_mode(), state.adapter.hw.outputs.iter_mut().find(|o| o.name == name)) {
                        hw.mode = bsp_ipc::command::OutputMode { width: current.size.w, height: current.size.h, refresh_mhz: current.refresh };
                    }
                    first_error.get_or_insert(msg);
                    continue;
                }
            },
            OutputAction::SetScale(scale) => {
                output.change_current_state(None, None, Some(Scale::Fractional(scale)), None)
            }
            OutputAction::SetPosition(x, y) => {
                output.change_current_state(None, None, None, Some((x, y).into()));
                state.space.map_output(&output, (x, y));
            }
            OutputAction::SetTransform(transform) => {
                output.change_current_state(None, Some(wl_transform(transform)), None, None);
                // The frame is drawn rotated from now on: everything is stale.
                state.backend_data.reset_buffers(&output);
                state.backend_data.queue_redraw();
            }
            OutputAction::SetVrr(on) => {
                // The geometry is unchanged: nothing below applies.
                let (now, result) = state.backend_data.set_output_vrr(&output, on);
                // The model took the request; it gets what the backend really has.
                if let Some(hw) = state.adapter.hw.outputs.iter_mut().find(|o| o.name == name) {
                    hw.vrr = now;
                }
                match result {
                    Ok(()) => state.backend_data.queue_redraw(),
                    Err(msg) => {
                        first_error.get_or_insert(msg);
                    }
                }
                continue;
            }
        }
        // Mode and scale change the output's logical size; a moved output
        // also changed its origin: re-map at the (possibly new) position
        // so the space's cached geometry follows, then mirror it into
        // `bsp-core`.
        let position = output.current_location();
        state.space.map_output(&output, position);
        let Some(geo) = state.space.output_geometry(&output) else {
            continue;
        };
        if let Some(monitor) = state.wm.monitors.iter().position(|m| m.name == name) {
            let mut ctx = ExecCtx {
                wm: &mut state.wm,
                registry: &mut state.registry,
                adapter: &mut state.adapter,
            };
            exec::set_monitor_rectangle(
                &mut ctx,
                monitor,
                bsp_core::geometry::Rect::new(geo.loc.x, geo.loc.y, geo.size.w, geo.size.h),
                events,
            );
        }
        // Panels are laid out against the output's size: re-arrange them
        // and refresh the monitor's struts for the new geometry.
        state.rearrange_layers(&output);
    }

    if let Err(msg) = apply_input_changes(state) {
        first_error.get_or_insert(msg);
    }

    first_error.map_or(Ok(()), Err)
}

/// Applies the input changes `crate::input_config::InputModel` queued:
/// repeat through `KeyboardHandle::change_repeat_info`, the keymap
/// through [`apply_keymap`], libinput options through [`apply_setting`]
/// (which re-reads each device's real values). A keymap that does not
/// compile leaves the old one in place and puts back the old names; an
/// option every device refused puts back the option's previous stored
/// value (if it is still the one stored), and its fallbacks are not
/// applied; once some device took it, each device that cannot gets its
/// fallback value, a refusal of which is only logged. Returns the first
/// failure (later changes are still attempted, and those applied stay).
fn apply_input_changes<Bd: Backend + 'static>(state: &mut State<Bd>) -> Result<(), String> {
    use crate::input_config::Pending;

    let pending = std::mem::take(&mut state.adapter.hw.input.pending);
    let mut first_error: Option<String> = None;
    for change in pending {
        match change {
            Pending::Repeat { rate, delay } => {
                if let Some(keyboard) = state.seat.get_keyboard() {
                    keyboard.change_repeat_info(rate, delay);
                }
            }
            Pending::Keymap { previous } => {
                if let Err(msg) = apply_keymap(state) {
                    state.adapter.hw.input.xkb = previous;
                    first_error.get_or_insert(msg);
                }
            }
            Pending::Layout(switch) => {
                if let Err(msg) = switch_layout(state, switch) {
                    first_error.get_or_insert(msg);
                }
            }
            Pending::Setting { target, option, previous, keys, skipped, fallbacks } => {
                for why in &skipped {
                    tracing::warn!("{why}");
                }
                match apply_setting(state, &target, &option, &keys) {
                    Ok(()) => {
                        for (key, value) in &fallbacks {
                            // Refusals are logged by `apply_setting`.
                            let _ = apply_setting(state, &target, value, std::slice::from_ref(key));
                        }
                    }
                    Err(msg) => {
                        // No device took it: none changed, so only the stored
                        // value has to go back.
                        state.adapter.hw.input.restore(&target, &option, previous);
                        first_error.get_or_insert(msg);
                    }
                }
            }
        }
    }
    first_error.map_or(Ok(()), Err)
}

/// Rebuilds the seat keymap from the stored xkb names
/// (`KeyboardHandle::set_xkb_config`), keeping the layout that was active
/// when it is still in the new keymap. The fresh xkb state Smithay builds
/// has every lock off (NumLock, CapsLock), and they stay off. With no seat keyboard (the startup keymap did not compile) one is
/// created from these names, with the stored repeat, and set up as at
/// startup. `Err` (the old keymap stays) when the names do not compile.
/// An input method holding a keyboard grab gets the new keymap from Smithay
/// with the next key.
fn apply_keymap<Bd: Backend + 'static>(state: &mut State<Bd>) -> Result<(), String> {
    use smithay::input::keyboard::{Layout, XkbConfig};
    let names = state.adapter.hw.input.xkb.clone();
    let default_layout = std::env::var("XKB_DEFAULT_LAYOUT").unwrap_or_default();
    let layout = names.layout_to_build(&default_layout);
    let config = XkbConfig {
        rules: &names.rules,
        model: &names.model,
        layout,
        variant: &names.variant,
        // `Some` even when empty: an emptied option list means none,
        // not `XKB_DEFAULT_OPTIONS` again.
        options: Some(names.options.clone()),
    };
    let failed = |err: &dyn std::fmt::Display, outcome: &str| {
        format!(
            "input: no keymap for layout '{}' variant '{}' options '{}' model '{}' rules '{}' ({err}); {outcome}.\n",
            layout, names.variant, names.options, names.model, names.rules
        )
    };
    let Some(keyboard) = state.seat.get_keyboard() else {
        let (rate, delay) = state.adapter.hw.input.repeat;
        let keyboard = state
            .seat
            .add_keyboard(config, delay, rate)
            .map_err(|err| failed(&err, "there is still no seat keyboard"))?;
        tracing::info!(?names, "seat keyboard created");
        // What startup does after `add_keyboard`: LEDs to the hardware,
        // `Hyper`/`Meta` in sxhkdrc resolved; the focus follows in the sync
        // this command requests.
        state.backend_data.update_led_state(keyboard.led_state());
        crate::hotkeys::keymap_changed(state);
        state.request_sync();
        return Ok(());
    };
    // The keymap being replaced is the seat's own, not one a virtual keyboard brought.
    crate::virtual_keyboard::restore_seat_keymap(state);
    let layout_before = keyboard.modifier_state().serialized.layout_effective;
    keyboard.set_xkb_config(state, config).map_err(|err| failed(&err, "the old one stays"))?;
    tracing::info!(?names, "keymap changed");
    let layouts = keyboard.with_xkb_state(state, |ctx| ctx.xkb().lock().map_or(0, |xkb| xkb.layouts().count()));
    if layout_before != 0 && usize::try_from(layout_before).is_ok_and(|l| l < layouts) {
        keyboard.with_xkb_state(state, |mut ctx| ctx.set_layout(Layout(layout_before)));
    }
    // The same number may name another layout now: report it again.
    state.reported_layout = None;
    // `Hyper`/`Meta` in sxhkdrc were resolved against the old keymap:
    // resolve the bindings as loaded again (the file is not re-read).
    crate::hotkeys::keymap_changed(state);
    Ok(())
}

/// `bspc input keyboard --active-layout`: makes another layout of the seat's
/// keymap the active one, as an XKB `grp:` key does; the focused client is told.
/// `Err` (nothing changed) for a number the keymap does not have.
fn switch_layout<Bd: Backend + 'static>(
    state: &mut State<Bd>,
    switch: bsp_ipc::command::LayoutSwitch,
) -> Result<(), String> {
    use bsp_ipc::command::LayoutSwitch;
    use smithay::input::keyboard::Layout;
    let Some(keyboard) = state.seat.get_keyboard() else {
        return Err("input: there is no seat keyboard.\n".to_string());
    };
    // The seat's own keymap, not one a virtual keyboard brought.
    crate::virtual_keyboard::restore_seat_keymap(state);
    keyboard.with_xkb_state(state, |mut ctx| match switch {
        LayoutSwitch::Next => {
            ctx.cycle_next_layout();
            Ok(())
        }
        LayoutSwitch::Prev => {
            ctx.cycle_prev_layout();
            Ok(())
        }
        LayoutSwitch::Index(index) => {
            let known = ctx.xkb().lock().is_ok_and(|xkb| xkb.layouts().any(|l| l == Layout(index)));
            if !known {
                return Err(format!("input: the keymap has no layout number {index}.\n"));
            }
            ctx.set_layout(Layout(index));
            Ok(())
        }
    })
}

/// Sets `option` on every device of `keys` through
/// `Backend::configure_input`, then re-reads each one's real values. A
/// device that refuses it is logged and skipped; `Err` only when `keys`
/// is not empty and every one refused (the message of the only device, or
/// a summary naming the first refusal).
fn apply_setting<Bd: Backend + 'static>(
    state: &mut State<Bd>,
    target: &crate::input_config::Target,
    option: &bsp_ipc::command::InputOption,
    keys: &[String],
) -> Result<(), String> {
    let mut accepted = false;
    let mut first_refusal: Option<String> = None;
    for key in keys {
        match state.backend_data.configure_input(key, option) {
            Ok(()) => accepted = true,
            Err(msg) => {
                tracing::warn!(device = key, "{}; skipped", msg.trim_end().trim_end_matches('.'));
                first_refusal.get_or_insert(msg);
            }
        }
        if let Some(current) = state.backend_data.input_current(key) {
            state.adapter.hw.input.set_current(key, current);
        }
    }
    match first_refusal {
        Some(msg) if !accepted => Err(if keys.len() == 1 {
            msg
        } else {
            format!(
                "input: none of the {} took {} {} (first: {}); nothing was stored.\n",
                target.describe(),
                option.kind().name(),
                option.value_string(),
                msg.trim_end().trim_start_matches("input: ").trim_end_matches('.')
            )
        }),
        _ => Ok(()),
    }
}

/// Applies the output/input changes queued in the hardware model right
/// now, outside a `bspc` command: for protocols that reconfigure outputs
/// (`wlr-output-management`). Broadcasts the resulting `bspc subscribe`
/// events like a command would.
pub(crate) fn apply_hardware_now<Bd: Backend + 'static>(state: &mut State<Bd>) -> Result<(), String> {
    let mut events = Vec::new();
    let result = apply_hardware_changes(state, &mut events);
    state.request_sync();
    for event in &events {
        state.subscribers.broadcast_event(event);
    }
    let report = build_report(state);
    state.subscribers.broadcast_report(&report);
    state.backend_data.queue_redraw();
    result
}

/// Whether `command` is `wm -r`.
fn requests_restart(command: &Command) -> bool {
    matches!(command, Command::Wm(actions) if actions.contains(&bsp_ipc::command::WmAction::Restart))
}

/// Every `wm --spawn` (`false`) and `--respawn` (`true`) in `command`.
fn requested_spawns(command: &Command) -> impl Iterator<Item = (&bsp_ipc::command::SpawnSpec, bool)> {
    let actions: &[bsp_ipc::command::WmAction] = match command {
        Command::Wm(actions) => actions,
        _ => &[],
    };
    actions.iter().filter_map(|a| match a {
        bsp_ipc::command::WmAction::Spawn(spec) => Some((spec, false)),
        bsp_ipc::command::WmAction::Respawn(spec) => Some((spec, true)),
        _ => None,
    })
}

/// Sends `reply` but deliberately leaves the connection in `slot`: every
/// caller returns `PostAction::Remove` next, and calloop must deregister
/// the fd from epoll *before* it is closed — closing it here (dropping
/// the taken `Connection`) made that deregistration fail with EBADF, a
/// warning per `bspc` call. Dropping the source afterward closes it.
fn reply_and_close<Bd: Backend + 'static>(state: &mut State<Bd>, slot: &mut ConnSlot, reply: Reply) {
    let Some(mut connection) = slot.conn.take() else {
        return;
    };
    let sent = connection.send_reply(reply);
    if sent.is_ok() && connection.has_queued() {
        // The reader is slow: the rest is written as the socket takes it
        // (`flush_ipc`), not waited for here. The connection moves out of the
        // slot but stays open, so the source is still deregistered before the fd closes.
        state.pending_replies.push(PendingReply { connection, since: std::time::Instant::now() });
    } else {
        slot.conn = Some(connection);
    }
}

/// A reply the socket has not taken completely yet.
pub struct PendingReply {
    connection: Connection,
    since: std::time::Instant,
}

/// Writes what the sockets of slow `bspc` and `subscribe` readers did not take
/// yet, drops a connection that has been stuck for [`bsp_ipc::server::REPLY_WRITE_TIMEOUT`]
/// or died, and, while anything is still queued, arms a timer so this runs
/// again soon (a queue no event ever touches would otherwise stay stuck).
pub fn flush_ipc<Bd: Backend + 'static>(state: &mut State<Bd>) {
    use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
    state.subscribers.flush_all();
    state.pending_replies.retain_mut(|p| {
        matches!(p.connection.flush(), Ok(false)) && p.since.elapsed() < bsp_ipc::server::REPLY_WRITE_TIMEOUT
    });
    if (state.subscribers.has_queued() || !state.pending_replies.is_empty()) && !state.ipc_flush_armed {
        state.ipc_flush_armed = true;
        let armed = state.handle.insert_source(Timer::from_duration(std::time::Duration::from_millis(20)), |_, _, state| {
            state.ipc_flush_armed = false;
            TimeoutAction::Drop
        });
        if armed.is_err() {
            state.ipc_flush_armed = false;
        }
    }
}

fn build_report<Bd: Backend + 'static>(state: &State<Bd>) -> bsp_ipc::report::Report {
    exec::build_report(&state.wm)
}

fn build_report_line<Bd: Backend + 'static>(state: &State<Bd>) -> String {
    build_report(state).to_string()
}

#[cfg(test)]
mod tests {
    use super::own_socket_path;
    use std::ffi::OsStr;
    use std::path::Path;

    #[test]
    fn a_taken_socket_path_gives_one_named_after_our_display() {
        let default = Path::new("/run/user/1000/bspwm-rs-socket");
        let own = own_socket_path(default, Some(OsStr::new("/run/user/1000")), "wayland-2");
        assert_eq!(own, Path::new("/run/user/1000/bspwm-rs-wayland-2-socket"));
        // A `BSPWM_SOCKET` elsewhere: ours still goes to the runtime directory.
        let own = own_socket_path(Path::new("/tmp/mine"), Some(OsStr::new("/run/user/1000")), "wayland-2");
        assert_eq!(own, Path::new("/run/user/1000/bspwm-rs-wayland-2-socket"));
    }

    #[test]
    fn without_a_runtime_directory_it_is_next_to_the_taken_one() {
        for runtime_dir in [None, Some(OsStr::new(""))] {
            let own = own_socket_path(Path::new("/tmp/mine"), runtime_dir, "wayland-2");
            assert_eq!(own, Path::new("/tmp/bspwm-rs-wayland-2-socket"));
        }
    }
}
