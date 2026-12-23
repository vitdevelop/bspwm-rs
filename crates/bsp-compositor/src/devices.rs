//! Touchpad gestures, touchscreens, graphics tablets and switches: the
//! events the DRM backend's libinput delivers besides keys, buttons and
//! motion, forwarded to clients through `zwp_pointer_gestures_v1`,
//! `wl_touch` and `zwp_tablet_v2`. A gesture some sxhkdrc `gesture:` binding
//! names is the compositor's instead (`crate::hotkeys::gesture`), and a lid
//! or tablet-mode switch runs its `switch:` binding (`crate::hotkeys::switch`).
//! The nested backend has no such devices.
//!
//! bspwm has no counterpart (X11 clients read these devices through XInput
//! themselves); a touch or a tablet-pen tap focuses the window under it,
//! like a click does (`pointer_action::click_to_focus`).

use smithay::backend::input::{
    AbsolutePositionEvent, Device as _, Event, GestureBeginEvent, GestureEndEvent, GesturePinchUpdateEvent, GestureSwipeUpdateEvent,
    InputBackend, InputEvent, ProximityState, Switch, SwitchState, SwitchToggleEvent, TabletToolButtonEvent, TabletToolEvent,
    TabletToolProximityEvent, TabletToolTipEvent, TabletToolTipState, TouchEvent,
};
use bsp_hotkeys::trigger::{GestureEvent, GestureKind};
use smithay::input::pointer::{
    GestureHoldBeginEvent, GestureHoldEndEvent, GesturePinchBeginEvent, GesturePinchEndEvent, GesturePinchUpdateEvent as PinchUpdate,
    GestureSwipeBeginEvent, GestureSwipeEndEvent, GestureSwipeUpdateEvent as SwipeUpdate, MotionEvent,
};
use smithay::input::touch::{DownEvent, MotionEvent as TouchMotion, UpEvent};
use smithay::utils::{Logical, Point, SERIAL_COUNTER};
use smithay::input::tablet::tool::{self, AxisFrame, ProximityInEvent, ProximityOutEvent};
use smithay::input::tablet::{TabletDescriptor, TabletSeatTrait};

use crate::state::{Backend, State};

