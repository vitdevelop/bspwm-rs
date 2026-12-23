//! `wp_drm_lease_v1`, DRM backend only: VR headsets (SteamVR, Monado) take
//! over a display the compositor does not use.
//!
//! A connector whose `non-desktop` property is set (the kernel sets it from the
//! EDID of headsets) never becomes an `Output` or a bspwm monitor
//! (`udev_backend::connector_connected` hands it here instead); it is offered
//! for lease on its GPU's `wp_drm_lease_device_v1` global, one global per GPU,
//! as anvil does. A lease request for it gets the connector, the CRTC the
//! connector scanner gave it, a primary plane and, if free, a cursor plane.
//! Only non-desktop connectors are leased: a request naming any other is
//! refused.
//!
//! - Unplugging a connector withdraws it and revokes the lease holding it; the
//!   other connectors of that lease are offered again (Smithay's
//!   `withdraw_connector` forgets the lease without doing so). Which ones that
//!   is comes from a record of every lease Smithay still lists, so it also
//!   works for a lease [`Leases::revoke_all`] already revoked whose client has
//!   not destroyed it yet; a connector already offered is not offered twice.
//! - A VT switch the compositor makes (`Ctrl+Alt+F<n>`) and its exit revoke
//!   every lease while it is still DRM master (`State::hand_over_screen`):
//!   `REVOKE_LEASE` needs master. A session pause the compositor did not ask
//!   for (another session taking the seat) comes after master is gone: the
//!   lease clients are told their leases are finished, and the kernel ends such
//!   a lease when its client closes it.
//! - While the session is paused nothing is offered (the connectors are
//!   withdrawn, not suspended, so nothing is offered twice when a client ends a
//!   lease during the pause). The resume offers them again after its connector
//!   rescan, so a headset unplugged during the pause is not offered again.
//! - A removed GPU's global is disabled, never removed: Smithay's
//!   `DrmLeaseState::disable_global` takes its `GlobalId` and keeps it private.
//!   Each removal of a GPU leaves one disabled global behind, so their number
//!   is bounded by how often a GPU is unplugged.
//! - A connector whose properties cannot be read when it connects keeps its
//!   earlier classification if it is recorded here as non-desktop
//!   (`udev_backend::connector_connected`).
//!
//! Hidden from sandboxed clients (`state::is_privileged`): a lease is DRM
//! master over a display.
//!
//! A node's state is only ever replaced, never removed: a removed GPU keeps
//! its disabled state until a GPU is added again with the same node, whose
//! new state replaces it (objects of the old global then reach the new state,
//! which does not know them and ignores them).
//!
//! bspwm has no counterpart: under X11 the headset is leased through RandR.

use std::collections::HashMap;

use smithay::backend::drm::{DrmDevice, DrmNode};
use smithay::reexports::drm::control::{connector, crtc};
use smithay::reexports::wayland_server::DisplayHandle;
use smithay::wayland::drm_lease::{
    DrmLease, DrmLeaseBuilder, DrmLeaseHandler, DrmLeaseRequest, DrmLeaseState, LeaseRejected,
};

use crate::state::State;
use crate::udev_backend::DrmData;

/// A non-desktop connector known to be connected, offered for lease while the
/// session is active.
struct Offered {
    connector: connector::Handle,
    /// The CRTC the connector scanner gave it, leased with it.
    crtc: crtc::Handle,
    /// What `wp_drm_lease_connector_v1` reports, kept to offer it again.
    name: String,
    description: String,
}

/// Every GPU's lease global, its leasable connectors and its active leases.
#[derive(Default)]
pub struct Leases {
    /// One per GPU node seen; a removed GPU's is kept (disabled) until a GPU
    /// with the same node is added and replaces it.
    states: HashMap<DrmNode, DrmLeaseState>,
    /// Non-desktop connectors that are connected, offered unless paused.
    connectors: HashMap<DrmNode, Vec<Offered>>,
    /// Leases in force; dropping one revokes it.
    active: HashMap<DrmNode, Vec<DrmLease>>,
    /// Every lease Smithay still lists (by id, with its connectors): granted
    /// and not yet destroyed by its client, revoked or not. Smithay keeps the
    /// connectors of such a lease unoffered, so this is what tells which
    /// recorded connectors are not offered. Outlives [`Self::revoke_all`],
    /// which only empties `active`.
    held: HashMap<DrmNode, Vec<(u32, Vec<connector::Handle>)>>,
    /// The session is paused: connectors are recorded, not offered.
    paused: bool,
}

