//! What can hold keyboard focus.
//!
//! Almost everything is a plain `wl_surface` (Wayland toplevels, layer
//! surfaces, lock surfaces). An X11 window is different: keyboard focus on
//! its `wl_surface` only tells *Xwayland* which surface is focused, while
//! the X server itself still needs an `XSetInputFocus` on the window — which
//! Smithay performs in `X11Surface`'s own `KeyboardTarget::enter`. So the
//! seat's focus type is this enum, and X11 windows are focused as
//! `FocusTarget::X11` (`crate::input::focus_target_of`).
//!
//! The pointer and touch focus ([`PointerSurface`]) is always a `wl_surface`,
//! and remembers which X11 window it is: a drag-and-drop reaches an X11 window
//! through the X server, not through its `wl_surface`.

use std::borrow::Cow;
use std::sync::Arc;

use smithay::backend::input::{InputTime, KeyState};
use smithay::desktop::Window;
use smithay::input::keyboard::{KeyboardTarget, KeysymHandle, ModifiersState};
use smithay::input::dnd::{DndFocus, OfferData, Source};
use smithay::input::pointer::{self, PointerTarget};
use smithay::input::touch::{self, FrameMarker, TouchTarget};
use smithay::input::Seat;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::DisplayHandle;
use smithay::utils::{IsAlive, Logical, Point, Serial};
use smithay::wayland::seat::WaylandFocus;
use smithay::wayland::selection::data_device::WlOfferData;
use smithay::xwayland::xwm::XwmOfferData;
use smithay::xwayland::X11Surface;

use crate::state::{Backend, State};

/// A keyboard focus target. (`X11Surface` holds its handles inline; one of these
/// exists per seat, so boxing it would gain nothing.)
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub enum FocusTarget {
    /// A Wayland surface (toplevel, layer surface, lock surface).
    Surface(WlSurface),
    /// An X11 window (through XWayland).
    X11(X11Surface),
}

impl IsAlive for FocusTarget {
    fn alive(&self) -> bool {
        match self {
            FocusTarget::Surface(s) => s.alive(),
            FocusTarget::X11(x) => x.alive(),
        }
    }
}

impl WaylandFocus for FocusTarget {
    fn wl_surface(&self) -> Option<Cow<'_, WlSurface>> {
        match self {
            FocusTarget::Surface(s) => Some(Cow::Borrowed(s)),
            FocusTarget::X11(x) => x.wl_surface().map(Cow::Owned),
        }
    }
}

impl From<WlSurface> for FocusTarget {
    fn from(surface: WlSurface) -> Self {
        FocusTarget::Surface(surface)
    }
}

/// The focus target for a mapped window: its X11 surface if it is an X11
/// window (even before XWayland has associated its `wl_surface`), else its
/// `wl_surface`.
pub fn focus_target_of(window: &Window) -> Option<FocusTarget> {
    if let Some(x11) = window.x11_surface() {
        return Some(FocusTarget::X11(x11.clone()));
    }
    window.wl_surface().map(|s| FocusTarget::Surface(s.into_owned()))
}

