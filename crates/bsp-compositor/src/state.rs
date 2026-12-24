//! The compositor's global state: every Smithay protocol global, the
//! Wayland display, and the `bsp-core`/`bsp-ipc` state the rest of this
//! crate wires Wayland activity to.
//!
//! Scoped to what the nested compositor needs (`docs/design.md` roadmap: "winit backend,
//! xdg-shell, tiling through the core, focus, borders"): the compositor,
//! shm, output, seat and xdg-shell globals only. Data-device (clipboard),
//! xdg-decoration, layer-shell, presentation-time and every other
//! protocol in `docs/bsp-compositor.md`'s module table are later work
//! and not wired up yet — a client that needs one simply doesn't see that
//! global advertised.

use std::sync::Arc;
use std::time::Instant;

use smithay::desktop::{PopupManager, Space, Window};
use smithay::utils::{Clock, Monotonic};
use smithay::input::keyboard::LedState;
use smithay::input::pointer::{CursorImageStatus, PointerHandle};
use smithay::input::{Seat, SeatHandler, SeatState};
use smithay::reexports::calloop::LoopHandle;
use smithay::reexports::wayland_server::backend::{ClientData, ClientId, DisconnectReason};
use smithay::reexports::wayland_server::{Client, DisplayHandle};
use smithay::wayland::buffer::BufferHandler;
use smithay::wayland::compositor::{CompositorClientState, CompositorHandler, CompositorState};
use smithay::wayland::output::OutputHandler;
use smithay::wayland::selection::SelectionHandler;
use smithay::wayland::shell::xdg::{ToplevelSurface, XdgShellState};
use smithay::wayland::shm::{ShmHandler, ShmState};

use crate::adapter::WindowAdapter;

/// The status `bspc quit STATUS` asked the process to exit with.
pub static EXIT_STATUS: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

/// What each backend (`crate::winit_backend::WinitData`, `crate::udev_backend::DrmData`)
/// must provide so the rest of this crate can stay generic over `State<Bd>`
/// — everything else (protocol globals, `bsp-core`/`bsp-ipc` state,
/// hotkeys) is identical regardless of which backend is running.
///
/// Modeled directly on Smithay's own reference compositor, anvil
/// (`anvil/src/state.rs` `trait Backend`) — kept just as thin: anvil's
/// own `AnvilState<BackendData: Backend>` threads this generic through
/// nearly its entire codebase precisely because every method here is
/// mechanical, compiler-checked boilerplate (one `impl<Bd: Backend>
/// SomeHandler for AnvilState<Bd>` per Smithay protocol trait), not
/// manual per-call-site branching — the same reasoning applies here.
pub trait Backend {
    /// Whether this backend's pointer motion events carry a real
    /// relative-motion delta (real hardware, via `libinput`) rather than
    /// only absolute positions (the nested winit backend). Declared for
    /// interface parity with anvil's own `Backend` trait; nothing in this
    /// crate consults it (`crate::udev_backend` handles relative motion
    /// itself).
    #[allow(dead_code)]
    const HAS_RELATIVE_MOTION: bool = false;
    /// Whether this backend's input can deliver gesture events (real
    /// `libinput`, not the nested winit backend); `crate::devices`
    /// forwards them. Same status as `HAS_RELATIVE_MOTION` above.
    #[allow(dead_code)]
    const HAS_GESTURES: bool = false;

