//! Forwarding winit input events to the Wayland seat, and click-to-focus.
//!
//! Every keyboard event is checked against the hardcoded emergency quit
//! key first, then matched against `bsp-hotkeys`' chord matcher
//! (`crate::hotkeys::filter`) before it would otherwise reach the
//! focused client. Ctrl+Alt+F1–F12 (TTY switch, `docs/design.md`'s
//! Reliability section) is a real DRM/libseat session concept the nested
//! winit backend has nothing to switch *to*: [`vt_switch_target`] only
//! classifies the key, and `crate::udev_backend` acts on it.

use smithay::backend::input::{
    InputTime,
    Axis, AxisSource, Event, InputBackend, InputEvent, KeyState, KeyboardKeyEvent,
    PointerAxisEvent, PointerButtonEvent, PointerMotionAbsoluteEvent,
};
use smithay::input::keyboard::{KeysymHandle, ModifiersState};
use smithay::input::pointer::{AxisFrame, ButtonEvent, MotionEvent};
use smithay::output::Output;
use smithay::reexports::wayland_server::protocol::wl_pointer;
use smithay::utils::SERIAL_COUNTER;
use smithay::wayland::seat::WaylandFocus;

use bsp_core::id::NodeId;

use crate::state::{Backend, State};

/// Handles one winit-sourced input event.
///
/// `nested`-only in practice (`crate::udev_backend::process_input_event`
/// is the `real`-backend sibling, `docs/bsp-compositor.md` The hardware backend
/// progress) — this module itself stays unconditionally compiled, since
/// its `on_pointer_button`/`on_pointer_axis` are shared by both
/// backends, so a `real`-only build would otherwise warn on this
/// function specifically as unreachable dead code.
#[cfg_attr(not(feature = "nested"), allow(dead_code))]
pub fn process_input_event<B: InputBackend, Bd: Backend + 'static>(
    state: &mut State<Bd>,
    event: InputEvent<B>,
    output: &Output,
) {
    // A key or click right after a command goes to what the command left
    // focused and shown.
    crate::shell::run_deferred_sync(state);
    crate::protocols::notify_activity(state);
    crate::cursor_hide::on_input_event(state, &event);
    match event {
        InputEvent::Keyboard { event } => {
            let keycode = event.key_code();
            let key_state = event.state();
            let pressed = key_state == KeyState::Pressed;
            let serial = SERIAL_COUNTER.next_serial();
            let time = Event::time(&event);
            let Some(keyboard) = state.seat.get_keyboard() else {
                return;
            };
            let mut typed = false;
            // A program typing through a virtual keyboard may have left its keymap.
            crate::virtual_keyboard::restore_seat_keymap(state);
            keyboard.input::<(), _>(
                state,
                keycode,
                key_state,
                serial,
                time,
                |data, mods, sym| {
                    typed = pressed && !is_modifier_key(&sym);
                    if is_emergency_quit(mods, &sym, pressed) {
                        data.running = false;
                        // Its release is withheld too (`route::Pairing::swallow`).
                        data.hotkey_keys.swallow(sym.raw_code().raw());
                        return smithay::input::keyboard::FilterResult::Intercept(());
                    }
                    crate::hotkeys::filter(data, mods, sym, pressed)
                },
            );
            crate::cursor_hide::key_pressed(state, typed);
        }
        InputEvent::PointerMotionAbsolute { event } => {
            on_pointer_motion_absolute(state, event, output)
        }
        InputEvent::PointerButton { event } => on_pointer_button(state, event),
        InputEvent::PointerAxis { event } => on_pointer_axis(state, event),
        _ => {}
    }
}

/// Whether a key is a bare modifier (it does not hide the cursor).
pub(crate) fn is_modifier_key(keysym: &KeysymHandle<'_>) -> bool {
    keysym.raw_syms().iter().chain(std::iter::once(&keysym.modified_sym())).any(|s| crate::cursor_hide::is_modifier_keysym(s.raw()))
}

