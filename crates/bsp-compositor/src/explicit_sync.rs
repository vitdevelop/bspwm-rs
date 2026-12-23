//! `linux-drm-syncobj-v1` (explicit sync), DRM backend only.
//!
//! A client that renders on the GPU hands over each buffer with an *acquire*
//! point (a DRM syncobj timeline point the GPU signals when the buffer is
//! finished) and a *release* point (which the compositor signals when it no
//! longer reads the buffer). Newer Mesa, the NVIDIA driver and Xwayland use it
//! instead of implicit sync.
//!
//! Smithay does the protocol and the release side: its commit handling moves
//! the points into the surface's buffer (`on_commit_buffer_handler`, called by
//! `shell::on_commit`) and signals the release point when the last reference to
//! that buffer (texture or scanout framebuffer) is dropped. It assumes the
//! acquire point is already signalled when a commit is applied, so the waiting
//! is ours: [`add_acquire_hook`] holds each commit back with Smithay's
//! `DrmSyncPointBlocker` until the point is signalled, exactly as Smithay's
//! module documentation asks (and anvil does). The global is only created when
//! the primary GPU can turn a syncobj point into an eventfd
//! (`supports_syncobj_eventfd`), which that blocker needs.
//!
//! Every wait is remembered on its surface (its calloop source and a flag that
//! gives the blocker up), and the surface in [`Waiting`]. A point that is never signalled cannot keep its
//! eventfd and client forever: the waits of a destroyed surface are given up
//! and their sources removed, and a surface keeps at most
//! [`MAX_WAITS_PER_SURFACE`] waits (a newer one gives up the oldest, whose
//! commit is then shown unwaited). A given-up blocker counts as released, so a
//! transaction of a surviving surface that held it (a synchronized subsurface's
//! parent) is not left blocked.
//!
//! The global follows the primary GPU: removing that GPU disables it, releases
//! its device and removes it a few seconds later ([`withdraw`]); the GPU coming
//! back creates a new one. A client still holding the old manager then imports
//! its timelines on the new device, and one that imports a timeline while the
//! GPU is gone gets Smithay's `invalid_timeline` protocol error (Smithay
//! has no way to refuse an import more gently).
//!
//! Smithay's `DrmSyncobjState::into_global` invalidates the imported timelines
//! and means to wake their pending waits, but it writes 1 byte to each eventfd,
//! which an eventfd refuses (it takes 8), and ignores the error: nothing wakes,
//! and a point on a timeline of the dead GPU never signals. So the surfaces
//! with outstanding waits are kept in [`Waiting`] (weakly), and [`withdraw`]
//! gives up every wait of every one of them and re-checks their clients'
//! transaction queues: the held commits are shown unwaited. Timelines imported
//! before the removal stay on the dead device (Smithay moves only those it
//! still knows when a new device is set, and it forgets them here), so a later
//! commit with such a point cannot be waited on: the hook then also gives up
//! the surface's older waits, or that commit would queue behind them forever.
//!
//! bspwm has no counterpart: X11 compositing has no buffer hand-over at all.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use smithay::backend::drm::DrmDeviceFd;
use smithay::backend::renderer::sync::Fence;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::calloop::RegistrationToken;
use smithay::reexports::wayland_server::backend::ObjectId;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, DisplayHandle, Resource, Weak};
use smithay::wayland::compositor::{self, with_states, Blocker, BlockerState, BufferAssignment, CompositorHandler, SurfaceAttributes};
use smithay::wayland::dmabuf::get_dmabuf;
use smithay::wayland::drm_syncobj::{
    supports_syncobj_eventfd, DrmSyncPointBlocker, DrmSyncobjCachedState, DrmSyncobjHandler, DrmSyncobjState,
};

use crate::state::{Backend, State};
use crate::udev_backend::DrmData;

/// The most acquire points one surface waits on at once. A client queues one
/// or two commits ahead; more than this means points that are not being
/// signalled, and the oldest wait is given up.
pub const MAX_WAITS_PER_SURFACE: usize = 16;

/// How long a withdrawn global stays disabled before it is removed: clients
/// get time to see it go, so none binds it as it is freed (which would be a
/// protocol error), as `DisplayHandle::remove_global` advises.
const GLOBAL_REMOVAL_DELAY: Duration = Duration::from_secs(5);

/// The surfaces that have unsignalled acquire points, by object id, held
/// weakly (`State::sync_waits`). An entry is added with a surface's first wait
/// and goes when its last one is signalled or given up, or the surface is
/// destroyed. [`withdraw`] gives every listed surface's waits up.
#[derive(Default)]
pub struct Waiting(HashMap<ObjectId, Weak<WlSurface>>);