    /// The seat name Smithay's input stack reports to clients. Only
    /// called by `crate::udev_backend` today (the nested backend names
    /// its seat directly, `winit_backend::OUTPUT_NAME`) — hence the
    /// `cfg_attr`, so a `nested`-only build does not warn.
    #[cfg_attr(not(feature = "real"), allow(dead_code))]
    fn seat_name(&self) -> String;
    /// Called when an output's buffers need re-submitting from scratch
    /// (e.g. after a VT switch resume) — a no-op unless the backend
    /// tracks its own damage/buffer-age state outside `bsp-compositor`'s
    /// own damage tracking. Only called by `crate::udev_backend` today.
    #[cfg_attr(not(feature = "real"), allow(dead_code))]
    fn reset_buffers(&mut self, output: &smithay::output::Output);
    /// Called after every client commit: lets the backend import the
    /// surface's new buffer into its renderer ahead of the next frame —
    /// only the multi-GPU DRM backend does anything (so the copy to a
    /// secondary GPU is not paid for inside the frame), the rest no-op.
    fn early_import(&mut self, surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface);
    /// Forwards the keyboard's LED state to real hardware — a no-op for
    /// the nested backend's virtual keyboard, which has no LEDs.
    fn update_led_state(&mut self, led_state: LedState);
    /// Entries per channel of `output`'s hardware gamma LUT, if it has one
    /// (`wlr-gamma-control`). The default (nested backend) has none.
    fn gamma_size(&mut self, output: &smithay::output::Output) -> Option<u32> {
        let _ = output;
        None
    }
    /// Loads a gamma ramp (`3 * size` values: red, green, blue) into
    /// `output`'s LUT, or with `None` restores the identity ramp.
    fn set_gamma(&mut self, output: &smithay::output::Output, ramp: Option<&[u16]>) -> Result<(), String> {
        let _ = (output, ramp);
        Err("no hardware gamma LUT".to_string())
    }
    /// Whether `output`'s display is powered on, if the backend can tell
    /// (`wlr-output-power-management`); `None` = no DPMS support.
    fn output_power(&mut self, output: &smithay::output::Output) -> Option<bool> {
        let _ = output;
        None
    }
    /// Powers `output`'s display on or off (DPMS). The default refuses.
    fn set_output_power(&mut self, output: &smithay::output::Output, on: bool) -> Result<(), String> {
        let _ = (output, on);
        Err("no display power control".to_string())
    }
    /// Renders `request.output` off-screen into memory (`wlr-screencopy`).
    /// The default (nested backend) cannot.
    fn capture_output(&mut self, request: crate::screencopy::CaptureRequest<'_>) -> Result<crate::screencopy::CapturedFrame, String> {
        let _ = request;
        Err("screen capture is not supported by this backend".to_string())
    }
    /// Which `linux-dmabuf` formats a capture can be rendered into, and
    /// on which device; `None` = only shm capture (the default).
    fn capture_dmabuf_caps(&mut self) -> Option<crate::screencopy::DmabufCaps> {
        None
    }
    /// Like [`Backend::capture_output`], but rendered straight into a
    /// client's dmabuf on the GPU.
    fn capture_into_dmabuf(
        &mut self,
        request: crate::screencopy::CaptureRequest<'_>,
        dmabuf: &mut smithay::backend::allocator::dmabuf::Dmabuf,
    ) -> Result<(), String> {
        let _ = (request, dmabuf);
        Err("dmabuf capture is not supported by this backend".to_string())
    }
    /// Allocates a buffer of `width`×`height` a capture can be rendered
    /// into and handed to a client (`wlr-export-dmabuf`).
    fn allocate_capture_buffer(&mut self, width: i32, height: i32) -> Result<smithay::backend::allocator::dmabuf::Dmabuf, String> {
        let _ = (width, height);
        Err("dmabuf capture is not supported by this backend".to_string())
    }
    /// Something visible may have changed (a client committed, the
    /// pointer moved, a command re-tiled): the backend should render a
    /// new frame soon. The DRM backend renders on demand rather than
    /// polling (idle = zero wakeups); the nested backend redraws every
    /// event-loop turn anyway, so the default is a no-op.
    fn queue_redraw(&mut self) {}
    /// The cursor was hidden or shown (`crate::cursor_hide`). Backends that
    /// draw the cursor themselves just stop producing it (the next frame is
    /// queued by the caller); the nested backend asks the host to hide its
    /// own cursor over the window. Default: nothing more to do.
    fn set_cursor_visible(&mut self, visible: bool) {
        let _ = visible;
    }
    /// Imports a client's `linux-dmabuf` buffer into the renderer so it
    /// can be drawn later; `false` refuses it. Only backends that
    /// advertise the `zwp_linux_dmabuf_v1` global are ever asked, so the
    /// default (the nested backend, which does not advertise it) refuses.
    fn dmabuf_imported(&mut self, dmabuf: &smithay::backend::allocator::dmabuf::Dmabuf) -> bool {
        let _ = dmabuf;
        false
    }
    /// Switches `output` to `mode` on real hardware (`bspc output -m`),
    /// returning the Wayland-side mode that is now current. `Err`'s text
    /// becomes the command's failure reply. The default rejects: the
    /// nested backend's one window has no modes to switch between (and
    /// exposes none, so `bspc output` never validates a request for one).
    fn set_output_mode(&mut self, output: &smithay::output::Output, mode: bsp_ipc::command::OutputMode) -> Result<smithay::output::Mode, String> {
        let _ = (output, mode);
        Err("output: mode switching is not supported by this backend.\n".to_string())
    }
    /// Turns variable refresh rate (adaptive sync) on or off for `output`
    /// (`bspc output --vrr`, `wlr-output-management` `set_adaptive_sync`).
    /// The wish is remembered by output name, so it comes back when the
    /// connector is plugged in again. Returns whether variable refresh rate
    /// is on afterwards (what the backend really has, also when the request
    /// is refused) and `Err` with the failure reply for a refused request;
    /// the caller writes the first into `HwOutput::vrr`. The default (nested
    /// backend) never has it on: `off` succeeds and does nothing, `on` is
    /// refused (only DRM can).
    fn set_output_vrr(&mut self, output: &smithay::output::Output, on: bool) -> (bool, Result<(), String>) {
        let _ = output;
        if on {
            (false, Err("output: variable refresh rate needs the DRM backend.\n".to_string()))
        } else {
            (false, Ok(()))
        }
    }
    /// Stops driving `output` and turns its screen off (`bspc output --off`),
    /// remembering what [`Backend::enable_output`] needs. Only the hardware:
    /// `crate::lifecycle::turn_off` does the rest. The default refuses.
    fn disable_output(state: &mut State<Self>, output: &smithay::output::Output) -> Result<(), String>
    where
        Self: Sized + 'static,
    {
        let _ = (state, output);
        Err("output: this backend cannot turn an output off.\n".to_string())
    }
    /// Drives the output `name`, turned off by [`Backend::disable_output`],
    /// again: it is mapped with a monitor, as when it is plugged in
    /// (`crate::lifecycle::turn_on`). The default refuses.
    fn enable_output(state: &mut State<Self>, name: &str) -> Result<(), String>
    where
        Self: Sized + 'static,
    {
        let _ = (state, name);
        Err("output: this backend cannot turn an output on.\n".to_string())
    }
    /// Sets one libinput option (`bspc input DEVICE --tap on`) on the
    /// device whose key (`crate::input_config::DeviceInfo::key`) is
    /// `key`. The default rejects: the nested backend has no libinput
    /// devices (and lists none, so nothing is ever queued for it).
    fn configure_input(&mut self, key: &str, option: &bsp_ipc::command::InputOption) -> Result<(), String> {
        let _ = (key, option);
        Err("input: device settings are not supported by this backend.\n".to_string())
    }
    /// The current libinput values of the device `key`, re-read after a
    /// change; `None` if the backend has no such device (the default).
    fn input_current(&self, key: &str) -> Option<crate::input_config::Settings> {
        let _ = key;
        None
    }
}