/// `Ctrl+Alt+Shift+Escape`: quits `bspwm-rs` unconditionally.
///
/// `docs/design.md`'s Reliability section: a broken or missing hotkey
/// config must never lock the user in, so this is checked directly
/// against the seat's live modifier state and the key's base keysym —
/// entirely independent of `bsp-hotkeys`/sxhkdrc, before its matcher
/// ever sees the event (a compositor with no separate display server
/// to fall back to needs its own escape hatch; bspwm, running under
/// X11, has no equivalent need).
///
/// Matches on `raw_syms()` (the level-0, unshifted symbol) rather than
/// `modified_sym()` for the same reason `crate::hotkeys::filter` does:
/// held modifiers are compared separately, not folded into the symbol
/// itself.
pub(crate) fn is_emergency_quit(mods: &ModifiersState, keysym: &KeysymHandle<'_>, pressed: bool) -> bool {
    pressed
        && mods.ctrl
        && mods.alt
        && mods.shift
        && keysym.raw_syms().first().copied()
            == Some(xkbcommon::xkb::Keysym::new(
                xkbcommon::xkb::keysyms::KEY_Escape,
            ))
}

/// The VT number (1–12) a `Ctrl+Alt+F<n>` press asks to switch to, if
/// `keysym` is a match and `pressed`.
///
/// bspwm-rs's own emergency key (real bspwm runs under X11, where the
/// kernel/X server handle VT switching). Accepts both plain `F1`–`F12`
/// (the keysym before xkb's `Ctrl+Alt+Fn` → `XF86Switch_VT_n` remap)
/// and the `XF86Switch_VT_1`–`12` keysyms themselves, since which one
/// the layout reports depends on the xkb options in use.
#[cfg_attr(not(feature = "real"), allow(dead_code))]
pub(crate) fn vt_switch_target(mods: &ModifiersState, keysym: &KeysymHandle<'_>, pressed: bool) -> Option<i32> {
    if !pressed || !mods.ctrl || !mods.alt {
        return None;
    }
    keysym.raw_syms().iter().chain(std::iter::once(&keysym.modified_sym())).find_map(|s| vt_for_keysym(s.raw()))
}

/// Maps a raw keysym value to a VT number: `XK_F1..XK_F12` or
/// `XF86XK_Switch_VT_1..12`.
#[cfg_attr(not(feature = "real"), allow(dead_code))]
pub(crate) fn vt_for_keysym(raw: u32) -> Option<i32> {
    const F1: u32 = 0xffbe;
    const SWITCH_VT_1: u32 = 0x1008fe01;
    match raw {
        F1..=0xffc9 => Some((raw - F1) as i32 + 1),
        SWITCH_VT_1..=0x1008fe0c => Some((raw - SWITCH_VT_1) as i32 + 1),
        _ => None,
    }
}

#[cfg_attr(not(feature = "nested"), allow(dead_code))]
fn on_pointer_motion_absolute<B: InputBackend, Bd: Backend + 'static>(
    state: &mut State<Bd>,
    event: impl PointerMotionAbsoluteEvent<B>,
    output: &Output,
) {
    let Some(output_geo) = state.space.output_geometry(output) else {
        return;
    };
    let pos = event.position_transformed(output_geo.size) + output_geo.loc.to_f64();
    let serial = SERIAL_COUNTER.next_serial();

    let under = crate::focus::pointer_focus(state, crate::layers::surface_under(state, pos));
    let pointer = state.pointer.clone();
    pointer.motion(
        state,
        under,
        &MotionEvent {
            location: pos,
            serial,
            time: event.time(),
        },
    );
    pointer.frame(state);
    crate::toplevel_drag::follow(state);
    focus_follows_pointer(state);
}

pub(crate) fn on_pointer_button<B: InputBackend, Bd: Backend + 'static>(
    state: &mut State<Bd>,
    event: impl PointerButtonEvent<B>,
) {
    // A virtual pointer may hold the same button: the seat sees a press or
    // a release only when it changes whether anyone holds it.
    let pressed = event.state() == smithay::backend::input::ButtonState::Pressed;
    if !crate::cursor_hide::button(state, crate::cursor_hide::ButtonSource::Physical, event.button_code(), pressed) {
        return;
    }
    deliver_button(
        state,
        event.button_code(),
        wl_pointer::ButtonState::from(event.state()),
        event.time(),
    );
}