/// The `wp_linux_drm_syncobj_manager_v1` global on the primary GPU's device,
/// or `None` (logged) when that device cannot wait on syncobj points with an
/// eventfd (virtio-gpu, older kernels): then no client is offered explicit sync
/// and they keep implicit sync.
pub fn create(display: &DisplayHandle, primary: &DrmDeviceFd) -> Option<DrmSyncobjState> {
    if !supports_syncobj_eventfd(primary) {
        tracing::info!("explicit sync (linux-drm-syncobj-v1) not offered: the primary GPU has no syncobj eventfd support");
        return None;
    }
    tracing::info!("explicit sync (linux-drm-syncobj-v1) enabled");
    // Same visibility as `linux-dmabuf`: every client, sandboxed ones too.
    Some(DrmSyncobjState::new::<State<DrmData>>(display, primary.clone()))
}

/// The primary GPU went away: stops advertising the global, drops `syncobj`
/// with its device, and removes the global [`GLOBAL_REMOVAL_DELAY`] later (a
/// one-shot timer; if it cannot be armed the global only stays disabled).
/// Smithay's invalidation of the imported timelines wakes no pending wait (see
/// the module docs), so every outstanding wait of every surface in
/// [`Waiting`] is given up here and its client's transaction queue re-checked:
/// no commit stays blocked on the dead GPU.
pub fn withdraw(state: &mut State<DrmData>, syncobj: DrmSyncobjState) {
    let global = syncobj.into_global();
    state.display_handle.disable_global::<State<DrmData>>(global.clone());
    let removal = state.handle.insert_source(Timer::from_duration(GLOBAL_REMOVAL_DELAY), move |_, _, state| {
        state.display_handle.remove_global::<State<DrmData>>(global.clone());
        TimeoutAction::Drop
    });
    if let Err(err) = removal {
        tracing::warn!("the withdrawn linux-drm-syncobj-v1 global stays disabled, not removed: {err}");
    }
    let surfaces: Vec<Weak<WlSurface>> = std::mem::take(&mut state.sync_waits.0).into_values().collect();
    let mut given_up = 0;
    for surface in surfaces {
        if let Ok(surface) = surface.upgrade() {
            given_up += abandon_all(state, &surface);
        }
    }
    tracing::info!(given_up, "explicit sync (linux-drm-syncobj-v1) withdrawn: the primary GPU is gone; pending acquire waits given up");
}

/// A commit's acquire-point blocker that can also be given up: released when
/// the point is signalled or when [`Wait::abandoned`] is set.
struct AcquireBlocker {
    inner: DrmSyncPointBlocker,
    abandoned: Arc<AtomicBool>,
}

impl Blocker for AcquireBlocker {
    fn state(&self) -> BlockerState {
        if self.abandoned.load(Ordering::SeqCst) {
            BlockerState::Released
        } else {
            self.inner.state()
        }
    }
}

/// One acquire point a surface is waiting on.
struct Wait {
    /// The calloop source on the point's eventfd.
    token: RegistrationToken,
    /// Set to give the wait up (its blocker then counts as released).
    abandoned: Arc<AtomicBool>,
    /// Whose transaction queue to re-check after giving it up.
    client: Client,
}

impl Wait {
    /// Gives the wait up: the blocker is released and the source removed.
    fn abandon<Bd: Backend + 'static>(self, state: &State<Bd>) {
        self.abandoned.store(true, Ordering::SeqCst);
        state.handle.remove(self.token);
    }
}

/// The waits of one surface, oldest first (in its `data_map`).
#[derive(Default)]
struct Waits(Mutex<VecDeque<Wait>>);

/// Forgets the wait whose flag is `flag` (its point was signalled; calloop
/// drops the source itself). `true` when the surface has no wait left.
fn forget(surface: &WlSurface, flag: &Arc<AtomicBool>) -> bool {
    with_states(surface, |data| match data.data_map.get::<Waits>().and_then(|w| w.0.lock().ok()) {
        Some(mut waits) => {
            waits.retain(|wait| !Arc::ptr_eq(&wait.abandoned, flag));
            waits.is_empty()
        }
        None => true,
    })
}

/// Gives up every wait of `surface` (their blockers released, their sources
/// removed), drops it from [`Waiting`] and has its client's transaction queue
/// re-checked once the current dispatch is over. Returns how many waits were
/// given up.
fn abandon_all<Bd: Backend + 'static>(state: &mut State<Bd>, surface: &WlSurface) -> usize {
    state.sync_waits.0.remove(&surface.id());
    let waits: Vec<Wait> = with_states(surface, |data| {
        data.data_map
            .get::<Waits>()
            .and_then(|w| w.0.lock().ok().map(|mut waits| waits.drain(..).collect()))
            .unwrap_or_default()
    });
    let count = waits.len();
    // All waits of one surface belong to its one client.
    let client = waits.first().map(|wait| wait.client.clone());
    for wait in waits {
        wait.abandon(state);
    }
    // Not from inside the caller (a destruction or commit hook): applying
    // transactions runs commit handlers.
    if let Some(client) = client {
        recheck_later(state, client);
    }
    count
}

