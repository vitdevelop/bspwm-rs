//! `ext-session-lock-v1`: screen lockers (`swaylock`, `waylock`, `gtklock`).
//!
//! bspwm has no lock of its own — under X11 a locker (`i3lock`, `xsecurelock`)
//! grabs the keyboard and covers the root window, which is unreliable (the
//! very reason this protocol exists). Here the compositor enforces it:
//!
//! - once a client's `lock` request is accepted, *every* output shows only
//!   that client's lock surface for the output (black until it has one);
//!   no window, panel or border is drawn (`crate::render::output_elements`),
//!   on an output that appears while locked too;
//! - all keyboard and pointer input goes to the lock surface only —
//!   sxhkdrc bindings and pointer bindings are off; the hardcoded emergency
//!   keys (quit, VT switch) still work;
//! - `locked` is confirmed only once every output has a lock surface;
//! - the lock ends only on the locker's `unlock_and_destroy`. If the locker
//!   dies, the session **stays locked** (as the protocol requires) — a new
//!   locker can take over, or the emergency quit key ends the compositor;
//! - while the locker that holds the lock is alive, another `lock` is
//!   refused (`finished`), and lock surfaces or an unlock from any other
//!   lock object are ignored. Otherwise any client could lock and then
//!   unlock the screen.

use std::sync::Mutex;

use smithay::output::Output;
use smithay::reexports::wayland_protocols::ext::session_lock::v1::server::ext_session_lock_v1::ExtSessionLockV1;
use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::Resource;
use smithay::utils::{Logical, Point, Size};
use smithay::wayland::session_lock::{LockSurface, SessionLockHandler, SessionLockManagerState, SessionLocker};

use crate::state::{Backend, State};

/// Per-output lock data, kept in the `Output`'s user data so the renderer
/// (which only sees the `Output`) can tell.
#[derive(Default)]
pub struct OutputLock {
    /// The output's lock surface, if the locker made one.
    surface: Mutex<Option<WlSurface>>,
    locked: std::sync::atomic::AtomicBool,
}

/// Per-protocol state.
#[derive(Default)]
pub struct SessionLock {
    /// A `lock` request waiting to be confirmed once every output is covered.
    pending: Option<SessionLocker>,
    /// Whether the session is locked.
    pub locked: bool,
    /// The lock object of the locker holding the session.
    owner: Option<ExtSessionLockV1>,
    /// An `unlock_and_destroy` arrived; `poll` decides whether it counts.
    unlock_requested: bool,
    /// The session was already locked, by a locker that died, when the pending
    /// one asked: that one giving up must not unlock it.
    takeover: bool,
    /// The pending locker destroyed its lock before it was confirmed; `poll`
    /// goes back to the unlocked state.
    abandoned: bool,
}

/// Whether a new locker takes the session over from one that died while
/// holding it, so that giving up before it is confirmed leaves the session
/// locked. Not so if the session is on its way to unlocked (`unlocking`: its
/// locker unlocked it, or gave up before it was confirmed, and [`poll`] has not
/// acted on it yet), nor if its locker died waiting to be confirmed
/// (`pending`), unless that one was taking over itself (`takeover`: what this
/// returned for it).
fn takes_over(locked: bool, unlocking: bool, pending: bool, takeover: bool) -> bool {
    locked && !unlocking && (!pending || takeover)
}

fn data(output: &Output) -> &OutputLock {
    output.user_data().get_or_insert_threadsafe(OutputLock::default)
}

/// Whether `output` currently shows only a lock screen. For a caller that
/// has no `State` (screen capture); rendering for scan-out goes by
/// `SessionLock::locked` itself. Only the DRM backend captures this way.
#[cfg_attr(not(feature = "real"), allow(dead_code))]
pub fn is_locked(output: &Output) -> bool {
    data(output).locked.load(std::sync::atomic::Ordering::SeqCst)
}

/// Gives a new output the session's lock state: one that appears while
/// locked shows only the lock screen (black until the locker gives it a
/// surface). Every place that creates an `Output` calls this.
pub fn output_added<Bd: Backend + 'static>(state: &State<Bd>, output: &Output) {
    data(output).locked.store(state.protocols.session_lock.locked, std::sync::atomic::Ordering::SeqCst);
}

/// `output`'s lock surface, if it has one.
pub fn lock_surface(output: &Output) -> Option<WlSurface> {
    data(output).surface.lock().ok().and_then(|s| s.clone())
}