/// Makes `SIGINT`/`SIGHUP`/`SIGTERM` stop the main loop, as bspwm does
/// (`src/bspwm.c` `sig_handler()`: those three set `running = false`) —
/// and, here, lets the `Drop`s that remove the Wayland and control
/// sockets run, so an ordinary `kill` does not leave a stale
/// `wayland-N` behind (which made the next start pick `wayland-N+1`).
pub fn init_quit_signals<Bd: Backend + 'static>(state: &mut State<Bd>) {
    use smithay::reexports::calloop::signals::{Signal, Signals};
    match Signals::new(&[Signal::SIGINT, Signal::SIGHUP, Signal::SIGTERM]) {
        Ok(signals) => {
            if let Err(err) = state.handle.insert_source(signals, |event, _, state| {
                tracing::info!(signal = ?event.signal(), "quitting");
                state.running = false;
            }) {
                tracing::warn!("failed to register the quit signal handler: {err}");
            }
        }
        Err(err) => tracing::warn!("failed to set up quit signal handling: {err}"),
    }
}

/// Makes `SIGUSR1` reload sxhkdrc, as bspwm's sxhkd does (`src/sxhkd.c`
/// `hold()`/`reload_cmd()`, `docs/bsp-hotkeys.md`'s "Binding execution").
///
/// Call it, and [`init_quit_signals`], before `bspwmrc::run`: the script may
/// send the signal, and the thread that waits for it inherits the signal mask
/// of this one. With `SIGUSR1` unblocked in any thread, the kernel delivers it
/// there and its default action ends the compositor.
pub fn init_reload_signal<Bd: Backend + 'static>(state: &mut State<Bd>) {
    use smithay::reexports::calloop::signals::{Signal, Signals};
    match Signals::new(&[Signal::SIGUSR1]) {
        Ok(signals) => {
            if let Err(err) = state.handle.insert_source(signals, |_, _, state| {
                tracing::info!("SIGUSR1: reloading sxhkdrc");
                crate::hotkeys::reload(state);
            }) {
                tracing::warn!("failed to register the SIGUSR1 handler: {err}");
            }
        }
        Err(err) => tracing::warn!("failed to set up SIGUSR1 handling: {err}"),
    }
}

/// Per-client state Smithay asks every client to carry.
#[derive(Default)]
pub struct ClientState {
    /// Connected through a `wp_security_context_v1` socket (a sandboxed
    /// app): privileged protocols are hidden from it.
    pub sandboxed: bool,
    /// Per-client compositor bookkeeping (required by `CompositorHandler`).
    pub compositor_state: CompositorClientState,
}

impl ClientData for ClientState {
    fn initialized(&self, _client_id: ClientId) {}
    fn disconnected(&self, _client_id: ClientId, _reason: DisconnectReason) {}
}

