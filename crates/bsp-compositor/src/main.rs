//! `bspwm-rs`: the Wayland compositor binary.
//!
//! The nested compositor (`docs/design.md` roadmap): a nested (winit) compositor with
//! xdg-shell, tiling through `bsp-core`, focus and borders — plus a
//! first slice of the hotkeys and config: sxhkdrc is read at startup and every keyboard
//! event is matched against it (`crate::hotkeys`), and `bspwmrc` is run
//! at startup (`crate::bspwmrc`). Real hardware (DRM/KMS), input devices
//! beyond the nested backend's, XWayland and every protocol past
//! xdg-shell are later work — see `docs/bsp-compositor.md`.
//!
//! This is the only crate allowed `unsafe` (`docs/design.md` hard rule 2:
//! every block needs a `// SAFETY:` comment); `undocumented_unsafe_blocks`
//! is warned on here to help catch a missing one as soon as it lands.
#![deny(missing_docs)]
#![warn(clippy::undocumented_unsafe_blocks)]

// Every module below `state` builds a generic `State<B: state::Backend>`
// (`docs/design.md` roadmap, the hardware backend Stage C) and is shared by both
// backends; only `winit_backend`/`udev_backend` themselves are specific
// to one.
mod adapter;
mod bspwmrc;
mod spawn;
mod constraints;
mod cursor;
mod cursor_hide;
#[cfg(feature = "real")]
mod devices;
#[cfg(any(feature = "real", test))]
mod edid;
#[cfg(feature = "real")]
mod drm_lease;
#[cfg(feature = "real")]
mod explicit_sync;
mod ext_capture;
mod export_dmabuf;
mod extras;
mod focus;
mod gamma;
mod hardware;
mod headless;
mod hotkeys;
mod input;
// Devices come and go only on the DRM backend.
#[cfg_attr(not(feature = "real"), allow(dead_code))]
mod input_config;
#[cfg(feature = "real")]
mod libinput_config;
mod layers;
#[cfg_attr(not(feature = "real"), allow(dead_code))]
mod lifecycle;
mod ipc;
mod output_management;
mod output_power;
mod pointer_action;
mod pointer_warp;
mod protocols;
mod render;
mod screencopy;
mod session_lock;
mod shell;
mod state;
mod taskbar;
mod tearing;
mod toplevel_icon;
mod toplevel_drag;
mod virtual_keyboard;
mod virtual_pointer;
mod workspaces;
mod xwayland;
mod xworker;
#[cfg(feature = "real")]
mod udev_backend;
#[cfg(feature = "nested")]
mod winit_backend;

// `nested` (winit) and `real` (DRM/KMS, `docs/design.md` roadmap, hardware
// backend) are kept mutually exclusive for now: both build a full `State<B>`
// compositor, and nothing yet needs both compiled into the same binary
// (no runtime backend selection exists) — see `Cargo.toml`'s `real`
// feature comment for the full reasoning.
#[cfg(not(any(feature = "nested", feature = "real")))]
compile_error!(
    "bsp-compositor requires the `nested` or `real` feature (docs/design.md roadmap, the hardware backend)"
);
#[cfg(all(feature = "nested", feature = "real"))]
compile_error!(
    "bsp-compositor: build with exactly one of `nested`/`real` at a time for now, not both (docs/design.md roadmap, the hardware backend)"
);

/// A start-up step failed (the reason is already logged): the process exits
/// with status 1, as bspwm's `err()` does (`src/helpers.c`).
pub struct StartupFailed;

fn main() -> std::process::ExitCode {
    // Run as the lazy-start shim when invoked through the `Xwayland` symlink.
    xwayland::run_shim_if_invoked();

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("BSPWM_LOG")
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    // A panic ends the session (release builds abort), so the log must say
    // where it came from, whatever `RUST_BACKTRACE` says.
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let backtrace = std::backtrace::Backtrace::force_capture();
        tracing::error!("bspwm-rs panicked: {info}\n{backtrace}");
        default_hook(info);
    }));

    #[cfg(feature = "nested")]
    let started = winit_backend::run();
    #[cfg(feature = "real")]
    let started = udev_backend::run();
    xwayland::remove_shim_dir();
    if started.is_err() {
        return std::process::ExitCode::FAILURE;
    }

    // `bspc quit STATUS`: the compositor's own exit status (bspwm: `bspwm.c`'s
    // `exit_status`).
    let status = state::EXIT_STATUS.load(std::sync::atomic::Ordering::Relaxed);
    if status != 0 {
        std::process::exit(status);
    }
    std::process::ExitCode::SUCCESS
}