/// Forwards `event` if it is a gesture, touch or tablet event (a gesture
/// only if `crate::hotkeys::gesture` does not take it), runs the binding of
/// a switch event; returns whether it was one of these.
pub fn process<B: InputBackend, Bd: Backend + 'static>(state: &mut State<Bd>, event: InputEvent<B>) -> bool {
    match event {
        InputEvent::GestureSwipeBegin { event } => {
            if !crate::hotkeys::gesture(state, device_key(&event.device().id()), &GestureEvent::Begin { kind: GestureKind::Swipe, fingers: event.fingers() }) {
                return true;
            }
            let event = GestureSwipeBeginEvent { serial: SERIAL_COUNTER.next_serial(), time: event.time(), fingers: event.fingers() };
            let pointer = state.pointer.clone();
            pointer.gesture_swipe_begin(state, &event);
        }
        InputEvent::GestureSwipeUpdate { event } => {
            if !crate::hotkeys::gesture(state, device_key(&event.device().id()), &GestureEvent::SwipeUpdate { dx: event.delta_x(), dy: event.delta_y() }) {
                return true;
            }
            let event = SwipeUpdate { time: event.time(), delta: event.delta() };
            let pointer = state.pointer.clone();
            pointer.gesture_swipe_update(state, &event);
        }
        InputEvent::GestureSwipeEnd { event } => {
            if !crate::hotkeys::gesture(state, device_key(&event.device().id()), &GestureEvent::End { kind: GestureKind::Swipe, cancelled: event.cancelled() }) {
                return true;
            }
            let event = GestureSwipeEndEvent { serial: SERIAL_COUNTER.next_serial(), time: event.time(), cancelled: event.cancelled() };
            let pointer = state.pointer.clone();
            pointer.gesture_swipe_end(state, &event);
        }
        InputEvent::GesturePinchBegin { event } => {
            if !crate::hotkeys::gesture(state, device_key(&event.device().id()), &GestureEvent::Begin { kind: GestureKind::Pinch, fingers: event.fingers() }) {
                return true;
            }
            let event = GesturePinchBeginEvent { serial: SERIAL_COUNTER.next_serial(), time: event.time(), fingers: event.fingers() };
            let pointer = state.pointer.clone();
            pointer.gesture_pinch_begin(state, &event);
        }
        InputEvent::GesturePinchUpdate { event } => {
            if !crate::hotkeys::gesture(state, device_key(&event.device().id()), &GestureEvent::PinchUpdate { scale: event.scale() }) {
                return true;
            }
            let event = PinchUpdate { time: event.time(), delta: event.delta(), scale: event.scale(), rotation: event.rotation() };
            let pointer = state.pointer.clone();
            pointer.gesture_pinch_update(state, &event);
        }
        InputEvent::GesturePinchEnd { event } => {
            if !crate::hotkeys::gesture(state, device_key(&event.device().id()), &GestureEvent::End { kind: GestureKind::Pinch, cancelled: event.cancelled() }) {
                return true;
            }
            let event = GesturePinchEndEvent { serial: SERIAL_COUNTER.next_serial(), time: event.time(), cancelled: event.cancelled() };
            let pointer = state.pointer.clone();
            pointer.gesture_pinch_end(state, &event);
        }
        InputEvent::GestureHoldBegin { event } => {
            if !crate::hotkeys::gesture(state, device_key(&event.device().id()), &GestureEvent::Begin { kind: GestureKind::Hold, fingers: event.fingers() }) {
                return true;
            }
            let event = GestureHoldBeginEvent { serial: SERIAL_COUNTER.next_serial(), time: event.time(), fingers: event.fingers() };
            let pointer = state.pointer.clone();
            pointer.gesture_hold_begin(state, &event);
        }
        InputEvent::GestureHoldEnd { event } => {
            if !crate::hotkeys::gesture(state, device_key(&event.device().id()), &GestureEvent::End { kind: GestureKind::Hold, cancelled: event.cancelled() }) {
                return true;
            }
            let event = GestureHoldEndEvent { serial: SERIAL_COUNTER.next_serial(), time: event.time(), cancelled: event.cancelled() };
            let pointer = state.pointer.clone();
            pointer.gesture_hold_end(state, &event);
        }
        InputEvent::TouchDown { event } => touch_down::<B, Bd>(state, event),
        InputEvent::TouchMotion { event } => touch_motion::<B, Bd>(state, event),
        InputEvent::TouchUp { event } => {
            if let Some(touch) = state.seat.get_touch() {
                touch.up(state, &UpEvent { slot: event.slot(), serial: SERIAL_COUNTER.next_serial(), time: event.time() });
            }
        }
        InputEvent::TouchFrame { .. } => {
            if let Some(touch) = state.seat.get_touch() {
                touch.frame(state);
            }
        }
        InputEvent::TouchCancel { .. } => {
            if let Some(touch) = state.seat.get_touch() {
                touch.cancel(state);
            }
        }
        InputEvent::TabletToolAxis { event } => tablet_axis::<B, Bd>(state, event),
        InputEvent::TabletToolProximity { event } => tablet_proximity::<B, Bd>(state, event),
        InputEvent::TabletToolTip { event } => tablet_tip::<B, Bd>(state, event),
        InputEvent::TabletToolButton { event } => {
            if let Some(tool) = state.seat.tablet_seat().get_tool(&event.tool()) {
                let (serial, time) = (SERIAL_COUNTER.next_serial(), event.time());
                tool.button(state, &tool::ButtonEvent { serial, button: event.button(), state: event.button_state(), time });
                tool.frame(state, time);
            }
        }
        // libinput also reports a switch that is already on when its device is
        // added (compositor start, session resume): a `switch:lid:on` binding
        // runs then too, see `crate::hotkeys::switch`.
        InputEvent::SwitchToggle { event } => {
            let switch = match event.switch() {
                Some(Switch::Lid) => bsp_hotkeys::trigger::Switch::Lid,
                Some(Switch::TabletMode) => bsp_hotkeys::trigger::Switch::Tablet,
                _ => return true,
            };
            crate::hotkeys::switch(state, switch, event.state() == SwitchState::On);
        }
        _ => return false,
    }
    true
}