/// A pointer button changed state, from whatever source (a real device,
/// or `zwlr_virtual_pointer_v1`): sxhkdrc `buttonN` bindings first
/// (`crate::hotkeys::button`), then click-to-focus and pointer bindings,
/// then the focused client.
pub(crate) fn deliver_button<Bd: Backend + 'static>(
    state: &mut State<Bd>,
    button: u32,
    button_state: wl_pointer::ButtonState,
    time: InputTime,
) {
    let serial = SERIAL_COUNTER.next_serial();
    let locked = state.protocols.session_lock.locked;
    tracing::debug!(button, ?button_state, layer = ?state.pointer.current_focus().and_then(|s| crate::layers::namespace_of(state, &s)), "pointer button");

    // An sxhkdrc binding took the button: neither the pointer actions nor
    // the client see the press, nor (whatever happens meanwhile) its
    // release. The release is not handed to a drag grab either: the grab
    // never saw the press.
    let hotkey_press = button_state == wl_pointer::ButtonState::Pressed;
    if crate::hotkeys::button(state, button, hotkey_press) == bsp_hotkeys::route::Route::Swallow {
        if hotkey_press {
            state.swallowed_buttons.insert(button);
        } else {
            state.swallowed_buttons.remove(&button);
        }
        return;
    }

    // `crate::pointer_action::on_button_press` covers both click-to-focus
    // and `pointer_modifier`-held drag bindings, and decides whether
    // this press should still reach the client afterward — see its own
    // doc comment for why a press matching neither is always forwarded
    // untouched, same as bspwm's un-grabbed default.
    let pressed = button_state == wl_pointer::ButtonState::Pressed && !locked;
    if pressed {
        let hit = state.pointer.current_focus();
        crate::shell::dismiss_grabbed_popups(state, hit.as_deref());
    }
    let on_layer = pressed
        && state
            .pointer
            .current_focus()
            .is_some_and(|surface| crate::layers::focus_on_click(state, &surface, serial));
    if pressed && !on_layer && !crate::pointer_action::on_button_press(state, button, serial, time) {
        state.swallowed_buttons.insert(button);
        return;
    }
    // The release of a swallowed press goes nowhere either, unless a drag grab
    // owns it (the grab ends on it).
    if button_state == wl_pointer::ButtonState::Released && state.swallowed_buttons.remove(&button) && !state.pointer.is_grabbed() {
        return;
    }

    let Ok(wire_state) = button_state.try_into() else {
        return;
    };
    let pointer = state.pointer.clone();
    pointer.button(
        state,
        &ButtonEvent {
            button,
            state: wire_state,
            serial,
            time,
        },
    );
    pointer.frame(state);
}

pub(crate) fn on_pointer_axis<B: InputBackend, Bd: Backend + 'static>(
    state: &mut State<Bd>,
    event: impl PointerAxisEvent<B>,
) {
    // `bspc input DEVICE --scroll-factor F`, looked up by the device's
    // `Device::id()` (libinput's sysname) only when one is set anywhere;
    // the device's leftover fraction of a v120 step carries over.
    let key = state
        .adapter
        .hw
        .input
        .has_scroll_factor()
        .then(|| smithay::backend::input::Device::id(&Event::device(&event)));
    let mut amounts = |axis: Axis| {
        let value = event
            .amount(axis)
            .unwrap_or_else(|| event.amount_v120(axis).unwrap_or(0.0) * 15.0 / 120.0);
        let v120 = event.amount_v120(axis);
        match &key {
            Some(key) => state.adapter.hw.input.scale_axis(key, axis == Axis::Vertical, value, v120),
            None => (value, v120),
        }
    };
    let (horizontal, horizontal_v120) = amounts(Axis::Horizontal);
    let (vertical, vertical_v120) = amounts(Axis::Vertical);
    // Wheel notches bound in sxhkdrc (`button4`..`button7`) do not scroll.
    let (keep_horizontal, keep_vertical) = crate::hotkeys::wheel(
        state,
        event.source(),
        event.amount_v120(Axis::Horizontal),
        event.amount_v120(Axis::Vertical),
    );
    let horizontal = if keep_horizontal { horizontal } else { 0.0 };
    let vertical = if keep_vertical { vertical } else { 0.0 };
    let finger = event.source() == AxisSource::Finger;
    let stop_horizontal = keep_horizontal && finger && event.amount(Axis::Horizontal) == Some(0.0);
    let stop_vertical = keep_vertical && finger && event.amount(Axis::Vertical) == Some(0.0);
    // `wl_pointer.axis_source` (and a frame) must come with an axis event or
    // a stop: a wheel binding that took the only axis there was leaves
    // nothing to send.
    if !axis_frame_carries(horizontal, vertical, stop_horizontal, stop_vertical) {
        return;
    }

    let mut frame = AxisFrame::new(event.time()).source(event.source());
    if horizontal != 0.0 {
        frame = frame
            .relative_direction(Axis::Horizontal, event.relative_direction(Axis::Horizontal))
            .value(Axis::Horizontal, horizontal);
        if let Some(discrete) = horizontal_v120 {
            frame = frame.v120(Axis::Horizontal, discrete as i32);
        }
    }
    if vertical != 0.0 {
        frame = frame
            .relative_direction(Axis::Vertical, event.relative_direction(Axis::Vertical))
            .value(Axis::Vertical, vertical);
        if let Some(discrete) = vertical_v120 {
            frame = frame.v120(Axis::Vertical, discrete as i32);
        }
    }
    if stop_horizontal {
        frame = frame.stop(Axis::Horizontal);
    }
    if stop_vertical {
        frame = frame.stop(Axis::Vertical);
    }
    let pointer = state.pointer.clone();
    pointer.axis(state, frame);
    pointer.frame(state);
}

