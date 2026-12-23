//! `wp-pointer-warp-v1`: a client moves the pointer to a position on one of
//! its surfaces (games recentring the cursor, Xwayland's `XWarpPointer`,
//! toolkits restoring the pointer after a drag).
//!
//! A request is honoured only when every condition of the protocol holds:
//! the pointer has focus on that surface (or on another surface of the same
//! window tree, a subsurface or the parent), the serial is the pointer's last
//! `enter` serial, and the position is inside the surface. The compositor also
//! refuses a position on no output (the off-screen part of a floating window)
//! and one outside an active confinement's region (the pointer would be stuck
//! there: every later move is refused). Anything refused is ignored, as the
//! protocol allows (it defines no error). The move goes through
//! `input::pointer_motion_to`, the path every other pointer move takes (the
//! surface gets its `motion`, constraints and a toplevel drag follow), from the
//! request dispatch, never from inside a pointer-grab callback; like the other
//! programmatic moves it does not apply `focus_follows_pointer`.
//!
//! Under an active pointer lock no `motion` may be sent and focus must not
//! move (another surface of the tree getting focus would end a oneshot lock),
//! so the warp only sets the pointer's location, as the lock's
//! `cursor_position_hint` does, and only when the position is on the locked
//! surface itself; anywhere else (a subsurface over it, say) it is refused.
//!
//! bspwm has no counterpart: X11 clients call `XWarpPointer` and the X server
//! moves the pointer.

use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New};
use smithay::utils::{Logical, Point, Serial, Size};
use wayland_protocols::wp::pointer_warp::v1::server::wp_pointer_warp_v1::{self, WpPointerWarpV1};

use crate::state::{Backend, State};

impl<Bd: Backend + 'static> GlobalDispatch<WpPointerWarpV1, (), State<Bd>> for State<Bd> {
    fn bind(
        _: &mut State<Bd>,
        _: &DisplayHandle,
        _: &Client,
        resource: New<WpPointerWarpV1>,
        _: &(),
        data_init: &mut DataInit<'_, State<Bd>>,
    ) {
        data_init.init(resource, ());
    }
}

impl<Bd: Backend + 'static> Dispatch<WpPointerWarpV1, (), State<Bd>> for State<Bd> {
    fn request(
        state: &mut State<Bd>,
        _: &Client,
        _: &WpPointerWarpV1,
        request: wp_pointer_warp_v1::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, State<Bd>>,
    ) {
        if let wp_pointer_warp_v1::Request::WarpPointer { surface, x, y, serial, .. } = request {
            warp(state, &surface, (x, y).into(), Serial::from(serial));
        }
    }
}

/// The top of `surface`'s subsurface tree.
fn root_of(surface: &WlSurface) -> WlSurface {
    let mut root = surface.clone();
    while let Some(parent) = smithay::wayland::compositor::get_parent(&root) {
        root = parent;
    }
    root
}

/// Where `surface` sits in its subsurface tree, relative to the root.
fn offset_in_root(surface: &WlSurface) -> Point<i32, Logical> {
    use smithay::wayland::compositor::{get_parent, with_states, SubsurfaceCachedState};
    let mut offset = Point::default();
    let mut current = surface.clone();
    while let Some(parent) = get_parent(&current) {
        offset += with_states(&current, |states| states.cached_state.get::<SubsurfaceCachedState>().current().location);
        current = parent;
    }
    offset
}

/// Whether surface-local `position` lies inside a surface of `size`.
fn inside(position: Point<f64, Logical>, size: Size<i32, Logical>) -> bool {
    position.x >= 0.0 && position.y >= 0.0 && position.x < f64::from(size.w) && position.y < f64::from(size.h)
}

/// Why a warp request is refused, `None` if it is honoured. `focus_in_tree`
/// is `None` when the pointer has no focus, else whether the focused surface
/// is in the target surface's tree; `last_enter` is the serial of its `enter`.
fn refusal(focus_in_tree: Option<bool>, last_enter: Option<Serial>, serial: Serial) -> Option<&'static str> {
    match focus_in_tree {
        None => Some("the pointer has no focus"),
        Some(false) => Some("the surface does not have pointer focus"),
        Some(true) if last_enter != Some(serial) => Some("the serial is not the pointer's enter serial"),
        Some(true) => None,
    }
}

/// How an accepted warp moves the pointer.
#[derive(Debug, PartialEq, Eq)]
enum Move {
    /// The ordinary path: `motion`, focus, constraints (no lock is active).
    Motion,
    /// Only the location (a lock is active and the target is on the locked
    /// surface).
    LocationOnly,
    /// Refused: a lock is active and the target is not on the locked surface.
    Refused,
}

