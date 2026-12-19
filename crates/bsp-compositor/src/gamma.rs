//! `wlr-gamma-control-unstable-v1`: `gammastep`, `wlsunset` and similar
//! tools tint the screen (night light) by loading a per-channel gamma ramp
//! into the display hardware.
//!
//! bspwm leaves colour to the X server (`xrandr --gamma`, `redshift`); on
//! Wayland the compositor must own the display's gamma LUT. The DRM backend
//! writes the ramp into the CRTC's `GAMMA_LUT` property
//! (`crate::udev_backend`'s `Backend::set_gamma`); backends without a LUT
//! (the nested one, virtual GPUs that expose none) answer `failed`, which
//! well-behaved clients handle.
//!
//! One client controls an output at a time; a second request for the same
//! output is answered `failed`. When the controlling client goes away (or
//! destroys its object) the ramp is reset to identity. When the output goes
//! away its control is answered `failed`, its ramp reset, and the dead
//! control no longer touches the hardware (a new output can reuse the same
//! connector name and CRTC).

use std::io::Read;
use std::os::fd::OwnedFd;
use std::sync::Mutex;

use smithay::output::Output;
use smithay::reexports::wayland_server::backend::ClientId;
use smithay::reexports::wayland_server::{Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource};
use wayland_protocols_wlr::gamma_control::v1::server::{
    zwlr_gamma_control_manager_v1::{self, ZwlrGammaControlManagerV1},
    zwlr_gamma_control_v1::{self, ZwlrGammaControlV1},
};

use crate::state::{Backend, State};

/// User data of a gamma control object.
pub struct GammaData {
    output: Option<Output>,
    /// Entries per ramp (0 if this control failed).
    size: u32,
    /// Whether this object owns its output's ramp.
    owns: Mutex<bool>,
}

/// Per-protocol state: which output names are currently under control, and
/// by which control object.
#[derive(Default)]
pub struct Gamma {
    controlled: Vec<(String, ZwlrGammaControlV1)>,
}

impl<Bd: Backend + 'static> GlobalDispatch<ZwlrGammaControlManagerV1, (), State<Bd>> for State<Bd> {
    fn can_view(client: Client, _: &()) -> bool {
        crate::state::is_privileged(&client)
    }

    fn bind(
        _state: &mut State<Bd>,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<ZwlrGammaControlManagerV1>,
        _: &(),
        data_init: &mut DataInit<'_, State<Bd>>,
    ) {
        data_init.init(resource, ());
    }
}

impl<Bd: Backend + 'static> Dispatch<ZwlrGammaControlManagerV1, (), State<Bd>> for State<Bd> {
    fn request(
        state: &mut State<Bd>,
        _client: &Client,
        _manager: &ZwlrGammaControlManagerV1,
        request: zwlr_gamma_control_manager_v1::Request,
        _: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, State<Bd>>,
    ) {
        let zwlr_gamma_control_manager_v1::Request::GetGammaControl { id, output } = request else {
            return;
        };
        // A `wl_output` whose output is gone gets nothing: its CRTC may drive
        // another output by now.
        let output = Output::from_resource(&output).filter(|o| state.space.outputs().any(|known| known == o));
        let size = output
            .as_ref()
            .filter(|o| !state.protocols.gamma.controlled.iter().any(|(name, _)| *name == o.name()))
            .and_then(|o| state.backend_data.gamma_size(o))
            .unwrap_or(0);
        let control = data_init.init(
            id,
            GammaData { output: output.clone(), size, owns: Mutex::new(false) },
        );
        match (&output, size) {
            (Some(output), size) if size > 0 => {
                tracing::debug!(output = output.name(), size, "gamma control granted");
                state.protocols.gamma.controlled.push((output.name(), control.clone()));
                if let Some(data) = control.data::<GammaData>() {
                    if let Ok(mut owns) = data.owns.lock() {
                        *owns = true;
                    }
                }
                control.gamma_size(size);
            }
            _ => {
                tracing::debug!(
                    output = ?output.map(|o| o.name()),
                    "gamma control refused (no LUT, or the output is already controlled)"
                );
                control.failed();
            }
        }
    }
}

/// Reads `3 * size` native-endian `u16`s from `fd`.
fn read_ramp(fd: OwnedFd, size: u32) -> std::io::Result<Vec<u16>> {
    let mut bytes = vec![0u8; size as usize * 3 * 2];
    let mut file = std::fs::File::from(fd);
    file.read_exact(&mut bytes)?;
    Ok(bytes.as_chunks::<2>().0.iter().map(|c| u16::from_ne_bytes(*c)).collect())
}

impl<Bd: Backend + 'static> Dispatch<ZwlrGammaControlV1, GammaData, State<Bd>> for State<Bd> {
    fn request(
        state: &mut State<Bd>,
        _client: &Client,
        control: &ZwlrGammaControlV1,
        request: zwlr_gamma_control_v1::Request,
        data: &GammaData,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, State<Bd>>,
    ) {
        if let zwlr_gamma_control_v1::Request::SetGamma { fd } = request {
            // A failed control (refused, or its output gone) is inert.
            let (Some(output), true) = (&data.output, owns(data)) else {
                return;
            };
            match read_ramp(fd, data.size) {
                Ok(ramp) => {
                    if let Err(msg) = state.backend_data.set_gamma(output, Some(&ramp)) {
                        tracing::debug!(output = output.name(), "setting the gamma ramp failed: {msg}");
                        control.failed();
                    }
                }
                Err(err) => {
                    tracing::debug!("could not read the gamma ramp: {err}");
                    control.post_error(zwlr_gamma_control_v1::Error::InvalidGamma, "gamma ramp has the wrong size");
                }
            }
        }
    }

    fn destroyed(state: &mut State<Bd>, _client: ClientId, control: &ZwlrGammaControlV1, data: &GammaData) {
        if let (true, Some(output)) = (owns(data), &data.output) {
            tracing::debug!(output = output.name(), "gamma control released; restoring the identity ramp");
            state.protocols.gamma.controlled.retain(|(_, c)| c != control);
            let _ = state.backend_data.set_gamma(output, None);
        }
    }
}

/// Whether `data`'s control owns its output's ramp.
fn owns(data: &GammaData) -> bool {
    data.owns.lock().map(|o| *o).unwrap_or(false)
}

/// `output` is going away: its control is answered `failed` and gives up the
/// ramp (reset to identity, so a new output on the same CRTC starts
/// untinted), so that its later requests and its destruction do nothing.
pub fn output_removed<Bd: Backend + 'static>(state: &mut State<Bd>, output: &Output) {
    let name = output.name();
    let (gone, kept): (Vec<_>, Vec<_>) =
        std::mem::take(&mut state.protocols.gamma.controlled).into_iter().partition(|(n, _)| *n == name);
    state.protocols.gamma.controlled = kept;
    for (_, control) in gone {
        if let Some(data) = control.data::<GammaData>() {
            if let Ok(mut owned) = data.owns.lock() {
                *owned = false;
            }
        }
        control.failed();
        tracing::debug!(output = name, "gamma control failed: its output is gone");
        let _ = state.backend_data.set_gamma(output, None);
    }
}