/// Whether an axis frame has anything to send: a non-zero value on a kept
/// axis (a v120 step is only ever sent with its axis's value), or a stop.
/// A frame with only its `axis_source` would break `wl_pointer`'s rule that
/// a source comes with an axis event.
fn axis_frame_carries(horizontal: f64, vertical: f64, stop_horizontal: bool, stop_vertical: bool) -> bool {
    horizontal != 0.0 || vertical != 0.0 || stop_horizontal || stop_vertical
}

/// Makes the seat's keyboard focus follow `bsp-core`'s focus after a
/// command changed it (`bspc desktop -f`, `bspc node -f`, closing the
/// focused window …): the focused desktop's focused node's window, or no
/// focus at all if there is none. A layer surface holding keyboard focus
/// (a launcher, a lock screen) is left alone.
pub(crate) fn sync_keyboard_focus<Bd: Backend + 'static>(state: &mut State<Bd>) {
    let Some(keyboard) = state.seat.get_keyboard() else {
        return;
    };
    let current = keyboard.current_focus();
    if state.protocols.session_lock.locked {
        // Locked: only the lock surface may have the keyboard. Anything that
        // moved it (a window mapped behind the lock, an app activating itself)
        // is undone here; a window closing after taking it left it on nothing,
        // and swaylock never got another key.
        let wanted = crate::session_lock::keyboard_target(state);
        if wanted.is_some() && wanted != current {
            tracing::info!("keyboard focus returns to the lock surface");
            keyboard.set_focus(state, wanted, SERIAL_COUNTER.next_serial());
        }
        return;
    }
    if exclusive_layer_has_keyboard(state, current.as_ref()) {
        return;
    }
    // So is the popup of an X11 program that grabbed the keyboard.
    if let Some(target) = crate::xwayland::grab_target(state) {
        if current.as_ref() != Some(&target) {
            keyboard.set_focus(state, Some(target), SERIAL_COUNTER.next_serial());
        }
        return;
    }
    // A desktop with windows but no focused node (its focus was cleared)
    // gets its most recent window back.
    if let Some((mi, di)) = state
        .wm
        .focused_monitor
        .and_then(|mi| state.wm.monitors.get(mi).and_then(|m| m.focused).map(|di| (mi, di)))
    {
        state.wm.refocus_after_removal(mi, di);
    }
    let wanted = state
        .wm
        .focused_monitor
        .and_then(|mi| state.wm.monitors.get(mi))
        .and_then(|m| m.focused.and_then(|di| m.desktops.get(di)))
        .and_then(|d| d.tree.focus.map(|f| d.tree.node(f)))
        .filter(|node| !node.hidden)
        .and_then(|node| node.client.as_ref())
        .and_then(|client| state.adapter.window(client.window).cloned())
        .and_then(|window| crate::focus::focus_target_of(&window));
    if wanted != current {
        tracing::debug!("keyboard focus follows the focused node");
        match wanted {
            Some(target) => keyboard.set_focus(state, Some(target), SERIAL_COUNTER.next_serial()),
            None => clear_keyboard_focus(state),
        }
    }
}

/// Takes the keyboard away from whatever has it.
///
/// Smithay reports a new focus (`SeatHandler::focus_changed`) but not the loss
/// of it, so what has to know is told here: an open X11 launcher got its keys
/// through the X11 window that lost the focus, and may need them itself now.
pub(crate) fn clear_keyboard_focus<Bd: Backend + 'static>(state: &mut State<Bd>) {
    let Some(keyboard) = state.seat.get_keyboard() else {
        return;
    };
    keyboard.set_focus(state, None, SERIAL_COUNTER.next_serial());
    crate::xwayland::keyboard_focus_changed(state, None);
}