impl<Bd: Backend + 'static> SessionLockHandler for State<Bd> {
    fn lock_state(&mut self) -> &mut SessionLockManagerState {
        &mut self.protocols._session_lock_manager
    }

    fn lock(&mut self, confirmation: SessionLocker) {
        let lock = &mut self.protocols.session_lock;
        if lock.owner.as_ref().is_some_and(Resource::is_alive) {
            // Dropping `confirmation` sends `finished`.
            tracing::warn!("session lock refused: another locker holds the session");
            return;
        }
        // A locker that died before it was confirmed never locked the session.
        // An unlock from this turn, which `poll` has not done yet, counts too.
        let unlocking = std::mem::take(&mut lock.unlock_requested) || lock.abandoned;
        lock.takeover = takes_over(lock.locked, unlocking, lock.pending.is_some(), lock.takeover);
        lock.abandoned = false;
        tracing::info!(takeover = lock.takeover, "session lock requested");
        lock.owner = Some(confirmation.ext_session_lock().clone());
        lock.locked = true;
        lock.pending = Some(confirmation);
        for output in self.space.outputs() {
            let d = data(output);
            d.locked.store(true, std::sync::atomic::Ordering::SeqCst);
            // A dead locker's surface must not confirm the new lock.
            if let Ok(mut surface) = d.surface.lock() {
                *surface = None;
            }
        }
        self.backend_data.queue_redraw();
        // Keyboard focus leaves the windows at once. An X11 client's keyboard
        // grab gets every key and ignores focus changes, so with one the
        // password went to that client and the locker saw nothing: it ends here,
        // and none starts until the unlock (`keyboard_focus_for_xsurface`). An
        // input method's grab stays: it follows the focus and hands the keys on.
        let x11_grab = crate::protocols::x11_keyboard_grab(self);
        if let Some(keyboard) = self.seat.get_keyboard() {
            if x11_grab {
                tracing::info!("X11 keyboard grab ended: the session is locked");
                keyboard.unset_grab(self);
            }
            keyboard.set_focus(self, None, smithay::utils::SERIAL_COUNTER.next_serial());
        }
    }

    fn unlock(&mut self) {
        // Smithay calls this only for the confirmed locker (any other's
        // `unlock_and_destroy` is a protocol error); `poll` does it.
        self.protocols.session_lock.unlock_requested = true;
    }

    /// The locker gave up before `locked` was sent (a plain `destroy`). The
    /// session goes back to what it was: unlocked, or still locked if this one
    /// was taking over from a locker that died.
    fn lock_destroyed(&mut self, destroyed: &ExtSessionLockV1) {
        let lock = &mut self.protocols.session_lock;
        if lock.owner.as_ref() != Some(destroyed) || lock.pending.is_none() {
            return;
        }
        tracing::info!(takeover = lock.takeover, "session lock abandoned before it was confirmed");
        lock.pending = None;
        lock.owner = None;
        lock.abandoned = !lock.takeover;
    }

    fn new_surface(&mut self, surface: LockSurface, wl_output: WlOutput) {
        let owner = self.protocols.session_lock.owner.as_ref().and_then(Resource::client);
        if owner.zip(surface.wl_surface().client()).is_none_or(|(a, b)| a.id() != b.id()) {
            tracing::warn!("lock surface ignored: not from the locker holding the session");
            return;
        }
        let Some(output) = Output::from_resource(&wl_output) else {
            return;
        };
        let Some(geo) = self.space.output_geometry(&output) else {
            return;
        };
        tracing::debug!(output = output.name(), "lock surface created");
        surface.with_pending_state(|state| state.size = Some(Size::from((geo.size.w as u32, geo.size.h as u32))));
        surface.send_configure();
        if let Ok(mut slot) = data(&output).surface.lock() {
            *slot = Some(surface.wl_surface().clone());
        }
        // The lock surface owns the keyboard.
        if let Some(keyboard) = self.seat.get_keyboard() {
            keyboard.set_focus(self, Some(crate::focus::FocusTarget::Surface(surface.wl_surface().clone())), smithay::utils::SERIAL_COUNTER.next_serial());
        }
        self.backend_data.queue_redraw();
    }
}

