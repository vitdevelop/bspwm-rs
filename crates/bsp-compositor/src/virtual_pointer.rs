//! `wlr-virtual-pointer-v1`: lets a program inject pointer motion, buttons
//! and scrolling (`wayvnc` remote control, `wlrctl`, test tooling).
//!
//! Events go to the same seat as a physical mouse — through
//! `crate::input::pointer_motion_to`/`deliver_button` — so click-to-focus
//! and `pointer_action` bindings see them exactly like real input. Only
//! privileged clients (not sandboxed, `crate::state::is_privileged`) see
//! the global.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use smithay::backend::input::{Axis, AxisSource, InputTime};
use smithay::input::pointer::AxisFrame;
use smithay::reexports::wayland_server::protocol::wl_pointer;
use smithay::reexports::wayland_server::{Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum};
use wayland_protocols_wlr::virtual_pointer::v1::server::{
    zwlr_virtual_pointer_manager_v1::{self, ZwlrVirtualPointerManagerV1},
    zwlr_virtual_pointer_v1::{self, ZwlrVirtualPointerV1},
};

use crate::cursor_hide::ButtonSource;
use crate::state::{Backend, State};

/// Numbers virtual pointers for [`ButtonSource::Virtual`].
static NEXT_ID: AtomicU64 = AtomicU64::new(0);

/// One virtual pointer: scroll events accumulated until the client's
/// `frame` request, and what it is.
pub struct PointerData {
    inner: Mutex<Pending>,
    /// The output absolute motion maps onto (`create_virtual_pointer_with_output`).
    output: Option<smithay::output::Output>,
    /// Which source its buttons are held under (`crate::cursor_hide::HeldButtons`).
    source: ButtonSource,
}

impl PointerData {
    fn new(output: Option<smithay::output::Output>) -> Self {
        PointerData {
            inner: Mutex::default(),
            output,
            source: ButtonSource::Virtual(NEXT_ID.fetch_add(1, Ordering::Relaxed)),
        }
    }
}

#[derive(Default)]
struct Pending {
    time: u32,
    source: Option<AxisSource>,
    /// `(axis, value, discrete steps, stopped)`, at most one per axis.
    axes: Vec<(Axis, f64, Option<i32>, bool)>,
}

impl Pending {
    /// Adds one axis event. Events on an axis already seen merge the way
    /// `AxisFrame` combines them (values add up, the last discrete count
    /// wins, a stop stays), so a client that never sends `frame` cannot
    /// grow the list.
    fn add(&mut self, time: u32, axis: Axis, value: f64, discrete: Option<i32>, stopped: bool) {
        self.time = time;
        match self.axes.iter_mut().find(|(a, ..)| *a == axis) {
            Some(entry) => {
                entry.1 += value;
                entry.2 = discrete.or(entry.2);
                entry.3 |= stopped;
            }
            None => self.axes.push((axis, value, discrete, stopped)),
        }
    }
}

fn axis_of(axis: WEnum<wl_pointer::Axis>) -> Option<Axis> {
    match axis {
        WEnum::Value(wl_pointer::Axis::VerticalScroll) => Some(Axis::Vertical),
        WEnum::Value(wl_pointer::Axis::HorizontalScroll) => Some(Axis::Horizontal),
        _ => None,
    }
}

impl<Bd: Backend + 'static> GlobalDispatch<ZwlrVirtualPointerManagerV1, (), State<Bd>> for State<Bd> {
    fn can_view(client: Client, _: &()) -> bool {
        crate::state::is_privileged(&client)
    }

    fn bind(
        _state: &mut State<Bd>,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<ZwlrVirtualPointerManagerV1>,
        _: &(),
        data_init: &mut DataInit<'_, State<Bd>>,
    ) {
        data_init.init(resource, ());
    }
}

impl<Bd: Backend + 'static> Dispatch<ZwlrVirtualPointerManagerV1, (), State<Bd>> for State<Bd> {
    fn request(
        _state: &mut State<Bd>,
        _client: &Client,
        _manager: &ZwlrVirtualPointerManagerV1,
        request: zwlr_virtual_pointer_manager_v1::Request,
        _: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, State<Bd>>,
    ) {
        use zwlr_virtual_pointer_manager_v1::Request;
        match request {
            Request::CreateVirtualPointer { id, .. } => {
                data_init.init(id, PointerData::new(None));
            }
            Request::CreateVirtualPointerWithOutput { output, id, .. } => {
                let output = output.as_ref().and_then(smithay::output::Output::from_resource);
                data_init.init(id, PointerData::new(output));
            }
            _ => {}
        }
    }
}