/// The opaque key one input device's gestures are tracked under
/// (`TriggerMatcher::feed`): a hash of the device's `Device::id`, libinput's
/// sysname (`event5`), which is unique while the device exists.
#[must_use]
pub fn device_key(id: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    id.hash(&mut hasher);
    hasher.finish()
}

/// Registers a tablet device with the seat (`InputEvent::DeviceAdded`).
pub fn tablet_added<Bd: Backend + 'static>(state: &mut State<Bd>, device: &smithay::reexports::input::Device) {
    let descriptor = TabletDescriptor::from(device);
    state.seat.tablet_seat().add_wp_tablet(&state.display_handle, &descriptor);
}

/// Unregisters a tablet device (`InputEvent::DeviceRemoved`).
pub fn tablet_removed<Bd: Backend + 'static>(state: &mut State<Bd>, device: &smithay::reexports::input::Device) {
    state.seat.tablet_seat().remove_tablet(&TabletDescriptor::from(device));
}

/// Where an absolute-position device (touchscreen, tablet) points on
/// screen: it spans the internal panel (`eDP-*`) if there is one, else the
/// first output.
fn absolute_location<B: InputBackend, Bd: Backend + 'static, E: AbsolutePositionEvent<B>>(
    state: &State<Bd>,
    event: &E,
) -> Option<Point<f64, Logical>> {
    let output = state
        .space
        .outputs()
        .find(|output| output.name().starts_with("eDP"))
        .or_else(|| state.space.outputs().next())?;
    let geometry = state.space.output_geometry(output)?;
    let transform = output.current_transform();
    let size = transform.invert().transform_size(geometry.size);
    Some(transform.transform_point_in(event.position_transformed(size), &size.to_f64()) + geometry.loc.to_f64())
}

/// A tap or pen-down focuses the window under `location`.
fn focus_at<Bd: Backend + 'static>(state: &mut State<Bd>, location: Point<f64, Logical>) {
    let Some((mi, di, node)) = crate::input::window_under(state, location).and_then(|id| crate::input::locate_window(state, id)) else {
        return;
    };
    let already = state.wm.monitors[mi].desktops[di].tree.focus == Some(node) && state.wm.focused_monitor == Some(mi);
    if !already {
        crate::input::set_focus(state, mi, di, node, SERIAL_COUNTER.next_serial());
    }
}

fn touch_down<B: InputBackend, Bd: Backend + 'static>(state: &mut State<Bd>, event: B::TouchDownEvent) {
    let Some(touch) = state.seat.get_touch() else {
        return;
    };
    let Some(location) = absolute_location::<B, Bd, _>(state, &event) else {
        return;
    };
    focus_at(state, location);
    let under = crate::focus::pointer_focus(state, crate::layers::surface_under(state, location));
    touch.down(
        state,
        under,
        &DownEvent { slot: event.slot(), location, serial: SERIAL_COUNTER.next_serial(), time: event.time() },
    );
}

fn touch_motion<B: InputBackend, Bd: Backend + 'static>(state: &mut State<Bd>, event: B::TouchMotionEvent) {
    let Some(touch) = state.seat.get_touch() else {
        return;
    };
    let Some(location) = absolute_location::<B, Bd, _>(state, &event) else {
        return;
    };
    let under = crate::focus::pointer_focus(state, crate::layers::surface_under(state, location));
    touch.motion(state, under, &TouchMotion { slot: event.slot(), location, time: event.time() });
}