/// The compositor's whole state, threaded through every Smithay callback.
///
/// Generic over which backend is running (`Bd`, `crate::winit_backend::WinitData`
/// or `crate::udev_backend::DrmData`) — see [`Backend`]'s own doc comment
/// for why a generic rather than an enum.
pub struct State<Bd: Backend + 'static> {
    /// Handle to the Wayland display, for inserting new clients.
    pub display_handle: DisplayHandle,
    /// Set to `false` to stop the main loop (`bspc wm --restart`/emergency quit).
    pub running: bool,
    /// The calloop event loop handle, for registering each newly accepted
    /// IPC connection's file descriptor (`crate::ipc`).
    pub handle: LoopHandle<'static, State<Bd>>,
    /// Monotonic clock reference for input event timestamps.
    pub start_time: Instant,
    /// The same monotonic time, as Smithay's own `Time<Monotonic>` type —
    /// the DRM backend's vblank-driven render loop needs it for frame
    /// timing/presentation feedback (`crate::udev_backend`); the nested
    /// backend has no use for it yet but it costs nothing to keep on
    /// every backend rather than making it backend-specific.
    #[cfg_attr(not(feature = "real"), allow(dead_code))]
    pub clock: Clock<Monotonic>,

    /// Every mapped window, arranged by `bsp-core`.
    pub space: Space<Window>,
    /// Popup (e.g. menu, tooltip) tracking.
    pub popups: PopupManager,
    /// Popups that asked for a grab (`xdg_popup.grab`): a click outside them
    /// dismisses them (`crate::shell::dismiss_grabbed_popups`).
    pub grabbed_popups: Vec<smithay::wayland::shell::xdg::PopupSurface>,
    /// Toplevels whose role was just created but have not yet reached
    /// their first `commit` (`crate::shell::new_toplevel`/`on_commit`):
    /// rule matching needs `app_id`/`title`, which are only reliably set
    /// by then, so mapping itself waits until then too.
    pub pending_toplevels: Vec<ToplevelSurface>,

    // Smithay protocol globals.
    pub compositor_state: CompositorState,
    pub shm_state: ShmState,
    /// XWayland: display sockets, the running server and its window manager (`crate::xwayland`).
    pub xwayland: crate::xwayland::XWaylandState,
    /// The monitors of the outputs that are turned off (`bspc output --off`),
    /// out of `wm` and without windows, for when they are turned on again
    /// (`crate::lifecycle`).
    pub off_monitors: Vec<bsp_ipc::exec::WithdrawnMonitor>,
    /// The the protocols protocol globals (`crate::protocols`).
    pub protocols: crate::protocols::Protocols<Bd>,
    /// `zwp_linux_dmabuf_v1` bookkeeping; its global is created by
    /// backends that can import dmabufs (`crate::udev_backend`).
    pub dmabuf_state: smithay::wayland::dmabuf::DmabufState,
    pub seat_state: SeatState<State<Bd>>,
    pub xdg_shell_state: XdgShellState,

    /// The one seat this compositor exposes (bspwm itself only ever
    /// tracks one input focus at a time; multi-seat is not a bspwm
    /// concept, `docs/design.md` Compatibility).
    pub seat: Seat<State<Bd>>,
    pub pointer: PointerHandle<State<Bd>>,
    pub cursor_status: CursorImageStatus,
    /// Whether the cursor is drawn (`crate::cursor_hide`).
    pub cursor_hide: crate::cursor_hide::CursorHide,

    /// The `bsp-core` window manager state: monitors, desktops, trees.
    pub wm: bsp_core::wm::Wm,
    /// Stable wire node ids, shared with `bsp-ipc`'s executor once the
    /// control socket is wired in.
    pub registry: bsp_ipc::registry::NodeRegistry,
    /// `WindowId` ↔ Smithay `Window` map and class/instance lookup; also
    /// `bsp-ipc`'s `Adapter`.
    pub adapter: WindowAdapter,
    /// Open `subscribe`d control-socket connections (`crate::ipc`).
    pub subscribers: bsp_ipc::server::Subscribers,
    /// The layout number `bspc subscribe keyboard_layout` reported last;
    /// `None` makes the next event-loop turn report it again
    /// (`crate::ipc::report_keyboard_layout`).
    pub reported_layout: Option<u32>,

    /// Every hotkey loaded from sxhkdrc (`crate::hotkeys::init`), in the
    /// same order `hotkey_matcher` was built from — a `Fire { index }`
    /// outcome indexes into this `Vec`.
    pub hotkeys: Vec<bsp_hotkeys::config::LoadedHotkey>,
    /// The chord-chain state machine driven by every keyboard event
    /// (`crate::hotkeys::filter`) and every bound pointer button
    /// (`crate::hotkeys::button`, `crate::hotkeys::wheel`).
    pub hotkey_matcher: bsp_hotkeys::matcher::Matcher,
    /// Every gesture and switch binding loaded from sxhkdrc, in the order
    /// `trigger_matcher` was built from (its `Fire { index }` and
    /// `switch` results index into this `Vec`).
    pub triggers: Vec<bsp_hotkeys::config::LoadedTrigger>,
    /// Gesture recognition, the swallow decision for the gesture in
    /// progress, and the switch bindings (`crate::hotkeys::gesture`,
    /// `crate::hotkeys::switch`).
    pub trigger_matcher: bsp_hotkeys::trigger::TriggerMatcher,
    /// The bindings as read from sxhkdrc, before `Hyper`/`Meta` were
    /// rewritten to real modifiers: what `crate::hotkeys::keymap_changed`
    /// resolves again for a new keymap, without reading the file.
    pub hotkeys_as_loaded: bsp_hotkeys::config::Bindings,
    /// `bspc config hotkeys_inline_bspc` (`docs/bsp-hotkeys.md` "Binding
    /// execution"): `true` runs a [`bsp_hotkeys::dispatch::Dispatch::InlineBspc`]
    /// binding straight through `bsp-ipc`'s executor in-process; `false`
    /// forces every binding through a shell instead. Lives here rather
    /// than in `bsp_core::wm::Wm`'s `Settings` because it affects nothing
    /// in the tree engine — `bsp-core`'s own settings module doc comment
    /// reserves exactly this kind of compositor-only setting for
    /// `bsp-compositor`.
    pub hotkeys_inline_bspc: bool,
    /// `bspc config pointer_modifier`/`pointer_action1..3`/
    /// `click_to_focus`/`pointer_motion_interval`/`swallow_first_click`
    /// (`crate::pointer_action`) — compositor-local for the same
    /// reason as `hotkeys_inline_bspc` above.
    pub pointer_settings: crate::pointer_action::PointerSettings,
    /// Children of `bspc wm --spawn`/`--respawn` by name (`crate::spawn::supervised`).
    pub supervised: std::collections::HashMap<String, crate::spawn::Supervised>,
    /// Buttons whose press was swallowed (`swallow_first_click`, a drag binding):
    /// their release is not forwarded either, or the client would see a release
    /// with no press.
    pub swallowed_buttons: std::collections::HashSet<u32>,
    /// Where each held key's press went, by keycode (`crate::hotkeys::filter`):
    /// its release goes the same way, across reloads, locks and keymap changes
    /// (`bsp_hotkeys::route`).
    pub hotkey_keys: bsp_hotkeys::route::Pairing,
    /// The hotkey whose key is held down, run again at the key repeat rate.
    pub hotkey_repeat: crate::hotkeys::HotkeyRepeat,
    /// What each key sets in the modifier state, read from the seat keymap
    /// per keycode and layout (`crate::hotkeys::KeyModsCache`): whether
    /// `crate::hotkeys::filter` treats it as a modifier key, and the
    /// modifiers it is matched without. Emptied by
    /// `crate::hotkeys::keymap_changed`.
    pub hotkey_key_mods: crate::hotkeys::KeyModsCache,
    /// The same for pointer buttons, by evdev code, as decided by sxhkdrc
    /// `buttonN` bindings (`crate::hotkeys::button`); a withheld press is also
    /// in `swallowed_buttons`.
    pub hotkey_buttons: bsp_hotkeys::route::Pairing,
    /// Wheel movement short of a whole notch, for `button4`..`button7`
    /// bindings (`crate::hotkeys::wheel`).
    pub wheel_steps: bsp_hotkeys::route::WheelSteps,
    /// Hotkey commands in key order, held while a synchronous (`;`) command
    /// runs (`crate::hotkeys::run_command`).
    pub hotkey_commands: bsp_hotkeys::dispatch::CommandQueue<crate::hotkeys::QueuedCommand>,
    /// Where a synchronous hotkey command's reaper thread reports its exit;
    /// made on first use (`crate::hotkeys::sync_exit_sender`).
    pub sync_exit_tx: Option<smithay::reexports::calloop::channel::Sender<u64>>,
    /// `sync_wayland_from_core` is wanted: it runs once, after the event-loop
    /// turn or before the next input event (`shell::run_deferred_sync`).
    pub sync_pending: bool,
    /// The focus before the first change of this turn that may move the
    /// pointer (`bspc` commands, map, unmap): the pointer follows the focus
    /// after the deferred sync, once the windows are where the tree says.
    pub warp_from: Option<crate::input::FocusKey>,
    /// Replies to `bspc` clients that read slowly, still being written.
    pub pending_replies: Vec<crate::ipc::PendingReply>,
    /// Whether the timer that revisits queued IPC output is armed.
    pub ipc_flush_armed: bool,
    /// When `extras::periodic_syncs` last ran, and whether a timer is already
    /// armed for the next run.
    pub last_periodic_sync: Option<std::time::Instant>,
    /// See `last_periodic_sync`.
    pub periodic_timer_armed: bool,
    /// Surfaces with unsignalled explicit-sync acquire points, given up all
    /// at once when the primary GPU goes (`crate::explicit_sync`).
    #[cfg(feature = "real")]
    pub sync_waits: crate::explicit_sync::Waiting,

    /// The backend: `crate::winit_backend::WinitData` (nested, cargo
    /// feature `nested`) or `crate::udev_backend::DrmData` (real
    /// hardware, cargo feature `real`) — mutually exclusive builds, see
    /// `main.rs`.
    pub backend_data: Bd,
}