/// Ends the lock: windows are drawn and take the keyboard again.
fn unlock<Bd: Backend + 'static>(state: &mut State<Bd>) {
    tracing::info!("session unlocked");
    let lock = &mut state.protocols.session_lock;
    lock.locked = false;
    lock.pending = None;
    lock.owner = None;
    for output in state.space.outputs() {
        let d = data(output);
        d.locked.store(false, std::sync::atomic::Ordering::SeqCst);
        if let Ok(mut surface) = d.surface.lock() {
            *surface = None;
        }
    }
    crate::input::sync_keyboard_focus(state);
    state.backend_data.queue_redraw();
}

/// Handles an `unlock_and_destroy` from the last turn, and confirms a
/// pending lock once every output has a live lock surface. Called after
/// each event-loop turn.
///
/// The request destroys the lock object that sent it, so an unlock with the
/// owner's object still alive is not the owner's and is ignored: a second
/// check behind Smithay's own.
pub fn poll<Bd: Backend + 'static>(state: &mut State<Bd>) {
    let lock = &mut state.protocols.session_lock;
    if std::mem::take(&mut lock.unlock_requested) {
        if lock.owner.as_ref().is_some_and(Resource::is_alive) {
            tracing::warn!("session unlock ignored: not from the locker holding the session");
        } else if lock.locked && lock.pending.is_none() {
            unlock(state);
        }
    }
    if std::mem::take(&mut state.protocols.session_lock.abandoned) {
        unlock(state);
    }
    if state.protocols.session_lock.pending.is_none() {
        return;
    }
    if state.space.outputs().all(|o| lock_surface(o).is_some_and(|s| s.is_alive())) {
        if let Some(locker) = state.protocols.session_lock.pending.take() {
            tracing::info!("session locked (every output covered)");
            locker.lock();
        }
    }
}

/// Where the keyboard belongs while locked: the live lock surface of the
/// output under the pointer, else of any output. `None` until the locker
/// has made one (a new locker taking over after the old one died).
pub fn keyboard_target<Bd: Backend + 'static>(state: &State<Bd>) -> Option<crate::focus::FocusTarget> {
    let alive = |o: &Output| lock_surface(o).filter(Resource::is_alive);
    let pointer = state.seat.get_pointer().map(|p| p.current_location());
    let under = pointer.and_then(|pos| state.space.output_under(pos).next().and_then(alive));
    under
        .or_else(|| state.space.outputs().find_map(alive))
        .map(crate::focus::FocusTarget::Surface)
}

/// The lock surface under `pos` (global coordinates) and its origin, while locked.
pub fn surface_under<Bd: Backend + 'static>(state: &State<Bd>, pos: Point<f64, Logical>) -> Option<(WlSurface, Point<f64, Logical>)> {
    let output = state.space.output_under(pos).next()?;
    let surface = lock_surface(output)?;
    let origin = state.space.output_geometry(output)?.loc.to_f64();
    Some((surface, origin))
}

/// Sends a frame callback to `output`'s lock surface, if it has one.
///
/// The lock surface lives outside `Space` (`crate::extras::finish_frame`'s
/// window loop never sees it), so without this a locker such as swaylock
/// draws its background once and then stalls forever waiting on a callback
/// that never comes: its typing indicator paces its redraws on this
/// callback, so it would never be able to show one, even though keyboard
/// input keeps reaching it fine (the seat delivers that independently of
/// rendering) and the password still unlocks.
pub fn send_frames(output: &Output, time: std::time::Duration) {
    if let Some(surface) = lock_surface(output) {
        smithay::desktop::utils::send_frames_surface_tree(&surface, output, time, Some(std::time::Duration::ZERO), |_, _| {
            Some(output.clone())
        });
    }
}

#[cfg(test)]
mod tests {
    use super::takes_over;

    #[test]
    fn only_a_confirmed_lock_is_taken_over() {
        // Unlocked.
        assert!(!takes_over(false, false, false, false));
        // The locker holding the session died.
        assert!(takes_over(true, false, false, false));
        // It died before it was confirmed.
        assert!(!takes_over(true, false, true, false));
        // It unlocked, or gave up before it was confirmed, in this very turn.
        assert!(!takes_over(true, true, false, false));
    }

    #[test]
    fn a_takeover_that_fails_is_still_a_takeover_for_the_next_locker() {
        // It died waiting.
        assert!(takes_over(true, false, true, true));
        // It gave up: `lock_destroyed` does not mark a takeover abandoned.
        assert!(takes_over(true, false, false, true));
    }
}