/// The axes `$event` changed (its four event types share the methods, not a trait).
macro_rules! axes {
    ($event:expr) => {
        AxisFrame {
            pressure: $event.pressure_has_changed().then(|| $event.pressure()),
            distance: $event.distance_has_changed().then(|| $event.distance()),
            tilt: $event.tilt_has_changed().then(|| $event.tilt()),
            rotation: $event.rotation_has_changed().then(|| $event.rotation()),
            slider: $event.slider_has_changed().then(|| $event.slider_position()),
            wheel: $event.wheel_has_changed().then(|| ($event.wheel_delta(), $event.wheel_delta_discrete())),
        }
    };
}

fn tablet_axis<B: InputBackend, Bd: Backend + 'static>(state: &mut State<Bd>, event: B::TabletToolAxisEvent) {
    let Some(location) = absolute_location::<B, Bd, _>(state, &event) else {
        return;
    };
    let time = event.time();
    let under = crate::layers::surface_under(state, location);
    let pointer = state.pointer.clone();
    let focus = crate::focus::pointer_focus(state, under.clone());
    pointer.motion(state, focus, &MotionEvent { location, serial: SERIAL_COUNTER.next_serial(), time });
    if let Some(tool) = state.seat.tablet_seat().get_tool(&event.tool()) {
        tool.axis(state, axes!(event));
        tool.motion(state, under, &tool::MotionEvent { location, serial: SERIAL_COUNTER.next_serial(), time });
        tool.frame(state, time);
    }
    pointer.frame(state);
    state.backend_data.queue_redraw();
}

/// A pen came near the tablet or left it. Leaving is always passed on, also
/// when no output is left to point at: Smithay deadlocks when a tool it still
/// has near a tablet comes near one (`TabletToolHandle::proximity_in` calls
/// `proximity_out_impl` with its own lock held).
fn tablet_proximity<B: InputBackend, Bd: Backend + 'static>(state: &mut State<Bd>, event: B::TabletToolProximityEvent) {
    let time = event.time();
    let tablet_seat = state.seat.tablet_seat();
    let leave = |state: &mut State<Bd>| {
        if let Some(tool) = tablet_seat.get_tool(&event.tool()).filter(|tool| tool.current_tablet().is_some()) {
            tool.proximity_out(state, &ProximityOutEvent { serial: SERIAL_COUNTER.next_serial(), time });
            tool.frame(state, time);
        }
    };
    // For a tool that comes near, this is only a leave that never arrived.
    leave(state);
    let Some(location) = absolute_location::<B, Bd, _>(state, &event) else {
        return;
    };
    let dh = state.display_handle.clone();
    let under = crate::layers::surface_under(state, location);
    let pointer = state.pointer.clone();
    let focus = crate::focus::pointer_focus(state, under.clone());
    pointer.motion(state, focus, &MotionEvent { location, serial: SERIAL_COUNTER.next_serial(), time });
    pointer.frame(state);
    if event.state() == ProximityState::In {
        let tool = match tablet_seat.get_tool(&event.tool()) {
            Some(tool) => tool,
            None => tablet_seat.add_wp_tool(state, &dh, &event.tool()),
        };
        if let Some(tablet) = tablet_seat.get_tablet(&TabletDescriptor::from(&event.device())) {
            let serial = SERIAL_COUNTER.next_serial();
            tool.proximity_in(state, under, tablet, &ProximityInEvent { location, axis: Some(axes!(event)), serial, time });
            tool.frame(state, time);
        }
    }
    state.backend_data.queue_redraw();
}

fn tablet_tip<B: InputBackend, Bd: Backend + 'static>(state: &mut State<Bd>, event: B::TabletToolTipEvent) {
    let Some(tool) = state.seat.tablet_seat().get_tool(&event.tool()) else {
        return;
    };
    let (serial, time) = (SERIAL_COUNTER.next_serial(), event.time());
    match event.tip_state() {
        TabletToolTipState::Down => {
            tool.down(state, &tool::DownEvent { serial, time });
            let location = state.pointer.current_location();
            focus_at(state, location);
        }
        TabletToolTipState::Up => tool.up(state, &tool::UpEvent { serial, time }),
    }
    tool.frame(state, time);
}