/// Whether `current` (the keyboard's focus) is a live layer surface with
/// exclusive keyboard interactivity (a launcher such as fuzzel): it keeps the
/// keyboard until it goes away (`layer_destroyed` then calls
/// [`sync_keyboard_focus`]). A clicked `on_demand` panel such as waybar does
/// not keep it: focus returns to the tree's.
fn exclusive_layer_has_keyboard<Bd: Backend + 'static>(state: &State<Bd>, current: Option<&crate::focus::FocusTarget>) -> bool {
    // A destroyed surface owns nothing: without the `alive()` check a closed
    // launcher kept the keyboard for good.
    current.and_then(|t| t.wl_surface()).is_some_and(|surface| {
        smithay::reexports::wayland_server::Resource::is_alive(&*surface) && crate::layers::holds_exclusive_focus(state, &surface)
    })
}

/// Whether a launcher keeps the keyboard from the windows: an exclusive layer
/// surface, or the popup of an X11 program that grabbed it.
fn popup_has_keyboard<Bd: Backend + 'static>(state: &State<Bd>, current: Option<&crate::focus::FocusTarget>) -> bool {
    exclusive_layer_has_keyboard(state, current) || crate::xwayland::grab_target(state).is_some()
}

/// Warps the pointer to `location` (global logical coordinates) and tells
/// the surface under it — the motion half shared by absolute devices and
/// `zwlr_virtual_pointer_v1` (real relative motion, which also sends
/// `relative_motion`, has its own path in `crate::udev_backend`), and by the
/// compositor's own re-targeting and warps.
///
/// It does not apply `focus_follows_pointer`: bspwm changes focus only on real
/// pointer motion (`src/events.c` `motion_notify()`; `enter_notify()` caused
/// by a window appearing under a resting pointer only arms the motion
/// recorder). Callers moving the pointer for a device call
/// [`focus_follows_pointer`] themselves.
pub(crate) fn pointer_motion_to<Bd: Backend + 'static>(
    state: &mut State<Bd>,
    location: smithay::utils::Point<f64, smithay::utils::Logical>,
    time: InputTime,
) {
    let serial = SERIAL_COUNTER.next_serial();
    let under = crate::focus::pointer_focus(state, crate::layers::surface_under(state, location));
    tracing::trace!(?location, has_surface = under.is_some(), "pointer_motion_to");
    let pointer = state.pointer.clone();
    pointer.motion(state, under, &MotionEvent { location, serial, time });
    pointer.frame(state);
    crate::constraints::update(state);
    crate::toplevel_drag::follow(state);
    state.backend_data.queue_redraw();
}

/// `focus_follows_pointer`: focus the managed window the pointer has moved
/// onto, or, over an empty stretch of another monitor, that monitor. Not while a
/// button is held (a drag), a session is locked, or a panel or launcher has the
/// pointer.
///
/// bspwm: `src/events.c` `enter_notify()` / `motion_notify()`.
pub(crate) fn focus_follows_pointer<Bd: Backend + 'static>(state: &mut State<Bd>) {
    if !state.wm.settings.focus_follows_pointer || state.pointer.is_grabbed() || state.protocols.session_lock.locked {
        return;
    }
    if let Some(surface) = state.pointer.current_focus() {
        if crate::layers::namespace_of(state, &surface).is_some() {
            return;
        }
    }
    let location = state.pointer.current_location();
    let serial = SERIAL_COUNTER.next_serial();
    match state.space.element_under(location).map(|(w, _)| w.clone()) {
        Some(window) => {
            let Some((mi, di, node)) = state.adapter.id_of(&window).and_then(|id| locate_window(state, id)) else {
                return;
            };
            let focused = state.wm.focused_monitor == Some(mi)
                && state.wm.monitors[mi].focused == Some(di)
                && state.wm.monitors[mi].desktops[di].tree.focus == Some(node);
            if !focused {
                set_focus(state, mi, di, node, serial);
            }
        }
        None => {
            let Some(name) = state.space.output_under(location).next().map(|o| o.name()) else {
                return;
            };
            let Some(mi) = state.wm.monitors.iter().position(|m| m.name == name) else {
                return;
            };
            if state.wm.focused_monitor != Some(mi) {
                let Some(di) = state.wm.monitors[mi].focused else {
                    return;
                };
                let dst = bsp_ipc::exec::Coordinates { monitor: mi, desktop: di, node: None };
                crate::ipc::with_ops(state, |ctx, events| bsp_ipc::exec::focus_node(ctx, dst, events));
            }
        }
    }
}