impl<Bd: Backend + 'static> Dispatch<ZwlrVirtualPointerV1, PointerData, State<Bd>> for State<Bd> {
    fn request(
        state: &mut State<Bd>,
        _client: &Client,
        pointer: &ZwlrVirtualPointerV1,
        request: zwlr_virtual_pointer_v1::Request,
        data: &PointerData,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, State<Bd>>,
    ) {
        use zwlr_virtual_pointer_v1::Request;
        tracing::trace!(?request, "virtual pointer request");
        match &request {
            Request::Motion { .. }
            | Request::MotionAbsolute { .. }
            | Request::Axis { .. }
            | Request::AxisDiscrete { .. }
            | Request::AxisStop { .. } => crate::cursor_hide::pointer_activity(state),
            _ => {}
        }
        match request {
            Request::Motion { time, dx, dy } => {
                let delta = smithay::utils::Point::from((dx, dy));
                crate::constraints::relative_motion(state, delta, delta, InputTime::from_millis(time));
            }
            Request::MotionAbsolute { time, x, y, x_extent, y_extent } => {
                if x_extent == 0 || y_extent == 0 {
                    return;
                }
                // Onto the chosen output, else the whole layout.
                let area = data
                    .output
                    .as_ref()
                    .and_then(|o| state.space.output_geometry(o))
                    .map(|g| g.to_f64())
                    .unwrap_or_else(|| crate::input::outputs_bounds(state));
                let location = (
                    area.loc.x + area.size.w * (x.min(x_extent) as f64 / x_extent as f64),
                    area.loc.y + area.size.h * (y.min(y_extent) as f64 / y_extent as f64),
                )
                    .into();
                tracing::debug!(?location, area = ?area, "virtual pointer: absolute motion");
                crate::input::pointer_motion_to(state, location, InputTime::from_millis(time));
                crate::input::focus_follows_pointer(state);
            }
            Request::Button { time, button, state: WEnum::Value(button_state) } => {
                // The seat sees it only when it changes whether any source
                // holds the button (`cursor_hide::HeldButtons::set`).
                let pressed = button_state == wl_pointer::ButtonState::Pressed;
                if crate::cursor_hide::button(state, data.source, button, pressed) {
                    crate::input::deliver_button(state, button, button_state, InputTime::from_millis(time));
                }
            }
            Request::Axis { time, axis, value } => {
                let Some(axis) = axis_of(axis) else {
                    pointer.post_error(zwlr_virtual_pointer_v1::Error::InvalidAxis, "invalid axis");
                    return;
                };
                if let Ok(mut pending) = data.inner.lock() {
                    pending.add(time, axis, value, None, false);
                }
            }
            Request::AxisDiscrete { time, axis, value, discrete } => {
                let Some(axis) = axis_of(axis) else {
                    pointer.post_error(zwlr_virtual_pointer_v1::Error::InvalidAxis, "invalid axis");
                    return;
                };
                if let Ok(mut pending) = data.inner.lock() {
                    pending.add(time, axis, value, Some(discrete), false);
                }
            }
            Request::AxisStop { time, axis } => {
                let Some(axis) = axis_of(axis) else {
                    pointer.post_error(zwlr_virtual_pointer_v1::Error::InvalidAxis, "invalid axis");
                    return;
                };
                if let Ok(mut pending) = data.inner.lock() {
                    pending.add(time, axis, 0.0, None, true);
                }
            }
            Request::AxisSource { axis_source } => {
                let source = match axis_source {
                    WEnum::Value(wl_pointer::AxisSource::Wheel) => Some(AxisSource::Wheel),
                    WEnum::Value(wl_pointer::AxisSource::Finger) => Some(AxisSource::Finger),
                    WEnum::Value(wl_pointer::AxisSource::Continuous) => Some(AxisSource::Continuous),
                    WEnum::Value(wl_pointer::AxisSource::WheelTilt) => Some(AxisSource::WheelTilt),
                    _ => None,
                };
                match (source, data.inner.lock()) {
                    (Some(source), Ok(mut pending)) => pending.source = Some(source),
                    (None, _) => pointer.post_error(zwlr_virtual_pointer_v1::Error::InvalidAxisSource, "invalid axis source"),
                    _ => {}
                }
            }
            Request::Frame => {
                let pending = match data.inner.lock() {
                    Ok(mut pending) => std::mem::take(&mut *pending),
                    Err(_) => return,
                };
                if pending.axes.is_empty() {
                    return;
                }
                let mut frame = AxisFrame::new(InputTime::from_millis(pending.time));
                if let Some(source) = pending.source {
                    frame = frame.source(source);
                }
                for (axis, value, discrete, stopped) in pending.axes {
                    frame = frame.value(axis, value);
                    if let Some(steps) = discrete {
                        frame = frame.v120(axis, steps.saturating_mul(120));
                    }
                    if stopped {
                        frame = frame.stop(axis);
                    }
                }
                let seat_pointer = state.pointer.clone();
                seat_pointer.axis(state, frame);
                seat_pointer.frame(state);
            }
            _ => {}
        }
    }

    /// The client is gone (killed, or sent `destroy`) with buttons still
    /// down: forgets them, and releases on the seat's pointer those no
    /// other source (a physical mouse, another virtual pointer) still
    /// holds, so no button stays pressed that nobody can release, and a
    /// physical drag on the same button goes on
    /// (`crate::cursor_hide::HeldButtons::remove_source`).
    fn destroyed(state: &mut State<Bd>, _client: smithay::reexports::wayland_server::backend::ClientId, _pointer: &ZwlrVirtualPointerV1, data: &PointerData) {
        let release = crate::cursor_hide::source_gone(state, data.source);
        for button in release {
            crate::input::deliver_button(state, button, wl_pointer::ButtonState::Released, InputTime::now());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn axis_events_without_a_frame_merge_per_axis() {
        let mut pending = Pending::default();
        for _ in 0..1000 {
            pending.add(1, Axis::Vertical, 1.0, Some(1), false);
            pending.add(2, Axis::Horizontal, 0.5, None, false);
        }
        pending.add(3, Axis::Vertical, 0.0, None, true);
        assert_eq!(pending.axes.len(), 2);
        assert_eq!(pending.time, 3);
        assert_eq!(pending.axes[0], (Axis::Vertical, 1000.0, Some(1), true));
        assert_eq!(pending.axes[1], (Axis::Horizontal, 500.0, None, false));
    }
}