impl<Bd: Backend + 'static> State<Bd> {
    /// Asks for `sync_wayland_from_core` to run once the current event-loop turn
    /// is over, or before the next input event, outside any Smithay lock
    /// (`shell::run_deferred_sync`). Every change to the tree reconciles the
    /// surfaces this way; several requests in one turn make one sync.
    pub fn request_sync(&mut self) {
        self.sync_pending = true;
    }

    /// [`Self::request_sync`], and then moves the pointer to what is focused if
    /// `pointer_follows_focus`/`pointer_follows_monitor` ask for it
    /// (`input::warp_pointer_for_focus`). `before` is the focus before the
    /// change; the first one of the turn is kept.
    pub fn request_warp(&mut self, before: crate::input::FocusKey) {
        self.warp_from.get_or_insert(before);
        self.request_sync();
    }

    /// Creates the compositor state and every protocol global, and starts
    /// listening on a Wayland socket.
    pub fn new(
        display_handle: DisplayHandle,
        handle: LoopHandle<'static, State<Bd>>,
        backend_data: Bd,
        wm: bsp_core::wm::Wm,
        hotkeys: bsp_hotkeys::config::Bindings,
    ) -> Self {
        let protocols = crate::protocols::Protocols::new(&display_handle, handle.clone());
        let compositor_state = CompositorState::new::<Self>(&display_handle);
        let shm_state = ShmState::new::<Self>(&display_handle, Vec::new());
        let mut seat_state = SeatState::new();
        // Only fullscreen: bspwm has no maximize, minimize or window menu, and a
        // client that is told they exist draws buttons for them that do nothing.
        let xdg_shell_state = XdgShellState::new_with_capabilities::<Self>(
            &display_handle,
            [smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::WmCapabilities::Fullscreen],
        );

        let mut seat = seat_state.new_wl_seat(&display_handle, "seat0");
        let pointer = seat.add_pointer();
        seat.add_touch();
        // Without a keyboard every keyboard path degrades to a no-op
        // (each looks the keyboard up and returns if absent).
        if let Err(err) = seat.add_keyboard(Default::default(), 200, 25) {
            tracing::error!("failed to initialize the keyboard: {err}");
        }

        let hotkeys_as_loaded = hotkeys.clone();
        let bsp_hotkeys::config::Bindings { hotkeys, triggers } = hotkeys;
        let hotkey_matcher = crate::hotkeys::build_matcher(&hotkeys);
        let trigger_matcher = bsp_hotkeys::trigger::TriggerMatcher::new(&triggers);

        State {
            display_handle,
            running: true,
            handle,
            start_time: Instant::now(),
            clock: Clock::new(),
            space: Space::default(),
            popups: PopupManager::default(),
            grabbed_popups: Vec::new(),
            pending_toplevels: Vec::new(),
            compositor_state,
            shm_state,
            protocols,
            xwayland: crate::xwayland::XWaylandState::default(),
            off_monitors: Vec::new(),
            dmabuf_state: smithay::wayland::dmabuf::DmabufState::new(),
            seat_state,
            xdg_shell_state,
            seat,
            pointer,
            cursor_status: CursorImageStatus::default_named(),
            cursor_hide: crate::cursor_hide::CursorHide::default(),
            wm,
            registry: bsp_ipc::registry::NodeRegistry::new(),
            adapter: WindowAdapter::new(),
            subscribers: bsp_ipc::server::Subscribers::new(),
            reported_layout: None,
            hotkeys,
            hotkey_matcher,
            triggers,
            trigger_matcher,
            hotkeys_as_loaded,
            hotkeys_inline_bspc: true,
            pointer_settings: crate::pointer_action::PointerSettings::default(),
            supervised: std::collections::HashMap::new(),
            swallowed_buttons: std::collections::HashSet::new(),
            hotkey_keys: bsp_hotkeys::route::Pairing::default(),
            hotkey_repeat: crate::hotkeys::HotkeyRepeat::default(),
            hotkey_key_mods: crate::hotkeys::KeyModsCache::default(),
            hotkey_buttons: bsp_hotkeys::route::Pairing::default(),
            wheel_steps: bsp_hotkeys::route::WheelSteps::default(),
            hotkey_commands: bsp_hotkeys::dispatch::CommandQueue::default(),
            sync_exit_tx: None,
            sync_pending: false,
            warp_from: None,
            pending_replies: Vec::new(),
            ipc_flush_armed: false,
            last_periodic_sync: None,
            periodic_timer_armed: false,
            #[cfg(feature = "real")]
            sync_waits: crate::explicit_sync::Waiting::default(),
            backend_data,
        }
    }
}