/// How to move: `locked` is whether a lock is active, `on_locked_surface`
/// whether the target lies on the locked surface itself.
fn how_to_move(locked: bool, on_locked_surface: bool) -> Move {
    match (locked, on_locked_surface) {
        (false, _) => Move::Motion,
        (true, true) => Move::LocationOnly,
        (true, false) => Move::Refused,
    }
}

/// Moves the pointer to `position` (local to `surface`) if the protocol's
/// conditions hold (see the module docs).
fn warp<Bd: Backend + 'static>(state: &mut State<Bd>, surface: &WlSurface, position: Point<f64, Logical>, serial: Serial) {
    let target_root = root_of(surface);
    let focus_in_tree = state.pointer.current_focus().map(|focus| root_of(&focus) == target_root);
    if let Some(why) = refusal(focus_in_tree, state.pointer.last_enter(), serial) {
        tracing::debug!("pointer warp refused: {why}");
        return;
    }
    let size = smithay::backend::renderer::utils::with_renderer_surface_state(surface, |s| s.surface_size()).flatten();
    if !size.is_some_and(|size| inside(position, size)) {
        tracing::debug!(?position, ?size, "pointer warp refused: the position is outside the surface");
        return;
    }
    // The surface's global origin, from a surface of the same tree whose origin
    // is known: the one under the pointer (normally the focused one), else an
    // implicit grab's (a button held, the pointer outside the window).
    let location = state.pointer.current_location();
    let known = crate::layers::surface_under(state, location)
        .filter(|(under, _)| root_of(under) == target_root)
        .or_else(|| {
            state
                .pointer
                .grab_start_data()
                .and_then(|start| start.focus)
                .map(|(grabbed, origin)| (WlSurface::from(grabbed), origin))
                .filter(|(grabbed, _)| root_of(grabbed) == target_root)
        });
    let origin = known.map(|(known, origin)| origin - offset_in_root(&known).to_f64() + offset_in_root(surface).to_f64());
    let Some(origin) = origin else {
        tracing::debug!("pointer warp refused: the surface's position is not known");
        return;
    };
    let target = origin + position;
    // The pointer never rests off every output (the part of a floating window
    // past the screen edge), as relative motion's `clamp_to_outputs` ensures.
    if state.space.output_under(target).next().is_none() {
        tracing::debug!(?target, "pointer warp refused: the position is on no output");
        return;
    }
    // Outside an active confinement's region every later move would be
    // refused, leaving the pointer stuck.
    if !crate::constraints::within_confinement(state, target) {
        tracing::debug!(?target, "pointer warp refused: the position is outside the active confinement");
        return;
    }
    let locked = crate::constraints::locked_surface(state);
    let on_locked_surface = locked
        .as_ref()
        .is_some_and(|locked| crate::layers::surface_under(state, target).is_some_and(|(under, _)| under == *locked));
    match how_to_move(locked.is_some(), on_locked_surface) {
        Move::Motion => {
            let time = smithay::backend::input::InputTime::from_millis(state.clock.now().as_millis());
            tracing::debug!(?position, "pointer warp");
            crate::input::pointer_motion_to(state, target, time);
        }
        Move::LocationOnly => {
            // No `motion` and no focus change under a lock (see the module docs).
            tracing::debug!(?position, "pointer warp under an active lock: location only");
            state.pointer.set_location(target);
            state.backend_data.queue_redraw();
        }
        Move::Refused => {
            tracing::debug!(?target, "pointer warp refused: a lock is active and the position is not on the locked surface");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inside_is_half_open() {
        let size = Size::from((100, 50));
        assert!(inside((0.0, 0.0).into(), size));
        assert!(inside((99.5, 49.9).into(), size));
        assert!(!inside((100.0, 10.0).into(), size));
        assert!(!inside((10.0, 50.0).into(), size));
        assert!(!inside((-0.5, 10.0).into(), size));
    }

    #[test]
    fn refused_without_focus_on_the_surface_or_with_a_stale_serial() {
        let enter = Serial::from(7);
        assert!(refusal(None, Some(enter), enter).is_some());
        assert!(refusal(Some(false), Some(enter), enter).is_some());
        assert!(refusal(Some(true), Some(enter), Serial::from(6)).is_some());
        assert!(refusal(Some(true), None, enter).is_some());
        assert_eq!(refusal(Some(true), Some(enter), enter), None);
    }

    #[test]
    fn under_a_lock_only_the_location_moves_and_only_on_the_locked_surface() {
        assert_eq!(how_to_move(false, false), Move::Motion);
        assert_eq!(how_to_move(false, true), Move::Motion);
        assert_eq!(how_to_move(true, true), Move::LocationOnly);
        assert_eq!(how_to_move(true, false), Move::Refused);
    }
}