/// Offers `offered` on `state` afresh. `withdraw_connector` first: Smithay keeps
/// a leased connector disabled in its list, and `add_connector` ignores one it
/// already lists.
fn reoffer(state: &mut DrmLeaseState, offered: &Offered) {
    state.withdraw_connector(offered.connector);
    state.add_connector::<State<DrmData>>(offered.connector, offered.name.clone(), offered.description.clone());
}

impl Leases {
    /// A GPU appeared: creates its `wp_drm_lease_device_v1` global (replacing
    /// a disabled one of a GPU that had the same node). A failure is logged and
    /// leaves the GPU without leasing.
    pub fn device_added(&mut self, display: &DisplayHandle, node: DrmNode) {
        match DrmLeaseState::new_with_filter::<State<DrmData>, _>(display, &node, crate::state::is_privileged) {
            Ok(state) => {
                tracing::debug!(%node, "DRM lease global created");
                self.states.insert(node, state);
            }
            Err(err) => tracing::info!(%node, "no DRM leasing on this GPU: {err}"),
        }
    }

    /// A GPU went away: its leases end, its connectors are withdrawn and its
    /// global stops being advertised.
    pub fn device_removed(&mut self, node: DrmNode) {
        self.active.remove(&node);
        self.held.remove(&node);
        let connectors = self.connectors.remove(&node).unwrap_or_default();
        if let Some(state) = self.states.get_mut(&node) {
            for offered in connectors {
                state.withdraw_connector(offered.connector);
            }
            state.disable_global::<State<DrmData>>();
        }
    }

    /// Whether `connector` of `node` is recorded as a non-desktop connector
    /// (offered, or recorded while paused): `udev_backend` keeps that
    /// classification when the connector's properties cannot be read.
    pub fn is_recorded(&self, node: DrmNode, connector: connector::Handle) -> bool {
        self.connectors.get(&node).is_some_and(|offered| offered.iter().any(|o| o.connector == connector))
    }

    /// Offers the non-desktop `connector` (driven by `crtc`) for lease; while
    /// the session is paused it is only recorded, for [`Self::resume`].
    pub fn offer(&mut self, node: DrmNode, connector: connector::Handle, crtc: crtc::Handle, name: String, description: String) {
        let offered = self.connectors.entry(node).or_default();
        if offered.iter().any(|o| o.connector == connector) {
            return;
        }
        let entry = Offered { connector, crtc, name, description };
        match self.states.get_mut(&node) {
            Some(state) if !self.paused => {
                tracing::info!(%node, name = entry.name, description = entry.description, "non-desktop connector offered for DRM lease");
                state.add_connector::<State<DrmData>>(connector, entry.name.clone(), entry.description.clone());
            }
            Some(_) => tracing::info!(%node, name = entry.name, "non-desktop connector recorded; offered for DRM lease when the session resumes"),
            None => tracing::info!(%node, name = entry.name, "non-desktop connector ignored: this GPU has no DRM lease global"),
        }
        offered.push(entry);
    }

    /// Withdraws `connector` if it was offered, revoking the lease holding it.
    /// Then every remaining recorded connector of `node` that no lease holds
    /// and that is not offered (the other connectors of that lease, also when
    /// [`Self::revoke_all`] already revoked it) is offered again; one already
    /// offered is left alone. `false` when it was not a leasable connector.
    pub fn withdraw(&mut self, node: DrmNode, connector: connector::Handle) -> bool {
        let Some(offered) = self.connectors.get_mut(&node) else {
            return false;
        };
        let before = offered.len();
        offered.retain(|o| o.connector != connector);
        if offered.len() == before {
            return false;
        }
        // The lease of the unplugged connector is revoked (dropping it does).
        if let Some(active) = self.active.get_mut(&node) {
            active.retain(|lease| !lease.connectors().any(|c| *c == connector));
        }
        // Smithay's `withdraw_connector` forgets every lease holding it; their
        // other connectors stay unoffered until offered again here.
        let held = self.held.entry(node).or_default();
        let unoffered: Vec<connector::Handle> = held
            .iter()
            .filter(|(_, connectors)| connectors.contains(&connector))
            .flat_map(|(_, connectors)| connectors.iter().copied())
            .collect();
        held.retain(|(_, connectors)| !connectors.contains(&connector));
        let still_held = |c: &connector::Handle| held.iter().any(|(_, connectors)| connectors.contains(c));
        if let Some(state) = self.states.get_mut(&node) {
            state.withdraw_connector(connector);
            tracing::info!(%node, ?connector, "non-desktop connector withdrawn from DRM lease");
            if !self.paused {
                for other in offered.iter().filter(|o| unoffered.contains(&o.connector) && !still_held(&o.connector)) {
                    tracing::info!(%node, name = other.name, "connector of the revoked lease offered again");
                    reoffer(state, other);
                }
            }
        }
        true
    }