impl<Bd: Backend + 'static> KeyboardTarget<State<Bd>> for FocusTarget {
    fn enter(&self, seat: &Seat<State<Bd>>, data: &mut State<Bd>, keys: Vec<KeysymHandle<'_>>, serial: Serial) {
        match self {
            FocusTarget::Surface(s) => KeyboardTarget::enter(s, seat, data, keys, serial),
            FocusTarget::X11(x) => KeyboardTarget::enter(x, seat, data, keys, serial),
        }
    }

    fn leave(&self, seat: &Seat<State<Bd>>, data: &mut State<Bd>, serial: Serial) {
        match self {
            FocusTarget::Surface(s) => KeyboardTarget::leave(s, seat, data, serial),
            FocusTarget::X11(x) => KeyboardTarget::leave(x, seat, data, serial),
        }
    }

    fn key(&self, seat: &Seat<State<Bd>>, data: &mut State<Bd>, key: KeysymHandle<'_>, state: KeyState, serial: Serial, time: InputTime) {
        match self {
            FocusTarget::Surface(s) => KeyboardTarget::key(s, seat, data, key, state, serial, time),
            FocusTarget::X11(x) => KeyboardTarget::key(x, seat, data, key, state, serial, time),
        }
    }

    fn key_repeat(&self, seat: &Seat<State<Bd>>, data: &mut State<Bd>, key: KeysymHandle<'_>, serial: Serial, time: InputTime) {
        match self {
            FocusTarget::Surface(s) => KeyboardTarget::key_repeat(s, seat, data, key, serial, time),
            FocusTarget::X11(x) => KeyboardTarget::key_repeat(x, seat, data, key, serial, time),
        }
    }

    fn modifiers(&self, seat: &Seat<State<Bd>>, data: &mut State<Bd>, modifiers: ModifiersState, serial: Serial) {
        match self {
            FocusTarget::Surface(s) => KeyboardTarget::modifiers(s, seat, data, modifiers, serial),
            FocusTarget::X11(x) => KeyboardTarget::modifiers(x, seat, data, modifiers, serial),
        }
    }
}

/// The surface under the pointer or a finger, and its X11 window if it is one.
#[derive(Debug, Clone, PartialEq)]
pub struct PointerSurface {
    surface: WlSurface,
    x11: Option<X11Surface>,
}

impl std::ops::Deref for PointerSurface {
    type Target = WlSurface;
    fn deref(&self) -> &WlSurface {
        &self.surface
    }
}

impl From<PointerSurface> for WlSurface {
    fn from(focus: PointerSurface) -> Self {
        focus.surface
    }
}

impl IsAlive for PointerSurface {
    fn alive(&self) -> bool {
        self.surface.alive()
    }
}

impl WaylandFocus for PointerSurface {
    fn wl_surface(&self) -> Option<Cow<'_, WlSurface>> {
        Some(Cow::Borrowed(&self.surface))
    }
}

/// `crate::layers::surface_under`'s answer as the seat's pointer or touch focus.
pub fn pointer_focus<Bd: Backend + 'static>(state: &State<Bd>, under: Option<(WlSurface, Point<f64, Logical>)>) -> Option<(PointerSurface, Point<f64, Logical>)> {
    under.map(|(surface, origin)| {
        let x11 = state.window_for_surface(&surface).and_then(|w| w.x11_surface().cloned());
        (PointerSurface { surface, x11 }, origin)
    })
}

/// Methods of the `wl_surface`'s own implementation of a target trait.
macro_rules! forward {
    ($trait:ident: $($name:ident($($arg:ident: $ty:ty),*) $(-> $ret:ty)?;)*) => {
        $(fn $name(&self, seat: &Seat<State<Bd>>, data: &mut State<Bd> $(, $arg: $ty)*) $(-> $ret)? {
            $trait::$name(&self.surface, seat, data $(, $arg)*)
        })*
    };
}

impl<Bd: Backend + 'static> PointerTarget<State<Bd>> for PointerSurface {
    forward! { PointerTarget:
        enter(event: &pointer::MotionEvent);
        motion(event: &pointer::MotionEvent);
        relative_motion(event: &pointer::RelativeMotionEvent);
        button(event: &pointer::ButtonEvent);
        axis(frame: pointer::AxisFrame);
        frame();
        gesture_swipe_begin(event: &pointer::GestureSwipeBeginEvent);
        gesture_swipe_update(event: &pointer::GestureSwipeUpdateEvent);
        gesture_swipe_end(event: &pointer::GestureSwipeEndEvent);
        gesture_pinch_begin(event: &pointer::GesturePinchBeginEvent);
        gesture_pinch_update(event: &pointer::GesturePinchUpdateEvent);
        gesture_pinch_end(event: &pointer::GesturePinchEndEvent);
        gesture_hold_begin(event: &pointer::GestureHoldBeginEvent);
        gesture_hold_end(event: &pointer::GestureHoldEndEvent);
        leave(serial: Serial, time: InputTime);
    }
}