/// Asks `client`'s transaction queue to apply what is no longer blocked, once
/// the current dispatch is over.
fn recheck_later<Bd: Backend + 'static>(state: &State<Bd>, client: Client) {
    state.handle.insert_idle(move |state| {
        let dh = state.display_handle.clone();
        state.client_compositor_state(&client).blocker_cleared(state, &dh);
    });
}

/// Registers, on a new surface, the pre-commit hook that keeps a commit whose
/// new dmabuf carries an acquire point from being applied before that point is
/// signalled: a blocker on the commit, and a calloop source on the point's
/// eventfd that tells the client's compositor state the blocker cleared. A
/// point already signalled adds no blocker; one that cannot be waited on
/// (logged; a timeline of a removed GPU) adds none either and gives up the
/// surface's older waits, which the commit would otherwise queue behind. Also
/// registers the destruction hook that gives up the surface's remaining waits
/// (see the module docs).
pub fn add_acquire_hook<Bd: Backend + 'static>(surface: &WlSurface) {
    compositor::add_destruction_hook::<State<Bd>, _>(surface, |state, surface| {
        let given_up = abandon_all(state, surface);
        if given_up > 0 {
            tracing::debug!(waits = given_up, "a surface with unsignalled acquire points was destroyed; its waits are given up");
        }
    });
    compositor::add_pre_commit_hook::<State<Bd>, _>(surface, |state, _dh, surface| {
        let acquire = with_states(surface, |data| {
            let new_dmabuf = matches!(
                data.cached_state.get::<SurfaceAttributes>().pending().buffer.as_ref(),
                Some(BufferAssignment::NewBuffer(buffer)) if get_dmabuf(buffer).is_ok()
            );
            if !new_dmabuf {
                return None;
            }
            data.cached_state.get::<DrmSyncobjCachedState>().pending().acquire_point.clone()
        });
        let Some(acquire) = acquire else { return };
        if acquire.is_signaled() {
            return;
        }
        let Some(client) = surface.client() else { return };
        let (blocker, source) = match acquire.generate_blocker() {
            Ok(pair) => pair,
            Err(err) => {
                // Older waits on a dead timeline never end; this commit must
                // not queue behind them.
                let given_up = abandon_all(state, surface);
                tracing::warn!(given_up, "cannot wait for a buffer's acquire point; it is shown unwaited, and the surface's older waits are given up: {err}");
                return;
            }
        };
        let abandoned = Arc::new(AtomicBool::new(false));
        let flag = abandoned.clone();
        let weak = surface.downgrade();
        let id = surface.id();
        let waiter = client.clone();
        let inserted = state.handle.insert_source(source, move |_, _, state| {
            let none_left = match weak.upgrade() {
                Ok(surface) => forget(&surface, &flag),
                Err(_) => true,
            };
            if none_left {
                state.sync_waits.0.remove(&id);
            }
            let dh = state.display_handle.clone();
            state.client_compositor_state(&waiter).blocker_cleared(state, &dh);
            Ok(())
        });
        let token = match inserted {
            Ok(token) => token,
            Err(err) => {
                tracing::warn!("cannot wait for a buffer's acquire point; it is shown unwaited: {err}");
                return;
            }
        };
        compositor::add_blocker(surface, AcquireBlocker { inner: blocker, abandoned: abandoned.clone() });
        state.sync_waits.0.entry(surface.id()).or_insert_with(|| surface.downgrade());
        let oldest = with_states(surface, |data| {
            data.data_map.insert_if_missing_threadsafe(Waits::default);
            let mut waits = data.data_map.get::<Waits>()?.0.lock().ok()?;
            waits.push_back(Wait { token, abandoned, client });
            if waits.len() > MAX_WAITS_PER_SURFACE {
                waits.pop_front()
            } else {
                None
            }
        });
        if let Some(oldest) = oldest {
            tracing::debug!(max = MAX_WAITS_PER_SURFACE, "too many unsignalled acquire points on one surface; the oldest is shown unwaited");
            let client = oldest.client.clone();
            oldest.abandon(state);
            // A synchronized subsurface's commit does not run the queue itself.
            recheck_later(state, client);
        }
    });
}

impl DrmSyncobjHandler for State<DrmData> {
    fn drm_syncobj_state(&mut self) -> Option<&mut DrmSyncobjState> {
        self.backend_data.syncobj.as_mut()
    }
}