impl<Bd: Backend + 'static> BufferHandler for State<Bd> {
    fn buffer_destroyed(
        &mut self,
        _buffer: &smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer,
    ) {
    }
}

impl<Bd: Backend + 'static> CompositorHandler for State<Bd> {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor_state
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        // Every client is created through `insert_client`, which attaches
        // a `ClientState`; a foreign one gets a shared default instead of
        // a panic.
        static FALLBACK: std::sync::OnceLock<CompositorClientState> = std::sync::OnceLock::new();
        match client.get_data::<ClientState>() {
            Some(data) => &data.compositor_state,
            None => FALLBACK.get_or_init(CompositorClientState::default),
        }
    }

    fn new_surface(&mut self, surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface) {
        // Explicit sync: a commit waits for its buffer's acquire point.
        #[cfg(feature = "real")]
        crate::explicit_sync::add_acquire_hook::<Bd>(surface);
        #[cfg(not(feature = "real"))]
        let _ = surface;
    }

    fn commit(
        &mut self,
        surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
    ) {
        crate::shell::on_commit(self, surface);
        crate::layers::on_commit(self, surface);
        self.backend_data.early_import(surface);
        self.backend_data.queue_redraw();
    }
}

impl<Bd: Backend + 'static> ShmHandler for State<Bd> {
    fn shm_state(&self) -> &ShmState {
        &self.shm_state
    }
}