impl<Bd: Backend + 'static> TouchTarget<State<Bd>> for PointerSurface {
    forward! { TouchTarget:
        down(event: &touch::DownEvent);
        up(event: &touch::UpEvent);
        motion(event: &touch::MotionEvent);
        frame(marker: FrameMarker);
        cancel(marker: FrameMarker);
        shape(event: &touch::ShapeEvent);
        orientation(event: &touch::OrientationEvent);
        last_frame() -> Option<FrameMarker>;
    }
}

/// What a drag offers the surface it is over.
pub enum DndOffer<S: Source> {
    Wayland(WlOfferData<S>),
    X11(XwmOfferData<S>),
}

impl<S: Source> OfferData for DndOffer<S> {
    fn disable(&self) {
        match self {
            DndOffer::Wayland(offer) => offer.disable(),
            DndOffer::X11(offer) => offer.disable(),
        }
    }

    fn drop(&self) {
        match self {
            DndOffer::Wayland(offer) => offer.drop(),
            DndOffer::X11(offer) => offer.drop(),
        }
    }

    fn validated(&self) -> bool {
        match self {
            DndOffer::Wayland(offer) => offer.validated(),
            DndOffer::X11(offer) => offer.validated(),
        }
    }
}

/// A [`DndOffer`] as the offer type of the target it was made for.
macro_rules! offer_for {
    ($offer:expr, $kind:ident) => {
        match $offer {
            Some(DndOffer::$kind(offer)) => Some(offer),
            None => None,
            Some(_) => return,
        }
    };
}

/// An X11 window takes a drag through XDND, anything else through `wl_data_device`.
impl<Bd: Backend + 'static> DndFocus<State<Bd>> for PointerSurface {
    type OfferData<S>
        = DndOffer<S>
    where
        S: Source;

    fn enter<S: Source>(&self, data: &mut State<Bd>, dh: &DisplayHandle, source: Arc<S>, seat: &Seat<State<Bd>>, location: Point<f64, Logical>, serial: &Serial) -> Option<DndOffer<S>> {
        match &self.x11 {
            Some(x11) => DndFocus::enter(x11, data, dh, source, seat, location, serial).map(DndOffer::X11),
            None => DndFocus::enter(&self.surface, data, dh, source, seat, location, serial).map(DndOffer::Wayland),
        }
    }

    fn motion<S: Source>(&self, data: &mut State<Bd>, offer: Option<&mut DndOffer<S>>, seat: &Seat<State<Bd>>, location: Point<f64, Logical>, time: InputTime) {
        match &self.x11 {
            Some(x11) => DndFocus::motion(x11, data, offer_for!(offer, X11), seat, location, time),
            None => DndFocus::motion(&self.surface, data, offer_for!(offer, Wayland), seat, location, time),
        }
    }

    fn leave<S: Source>(&self, data: &mut State<Bd>, offer: Option<&mut DndOffer<S>>, seat: &Seat<State<Bd>>) {
        match &self.x11 {
            Some(x11) => DndFocus::leave(x11, data, offer_for!(offer, X11), seat),
            None => DndFocus::leave(&self.surface, data, offer_for!(offer, Wayland), seat),
        }
    }

    fn drop<S: Source>(&self, data: &mut State<Bd>, offer: Option<&mut DndOffer<S>>, seat: &Seat<State<Bd>>) {
        match &self.x11 {
            Some(x11) => DndFocus::drop(x11, data, offer_for!(offer, X11), seat),
            None => DndFocus::drop(&self.surface, data, offer_for!(offer, Wayland), seat),
        }
    }
}
