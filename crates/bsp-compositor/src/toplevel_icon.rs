//! `xdg-toplevel-icon-v1`: a client offers an icon (a named theme icon or
//! wl_shm pixel buffers) for its toplevel window.
//!
//! bspwm-rs draws no titles or icons, so icons are accepted and dropped;
//! the global exists so clients (GTK 4, Qt, Firefox) don't fall back or
//! complain over a missing protocol. bspwm has no equivalent (`_NET_WM_ICON`
//! is only read by panels).
//!
//! This replaces Smithay 0.7's `XdgToplevelIconManager`. That one installs
//! a destruction hook on every buffer added to an icon, which posts the
//! `no_buffer` error when the buffer goes first. When a client disconnects,
//! libwayland destroys its objects in any order, so the hook can fire while
//! the client is being torn down. `post_error` then hits a client that
//! wayland-backend no longer knows and panics (`server_impl/mod.rs:1226`,
//! `client_id_from_ptr(..).unwrap()`), killing the session. This happened
//! when Nautilus exited. Here only the errors that come straight from a
//! request are posted; `no_buffer` is not enforced.

use std::sync::atomic::{AtomicBool, Ordering};

use smithay::reexports::wayland_server::{Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource};
use smithay::wayland::shm::with_buffer_contents;
use wayland_protocols::xdg::toplevel_icon::v1::server::{
    xdg_toplevel_icon_manager_v1::{self, XdgToplevelIconManagerV1},
    xdg_toplevel_icon_v1::{self, XdgToplevelIconV1},
};

use crate::state::{Backend, State};

/// Icon sizes a client should offer (a taskbar's typical sizes).
const ICON_SIZES: [i32; 4] = [16, 32, 48, 64];

/// Creates the `xdg_toplevel_icon_manager_v1` global.
pub fn init<Bd: Backend + 'static>(display: &DisplayHandle) {
    display.create_global::<State<Bd>, XdgToplevelIconManagerV1, ()>(1, ());
}

/// Per-icon record: set once the icon is assigned with `set_icon`, after
/// which the protocol forbids changing it.
#[derive(Default)]
pub struct IconData {
    immutable: AtomicBool,
}

impl<Bd: Backend + 'static> GlobalDispatch<XdgToplevelIconManagerV1, (), State<Bd>> for State<Bd> {
    fn bind(
        _: &mut State<Bd>,
        _: &DisplayHandle,
        _: &Client,
        resource: New<XdgToplevelIconManagerV1>,
        _: &(),
        data_init: &mut DataInit<'_, State<Bd>>,
    ) {
        let manager = data_init.init(resource, ());
        for size in ICON_SIZES {
            manager.icon_size(size);
        }
        manager.done();
    }
}

impl<Bd: Backend + 'static> Dispatch<XdgToplevelIconManagerV1, (), State<Bd>> for State<Bd> {
    fn request(
        _: &mut State<Bd>,
        _: &Client,
        _: &XdgToplevelIconManagerV1,
        request: xdg_toplevel_icon_manager_v1::Request,
        _: &(),
        _: &DisplayHandle,
        data_init: &mut DataInit<'_, State<Bd>>,
    ) {
        match request {
            xdg_toplevel_icon_manager_v1::Request::CreateIcon { id } => {
                data_init.init(id, IconData::default());
            }
            xdg_toplevel_icon_manager_v1::Request::SetIcon { icon, .. } => {
                if let Some(data) = icon.as_ref().and_then(|icon| icon.data::<IconData>()) {
                    data.immutable.store(true, Ordering::SeqCst);
                }
            }
            _ => {}
        }
    }
}

impl<Bd: Backend + 'static> Dispatch<XdgToplevelIconV1, IconData, State<Bd>> for State<Bd> {
    fn request(
        _: &mut State<Bd>,
        _: &Client,
        icon: &XdgToplevelIconV1,
        request: xdg_toplevel_icon_v1::Request,
        data: &IconData,
        _: &DisplayHandle,
        _: &mut DataInit<'_, State<Bd>>,
    ) {
        let changes = matches!(
            request,
            xdg_toplevel_icon_v1::Request::SetName { .. } | xdg_toplevel_icon_v1::Request::AddBuffer { .. }
        );
        if changes && data.immutable.load(Ordering::SeqCst) {
            icon.post_error(xdg_toplevel_icon_v1::Error::Immutable, "icon changed after set_icon");
            return;
        }
        if let xdg_toplevel_icon_v1::Request::AddBuffer { buffer, .. } = request {
            match with_buffer_contents(&buffer, |_, _, meta| meta.width == meta.height) {
                Err(_) => icon.post_error(xdg_toplevel_icon_v1::Error::InvalidBuffer, "the buffer must be a readable wl_shm buffer"),
                Ok(false) => icon.post_error(xdg_toplevel_icon_v1::Error::InvalidBuffer, "the buffer must be square"),
                Ok(true) => {}
            }
        }
    }
}