impl<Bd: Backend + 'static> smithay::wayland::dmabuf::DmabufHandler for State<Bd> {
    fn dmabuf_state(&mut self) -> &mut smithay::wayland::dmabuf::DmabufState {
        &mut self.dmabuf_state
    }

    fn dmabuf_imported(
        &mut self,
        _global: &smithay::wayland::dmabuf::DmabufGlobal,
        dmabuf: smithay::backend::allocator::dmabuf::Dmabuf,
        notifier: smithay::wayland::dmabuf::ImportNotifier,
    ) {
        if self.backend_data.dmabuf_imported(&dmabuf) {
            // A failed `successful` only means the client went away.
            let _ = notifier.successful::<State<Bd>>();
        } else {
            notifier.failed();
        }
    }
}

impl<Bd: Backend + 'static> OutputHandler for State<Bd> {}

// Every Smithay protocol's `Dispatch`/`GlobalDispatch`; the protocols written in
// this crate implement those traits for `State` themselves.
smithay::delegate_dispatch2!(@<Bd: Backend + 'static> State<Bd>);

impl<Bd: Backend + 'static> SelectionHandler for State<Bd> {
    type SelectionUserData = ();

    /// A Wayland client set the clipboard/primary selection: tell X11 clients.
    fn new_selection(
        &mut self,
        ty: smithay::wayland::selection::SelectionTarget,
        source: Option<smithay::wayland::selection::SelectionSource>,
        _seat: Seat<Self>,
    ) {
        self.selection_to_xwm(ty, source.map(|s| s.mime_types()));
    }

    /// A Wayland client wants an X11 client's selection contents.
    fn send_selection(
        &mut self,
        ty: smithay::wayland::selection::SelectionTarget,
        mime_type: String,
        fd: std::os::fd::OwnedFd,
        _seat: Seat<Self>,
        _user_data: &Self::SelectionUserData,
    ) {
        self.selection_from_xwm(ty, mime_type, fd);
    }
}

impl<Bd: Backend + 'static> SeatHandler for State<Bd> {
    type KeyboardFocus = crate::focus::FocusTarget;
    type PointerFocus = crate::focus::PointerSurface;
    type TouchFocus = crate::focus::PointerSurface;

    fn seat_state(&mut self) -> &mut SeatState<State<Bd>> {
        &mut self.seat_state
    }

    fn cursor_image(&mut self, _seat: &Seat<Self>, image: CursorImageStatus) {
        tracing::debug!(
            image = match &image {
                CursorImageStatus::Hidden => "hidden".to_string(),
                CursorImageStatus::Named(icon) => format!("named {}", icon.name()),
                CursorImageStatus::Surface(_) => "surface".to_string(),
            },
            "cursor image requested"
        );
        self.cursor_status = image;
        self.backend_data.queue_redraw();
    }

    fn focus_changed(&mut self, seat: &Seat<Self>, focused: Option<&Self::KeyboardFocus>) {
        use smithay::wayland::seat::WaylandFocus;
        let surface = focused.and_then(|target| target.wl_surface()).map(|s| s.into_owned());
        crate::protocols::keyboard_focus_changed(self, seat, surface.as_ref());
        self.activate_x11_focus(surface.as_ref());
        self.update_activated(surface.as_ref());
        crate::xwayland::keyboard_focus_changed(self, focused);
    }

    fn led_state_changed(&mut self, _seat: &Seat<Self>, led_state: LedState) {
        // The lights show the real keyboards' locks, not a virtual one's.
        if self.protocols.virtual_keyboards.is_active() {
            return;
        }
        self.backend_data.update_led_state(led_state);
    }
}