/// What has focus: the focused monitor and its shown desktop and node.
pub(crate) type FocusKey = Option<(usize, usize, Option<NodeId>)>;

/// The current [`FocusKey`].
pub(crate) fn focus_key<Bd: Backend + 'static>(state: &State<Bd>) -> FocusKey {
    let mi = state.wm.focused_monitor?;
    let di = state.wm.monitors[mi].focused?;
    Some((mi, di, state.wm.monitors[mi].desktops[di].tree.focus))
}

/// `pointer_follows_focus` / `pointer_follows_monitor`: after a command moved
/// the focus from `before`, put the pointer at the centre of the newly focused
/// window, or, when only the monitor changed, of that monitor.
///
/// bspwm: `src/tree.c` `focus_node()`'s `center_pointer()` calls.
pub(crate) fn warp_pointer_for_focus<Bd: Backend + 'static>(state: &mut State<Bd>, before: FocusKey) {
    debug_assert!(!crate::pointer_action::in_grab_callback(), "moving the pointer inside a grab callback deadlocks");
    let settings = &state.wm.settings;
    if !settings.pointer_follows_focus && !settings.pointer_follows_monitor {
        return;
    }
    let after = focus_key(state);
    let (Some(before_key), Some((mi, di, node))) = (before, after) else {
        return;
    };
    let mut target = None;
    if before_key.0 != mi && settings.pointer_follows_monitor {
        target = Some(state.wm.monitors[mi].rectangle);
    }
    if settings.pointer_follows_focus && (before_key.0, before_key.1, before_key.2) != (mi, di, node) {
        if let Some(client) = node.and_then(|n| state.wm.monitors[mi].desktops[di].tree.node(n).client.as_ref()) {
            target = Some(client.shown_rectangle());
        }
    }
    if let Some(r) = target {
        pointer_motion_to(state, ((r.x + r.width / 2) as f64, (r.y + r.height / 2) as f64).into(), InputTime::from_millis(0));
    }
}

/// Re-targets the pointer when the surface it is focused on is no longer under
/// it (its desktop was switched away, its window closed): without a motion
/// event the client keeps pointer focus, its lock and its (possibly hidden)
/// cursor image, so the pointer looks gone and cannot click what is shown now.
pub(crate) fn refresh_pointer_focus<Bd: Backend + 'static>(state: &mut State<Bd>) {
    debug_assert!(!crate::pointer_action::in_grab_callback(), "reading the pointer's focus inside a grab callback deadlocks");
    let pointer = state.pointer.clone();
    let focus = pointer.current_focus().map(smithay::reexports::wayland_server::protocol::wl_surface::WlSurface::from);
    let location = pointer.current_location();
    let under = crate::layers::surface_under(state, location).map(|(surface, _)| surface);
    // Also when nothing had the pointer and a surface appeared under it (an X11
    // window mapped again when its desktop is shown gets its surface later).
    if under == focus || (focus.is_none() && pointer.is_grabbed()) {
        return;
    }
    tracing::debug!("the pointer's surface is no longer under it; retargeting");
    state.cursor_status = smithay::input::pointer::CursorImageStatus::default_named();
    pointer_motion_to(state, location, InputTime::from_millis(0));
}

/// The point of some output nearest to `p` (`p` itself if it is on one), so the
/// pointer never rests where no output is: with outputs of different sizes or
/// offsets, the bounding box of all of them contains such dead zones.
///
/// anvil: `input_handler.rs` `clamp_coords()`.
pub(crate) fn clamp_to_outputs<Bd: Backend + 'static>(state: &State<Bd>, p: smithay::utils::Point<f64, smithay::utils::Logical>) -> smithay::utils::Point<f64, smithay::utils::Logical> {
    let rects: Vec<_> = state.space.outputs().filter_map(|o| state.space.output_geometry(o)).map(|g| g.to_f64()).collect();
    nearest_in_rects(&rects, p)
}