    /// Revokes every lease. Only works while the compositor is DRM master
    /// (`REVOKE_LEASE` is a master ioctl): run before a VT switch and at exit
    /// (`State::hand_over_screen`). Smithay offers the connectors again when
    /// the clients destroy the finished leases; [`Self::suspend`] withdraws
    /// them if the switch happens.
    pub fn revoke_all(&mut self) {
        let count: usize = self.active.values().map(Vec::len).sum();
        if count > 0 {
            tracing::info!(count, "revoking every DRM lease before handing the screen over");
        }
        self.active.clear();
    }

    /// The session was paused: leases still in force end (only `finished` for
    /// the clients: without DRM master they cannot be revoked; see
    /// [`Self::revoke_all`]) and every connector is withdrawn until
    /// [`Self::resume`]. Withdrawn rather than suspended: Smithay then also
    /// forgets the leases, so a client ending one during the pause does not
    /// get its connectors offered while paused, and again at the resume.
    pub fn suspend(&mut self) {
        self.paused = true;
        self.active.clear();
        // Withdrawing every connector makes Smithay forget every lease.
        self.held.clear();
        for (node, offered) in &self.connectors {
            if let Some(state) = self.states.get_mut(node) {
                for o in offered {
                    state.withdraw_connector(o.connector);
                }
            }
        }
    }

    /// The session is back, after its connector rescan: every non-desktop
    /// connector still connected is offered again.
    pub fn resume(&mut self) {
        self.paused = false;
        for (node, offered) in &self.connectors {
            if let Some(state) = self.states.get_mut(node) {
                for o in offered {
                    reoffer(state, o);
                }
            }
        }
    }

    /// The resources a lease of `connectors` on `drm` needs: each must be an
    /// offered non-desktop connector; it gets its CRTC, a primary plane and,
    /// when one can be claimed, a cursor plane.
    fn build(&self, node: DrmNode, drm: &DrmDevice, connectors: &[connector::Handle]) -> Result<DrmLeaseBuilder, LeaseRejected> {
        let offered = self.connectors.get(&node).map(Vec::as_slice).unwrap_or_default();
        let mut builder = DrmLeaseBuilder::new(drm);
        for connector in connectors {
            let Some(crtc) = offered.iter().find(|o| o.connector == *connector).map(|o| &o.crtc) else {
                tracing::warn!(%node, ?connector, "DRM lease refused: the connector is not a leasable (non-desktop) one");
                return Err(LeaseRejected::default());
            };
            builder.add_connector(*connector);
            builder.add_crtc(*crtc);
            let planes = drm.planes(crtc).map_err(LeaseRejected::with_cause)?;
            let Some((primary, claim)) = planes
                .primary
                .iter()
                .find_map(|plane| drm.claim_plane(plane.handle, *crtc).map(|claim| (plane.handle, claim)))
            else {
                tracing::warn!(%node, ?connector, "DRM lease refused: no free primary plane");
                return Err(LeaseRejected::default());
            };
            builder.add_plane(primary, claim);
            if let Some((cursor, claim)) = planes
                .cursor
                .iter()
                .find_map(|plane| drm.claim_plane(plane.handle, *crtc).map(|claim| (plane.handle, claim)))
            {
                builder.add_plane(cursor, claim);
            }
        }
        Ok(builder)
    }
}

impl DrmLeaseHandler for State<DrmData> {
    fn drm_lease_state(&mut self, node: DrmNode) -> Option<&mut DrmLeaseState> {
        self.backend_data.leases.states.get_mut(&node)
    }

    fn lease_request(&mut self, node: DrmNode, request: DrmLeaseRequest) -> Result<DrmLeaseBuilder, LeaseRejected> {
        let Some(drm) = self.backend_data.drm_device(node) else {
            return Err(LeaseRejected::default());
        };
        self.backend_data.leases.build(node, drm, &request.connectors)
    }

    fn new_active_lease(&mut self, node: DrmNode, lease: DrmLease) {
        tracing::info!(%node, id = lease.id(), "DRM lease granted");
        let leases = &mut self.backend_data.leases;
        leases.held.entry(node).or_default().push((lease.id(), lease.connectors().copied().collect()));
        leases.active.entry(node).or_default().push(lease);
    }

    /// Smithay has offered the lease's connectors again.
    fn lease_destroyed(&mut self, node: DrmNode, lease_id: u32) {
        tracing::info!(%node, id = lease_id, "DRM lease ended");
        let leases = &mut self.backend_data.leases;
        if let Some(active) = leases.active.get_mut(&node) {
            active.retain(|lease| lease.id() != lease_id);
        }
        if let Some(held) = leases.held.get_mut(&node) {
            held.retain(|(id, _)| *id != lease_id);
        }
    }
}