/// Exports what desktop portals and session tooling look for, so programs
/// started from `bspwmrc` inherit it: `XDG_CURRENT_DESKTOP=bspwm-rs` (how
/// `xdg-desktop-portal` picks a portal backend — see
/// `contrib/portals/bspwm-rs-portals.conf`) and `XDG_SESSION_TYPE=wayland`.
/// Both are only set if the environment did not already say otherwise (a
/// console login's `XDG_SESSION_TYPE=tty` counts as "unset").
pub fn export_session_env() {
    for (key, value) in [("XDG_CURRENT_DESKTOP", "bspwm-rs"), ("XDG_SESSION_TYPE", "wayland")] {
        // A console login (logind) says `XDG_SESSION_TYPE=tty`, which is not
        // what a Wayland compositor is: treat it like unset.
        let unset = match std::env::var(key) {
            Err(_) => true,
            Ok(current) => key == "XDG_SESSION_TYPE" && current == "tty",
        };
        if unset {
            // SAFETY: `set_var` is unsound only if another thread reads or
            // writes the environment concurrently; this runs once at
            // startup, before the event loop and before any child process
            // (`bspwmrc`) or helper thread exists.
            unsafe {
                std::env::set_var(key, value);
            }
        }
    }
}

/// The variables [`export_activation_env`] hands to D-Bus and systemd.
const ACTIVATION_VARS: [&str; 6] =
    ["WAYLAND_DISPLAY", "DISPLAY", bsp_ipc::wire::SOCKET_ENV_VAR, "XDG_CURRENT_DESKTOP", "XDG_SESSION_TYPE", "PATH"];

/// Makes programs that D-Bus or systemd start (Nautilus, portals, anything
/// `DBusActivatable`) open on this session: puts this compositor's
/// [`ACTIVATION_VARS`] into the user's activation environment with
/// `dbus-update-activation-environment --systemd`.
///
/// All of one user's logins share that environment, so with two sessions
/// on two VTs the last one to start used to win, and kept winning after it
/// exited. The DRM backend calls this at startup and each time its session
/// becomes active again, so the session on screen is the one programs open
/// on. A program already running in the other session (single-instance
/// apps like Nautilus) still opens its new window there. Not waited on; a
/// missing `dbus-update-activation-environment` is only logged.
#[cfg_attr(not(feature = "real"), allow(dead_code))]
pub fn export_activation_env() {
    let mut command = std::process::Command::new("dbus-update-activation-environment");
    command.arg("--systemd");
    for key in ACTIVATION_VARS {
        if let Ok(value) = std::env::var(key) {
            command.arg(format!("{key}={value}"));
        }
    }
    command.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    match crate::spawn::clean_signal_mask(&mut command).spawn() {
        Ok(child) => crate::hotkeys::reap(child),
        Err(err) => tracing::warn!("cannot update the D-Bus activation environment: {err}"),
    }
}

/// Whether `client` may use privileged protocols (screen capture, input
/// injection, window lists, output configuration, session lock …): any
/// client except one that came in through a security-context socket.
pub fn is_privileged(client: &Client) -> bool {
    !client.get_data::<ClientState>().is_some_and(|c| c.sandboxed)
}

/// Registers a new Wayland client connection with the display.
pub fn insert_client(display_handle: &DisplayHandle, stream: std::os::unix::net::UnixStream) {
    let mut display_handle = display_handle.clone();
    if let Err(err) = display_handle.insert_client(stream, Arc::new(ClientState::default())) {
        tracing::warn!("failed to add Wayland client: {err}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A backend with only the required methods, to test the defaults.
    struct Bare;

    impl Backend for Bare {
        fn seat_name(&self) -> String {
            "seat0".to_string()
        }
        fn reset_buffers(&mut self, _: &smithay::output::Output) {}
        fn early_import(&mut self, _: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface) {}
        fn update_led_state(&mut self, _: LedState) {}
    }

    #[test]
    fn default_vrr_off_is_a_no_op_and_on_is_refused() {
        let output = smithay::output::Output::new(
            "WL-1".to_string(),
            smithay::output::PhysicalProperties {
                size: (0, 0).into(),
                subpixel: smithay::output::Subpixel::Unknown,
                make: "test".to_string(),
                model: "test".to_string(),
                serial_number: "test".to_string(),
            },
        );
        assert_eq!(Bare.set_output_vrr(&output, false), (false, Ok(())));
        let (now, result) = Bare.set_output_vrr(&output, true);
        assert!(!now);
        assert!(result.is_err_and(|msg| msg.contains("DRM backend")));
    }
}