/// [`clamp_to_outputs`] over plain rectangles. The far edges are exclusive, so
/// the point stops just inside them.
fn nearest_in_rects(
    rects: &[smithay::utils::Rectangle<f64, smithay::utils::Logical>],
    p: smithay::utils::Point<f64, smithay::utils::Logical>,
) -> smithay::utils::Point<f64, smithay::utils::Logical> {
    let mut best: Option<(f64, smithay::utils::Point<f64, smithay::utils::Logical>)> = None;
    for r in rects {
        let q: smithay::utils::Point<f64, smithay::utils::Logical> = (
            p.x.clamp(r.loc.x, r.loc.x + r.size.w - 1.0),
            p.y.clamp(r.loc.y, r.loc.y + r.size.h - 1.0),
        )
            .into();
        let d = (q.x - p.x).powi(2) + (q.y - p.y).powi(2);
        if best.is_none_or(|(bd, _)| d < bd) {
            best = Some((d, q));
        }
    }
    best.map_or(p, |(_, q)| q)
}

#[cfg(test)]
mod pointer_tests {
    use super::nearest_in_rects;
    use smithay::utils::Rectangle;

    #[test]
    fn the_pointer_stays_on_an_output_even_where_the_bounding_box_has_a_gap() {
        // A 1920x1080 output with a 1280x720 one to its right, tops aligned:
        // the box around both has a dead corner below the small one.
        let rects = [Rectangle::new((0.0, 0.0).into(), (1920.0, 1080.0).into()), Rectangle::new((1920.0, 0.0).into(), (1280.0, 720.0).into())];
        let on = nearest_in_rects(&rects, (100.0, 100.0).into());
        assert_eq!((on.x, on.y), (100.0, 100.0));
        // In the dead corner: pulled onto the nearest output.
        let corner = nearest_in_rects(&rects, (3000.0, 900.0).into());
        assert_eq!((corner.x, corner.y), (3000.0, 719.0));
        // Past every edge.
        let far = nearest_in_rects(&rects, (-50.0, 5000.0).into());
        assert_eq!((far.x, far.y), (0.0, 1079.0));
        // No outputs: left alone.
        assert_eq!(nearest_in_rects(&[], (5.0, 5.0).into()).x, 5.0);
    }
}

/// The bounding box of every output, in global logical coordinates (where
/// the pointer may go).
pub(crate) fn outputs_bounds<Bd: Backend + 'static>(state: &State<Bd>) -> smithay::utils::Rectangle<f64, smithay::utils::Logical> {
    let mut bounds: Option<smithay::utils::Rectangle<i32, smithay::utils::Logical>> = None;
    for output in state.space.outputs() {
        if let Some(geo) = state.space.output_geometry(output) {
            bounds = Some(bounds.map_or(geo, |b| b.merge(geo)));
        }
    }
    bounds.map_or_else(|| smithay::utils::Rectangle::from_size((0.0, 0.0).into()), |b| b.to_f64())
}

/// The window currently showing under `location`, resolved down to a
/// `bsp-core` client, if any — `state.space.element_under` plus the
/// adapter's `Window` ↔ `WindowId` map plus a tree scan, factored out
/// so `crate::pointer_action` can resolve "what's under the pointer"
/// the same way click-to-focus does.
pub(crate) fn window_under<Bd: Backend + 'static>(
    state: &State<Bd>,
    location: smithay::utils::Point<f64, smithay::utils::Logical>,
) -> Option<bsp_core::id::WindowId> {
    let (window, _) = state.space.element_under(location)?;
    state.adapter.id_of(window)
}

/// Scans every monitor/desktop's tree for the leaf showing `window_id`,
/// returning its `(monitor index, desktop index, NodeId)`. `bsp-core`
/// has no reverse `WindowId -> NodeId` index of its own (`docs/design.md`
/// Architecture: that mapping is the adapter's job, `bsp-ipc::registry`
/// only tracks the *wire* id), so this is a linear scan — fine at the
/// scale a single compositor's monitors/desktops/windows reach.
pub(crate) fn locate_window<Bd: Backend + 'static>(
    state: &State<Bd>,
    window_id: bsp_core::id::WindowId,
) -> Option<(usize, usize, NodeId)> {
    for (mi, monitor) in state.wm.monitors.iter().enumerate() {
        for (di, desktop) in monitor.desktops.iter().enumerate() {
            let tree = &desktop.tree;
            let mut n = tree.first_extrema(tree.root);
            while let Some(id) = n {
                if tree
                    .node(id)
                    .client
                    .as_ref()
                    .is_some_and(|c| c.window == window_id)
                {
                    return Some((mi, di, id));
                }
                n = tree.next_leaf(Some(id), tree.root);
            }
        }
    }
    None
}

/// Sets both halves of "node is focused": `bsp-core`'s tree/monitor
/// focus, and the Wayland seat's keyboard focus on its client surface.
/// Shared by click-to-focus and `crate::pointer_action`'s `Focus`
/// pointer action, which both end up doing exactly this (bspwm: both
/// paths call `focus_node()`, `src/tree.c`).
pub(crate) fn set_focus<Bd: Backend + 'static>(
    state: &mut State<Bd>,
    mi: usize,
    di: usize,
    node: NodeId,
    serial: smithay::utils::Serial,
) {
    // bspwm's `focus_node()`: focus, urgent flag, occluding fullscreen windows,
    // and the `node_focus`/`desktop_focus`/`monitor_focus` events and report.
    let dst = bsp_ipc::exec::Coordinates { monitor: mi, desktop: di, node: Some(node) };
    if !crate::ipc::with_ops(state, |ctx, events| bsp_ipc::exec::focus_node(ctx, dst, events)) {
        return;
    }
    // Another desktop may have come on screen: `with_ops` asked for the sync
    // that shows its windows and hides the old ones.
    let Some(client) = state.wm.monitors[mi].desktops[di]
        .tree
        .node(node)
        .client
        .clone()
    else {
        return;
    };
    let Some(window) = state.adapter.window(client.window).cloned() else {
        return;
    };
    let Some(keyboard) = state.seat.get_keyboard() else {
        return;
    };
    // Locked, or a launcher holds the keyboard: the node is focused in the
    // tree, but the keyboard stays with the lock or layer surface;
    // `sync_keyboard_focus` gives the window it after unlock or once the
    // layer surface is gone.
    if state.protocols.session_lock.locked || popup_has_keyboard(state, keyboard.current_focus().as_ref()) {
        sync_keyboard_focus(state);
        return;
    }
    keyboard.set_focus(state, crate::focus::focus_target_of(&window), serial);
}

/// Sets the seat's keyboard focus to `node`'s client surface (`bsp-core`'s
/// side is the caller's job — this only drives the Wayland-visible half).
pub fn focus_node<Bd: Backend + 'static>(state: &mut State<Bd>, mi: usize, di: usize, node: NodeId) {
    let Some(client) = state.wm.monitors[mi].desktops[di]
        .tree
        .node(node)
        .client
        .clone()
    else {
        return;
    };
    let Some(window) = state.adapter.window(client.window).cloned() else {
        return;
    };
    let serial = SERIAL_COUNTER.next_serial();
    let Some(keyboard) = state.seat.get_keyboard() else {
        return;
    };
    // Locked: a window mapped behind the lock must not take the keyboard,
    // nor one mapped while a launcher holds it.
    if state.protocols.session_lock.locked || popup_has_keyboard(state, keyboard.current_focus().as_ref()) {
        sync_keyboard_focus(state);
        return;
    }
    keyboard.set_focus(state, crate::focus::focus_target_of(&window), serial);
}

#[cfg(test)]
mod tests {
    use super::{axis_frame_carries, vt_for_keysym};

    #[test]
    fn an_axis_frame_needs_a_value_or_a_stop() {
        // A wheel binding took the only axis: nothing to send.
        assert!(!axis_frame_carries(0.0, 0.0, false, false));
        assert!(axis_frame_carries(0.0, 15.0, false, false));
        assert!(axis_frame_carries(-7.5, 0.0, false, false));
        // A finger lifted: the stop alone is a frame.
        assert!(axis_frame_carries(0.0, 0.0, false, true));
        assert!(axis_frame_carries(0.0, 0.0, true, false));
    }

    #[test]
    fn function_keys_map_to_vts() {
        assert_eq!(vt_for_keysym(0xffbe), Some(1));
        assert_eq!(vt_for_keysym(0xffc9), Some(12));
        assert_eq!(vt_for_keysym(0xffca), None);
    }

    #[test]
    fn switch_vt_keysyms_map_to_vts() {
        assert_eq!(vt_for_keysym(0x1008fe01), Some(1));
        assert_eq!(vt_for_keysym(0x1008fe0c), Some(12));
        assert_eq!(vt_for_keysym(0x1008fe0d), None);
        assert_eq!(vt_for_keysym(0x61), None);
    }
}
