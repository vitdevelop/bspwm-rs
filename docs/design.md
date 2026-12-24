# bspwm for Wayland — Design

As of 2026-01-07.

## Overview

The goal is a Wayland compositor with exact bspwm behavior, written in Rust on Smithay, stable enough for everyday use and lighter on CPU and memory than typical compositors.

Decisions so far:

| Topic | Decision | Why |
| --- | --- | --- |
| Language | Rust | Memory safety: a compositor crash takes down the whole session |
| Library | Smithay | Pure Rust, no fragile FFI; backed by System76 (COSMIC) and used by niri |
| wlroots bindings | Not used | C-owned lifetimes and per-release API breaks make safe bindings costly |
| Keybindings | Bundled sxhkdrc-compatible parser | Wayland has no global key grabs; existing sxhkdrc keeps working |
| Control | `bspc`-compatible socket IPC | Existing `bspwmrc` and scripts work unchanged |
| GPUs | Renderer behind Smithay's traits: OpenGL ES default, optional Vulkan, Pixman fallback | Intel, AMD, NVIDIA (555+) and hybrids with no per-vendor code |
| Effects | None | bspwm never had them; they cost CPU and GPU time |

How these docs are kept: this file holds the design, budget and roadmap. Each crate has its own file describing its modules and public functions. Every function added, changed or removed is recorded both in its crate's file and in `CHANGELOG.md`, in the same commit as the code.

## Development rules

Work one roadmap item at a time, in order; an item is done only when its tests pass, clippy is clean and its docs are updated. Start with the core.

**Repository layout**

```
Cargo.toml             (workspace)
crates/bsp-core/       (library, no Wayland dependencies)
crates/bsp-ipc/        (library)
crates/bsp-hotkeys/    (library)
crates/bsp-compositor/ (binary: bspwm-rs)
crates/bspc-rs/        (binary: bspc-rs)
docs/design.md         (this file)
docs/<crate>.md        (one per crate)
docs/migrating.md
CHANGELOG.md
```

**Documentation rule**: every function added, changed or removed updates the Public functions table in `docs/<crate>.md` and adds a row to `CHANGELOG.md` (date, crate, Added/Changed/Removed, function, summary) in the same commit. A design decision changes `docs/design.md`.

**Hard rules**

1. `bsp-core` never depends on `smithay`, `wayland-server` or `calloop`; a CI step checks `cargo tree -p bsp-core`.
2. `unsafe` only in `bsp-compositor`, each block with a `// SAFETY:` comment.
3. No `unwrap` or `expect` on runtime paths in `bsp-compositor`: a panic there ends the user's whole session. One `unreachable!` remains, in `XwmHandler::xwm_state` (`xwayland.rs`): Smithay's trait returns `&mut X11Wm`, not an `Option`. Smithay calls it from the window manager's own event source, which outlives the `X11Wm` (it ends only when the X connection closes), and from the commit hook of the server's Wayland surfaces. So the `X11Wm` of a stopped `Xwayland` is kept until its `disconnected` (`XWaylandState::stopped`), and that Wayland client is always disconnected first: the id asked for has a window manager. Whether that is acceptable, or the session should get a different structure, is the maintainer's decision. `bsp_core::tree::Tree::node`/`node_mut` still `expect` a live `NodeId` (a stale id is a caller bug); the other unwraps on tree invariants became early returns with a `debug_assert!`.
4. `#![deny(missing_docs)]` in every crate; `cargo clippy -- -D warnings` passes.
5. bspwm 0.9.12 is the behavior reference. For any behavior, default value or wire format, read its source (`github.com/baskerville/bspwm`, tag `0.9.12`) instead of guessing, and name the source file and function in a code comment.
6. The Performance budget rules are requirements: no allocation per frame in the render path, no timers at idle, no effects.
7. If Smithay lacks something, or a behavior cannot match bspwm, raise it before working around it; once agreed, add it to the Deliberate deviations table. Never add a workaround silently.

**Core definition of done**: every tree operation implemented with a unit test per operation mirroring bspwm's behavior, property tests for the invariants in `docs/bsp-core.md`, and the Public functions table filled in.

## Architecture

All bspwm logic lives in pure Rust crates that never import Smithay; only `bsp-compositor` touches Wayland. This is a functional core with an imperative shell: the core takes plain events and returns plain effects.

| Crate | Role | Depends on |
| --- | --- | --- |
| `bsp-core` | Tree, monitors, desktops, node states and flags, presel, receptacles, rules, settings | nothing Wayland-related (serde only, for JSON dumps) |
| `bsp-ipc` | Socket protocol byte-compatible with bspwm, command parser, `subscribe`, `wm -d` JSON | `bsp-core` |
| `bsp-hotkeys` | sxhkdrc parser and chord matcher | `xkbcommon` keysym names only |
| `bsp-compositor` | Binary: rendering, input, outputs, protocols, XWayland, event loop | Smithay + the three crates above |
| `bspc-rs` | Binary: command-line client, same arguments and exit codes as `bspc` | `bsp-ipc` wire module only |

```mermaid
flowchart LR
  W[Wayland clients<br/>and hardware] --> A[bsp-compositor<br/>adapter]
  K[bspc / scripts] --> I[bsp-ipc]
  A -- Event --> C[bsp-core]
  I -- Command --> C
  A -- key --> H[bsp-hotkeys]
  H -- Command --> C
  C -- Effect list --> A
  C -- Report --> I
```

Events flow in (`WindowMapped`, `OutputAdded`, `KeyPressed`), the core mutates its state, and it returns effects (`Configure { id, rect }`, `Focus`, `SetBorder`, `EmitEvent`, `Spawn`) that the adapter applies.

Rules that keep it decoupled:

- `bsp-core` uses its own `WindowId(u32)` and `Rect`; the adapter keeps the map from `WindowId` to Smithay windows.
- The core never calls out; it only returns effects, so it is deterministic and testable without a display.
- CI fails if `cargo tree -p bsp-core` lists `smithay`, `wayland-server` or `calloop`.
- Porting to another library means rewriting `bsp-compositor` only.

## Performance budget

Targets (first VM measurement below): 0% CPU at idle and under 40 MB resident memory without XWayland. They are checked with perf and heaptrack before each release in fixed scenarios: idle with 10 windows and waybar, fullscreen video playback, and sustained fast typing (input-to-screen latency).

**First measurement (2026-09-16, QEMU VM, release build, virtio-gpu with software GL, no XWayland)**: bare compositor idle 0 CPU ticks over 20 s and 0 wakeups/s; with waybar idle 0 ticks/20 s; 10 windows + waybar idle 6 ticks/30 s and about 17 wakeups/s (client-driven, not diagnosed further); teardown after closing clients about 29 wakeups/s for a few seconds. Resident memory is **134 MB bare, 159 MB with waybar, 189 MB peak**, well over the 40 MB target; the VM uses llvmpipe (19 threads, shader and buffer caches) so this overstates real-GPU use, but it has not been measured on hardware and the target is unmet until it is. An animating client (`es2gears`) cost 180% CPU, which is llvmpipe rendering the client and compositing in software, not representative. Not yet done: heaptrack/perf on real hardware, fullscreen video, input latency.

**Heap attribution (2026-09-24, heaptrack with symbols, same VM)**: peak heap 98.7 MB, of which 70.4 MB is allocated inside Mesa (llvmpipe shader JIT, reached from `eglCreateContext` and later GL calls) and another 24.2 MB by a second Mesa/LLVM allocation site; the bspwm-rs code and its other libraries (libinput's wacom database, libseat, glib) account for about 4 MB. RSS also counts about 51 MB of file-backed pages, mostly `libLLVM` (27 MB) and, in this chroot, the host's NVIDIA EGL libraries (about 16 MB; `__EGL_VENDOR_LIBRARY_FILENAMES` pointing at Mesa drops 12 MB). `malloc_trim(0)` returned only 5 MB and `MALLOC_ARENA_MAX=1` about 6 MB, so this is live driver data, not fragmentation, and `LP_NUM_THREADS=1` changed threads (19 to 7) but not memory. The 134 MB is therefore a software-GL artefact: the compositor's own footprint is small, but the 40 MB target can only be confirmed with a real GPU driver (iris/radeonsi), which needs hardware.

| Area | Rule | Saves |
| --- | --- | --- |
| Rendering | One damage tracker per output; redraw only changed regions | GPU and CPU per frame |
| Rendering | Direct scanout for fullscreen windows through Smithay's DRM compositor | Composition of video and games |
| Rendering | Borders are solid-color rectangles; no blur, shadows, rounding or animation | Shader and texture work |
| Idle | Fully event-driven calloop loop; no timers when nothing happens | Wakeups at idle |
| Idle | Frame callbacks only to visible windows | Hidden clients stop rendering |
| Memory | Tree is an arena of nodes addressed by `u32` indices; no `Rc<RefCell>` | Allocations and pointer chasing |
| Memory | Render element buffers reused across frames | Per-frame allocation |
| Memory | XWayland starts only when an X11 client connects | About 20–50 MB when unused |
| Build | Unused Smithay features off; `lto = "fat"`, `codegen-units = 1`, `panic = "abort"`, `strip = true` | Binary size and startup |

The nested winit backend used for development sits behind a cargo feature and is left out of release builds.

## Compatibility

The reference for "exact behavior" is bspwm 0.9.12, the current stable release ([Arch package](https://archlinux.org/packages/extra/x86_64/bspwm/)), and it is checked by differential testing rather than by reading alone.

- **Differential testing**: real bspwm runs headless on Xvfb in CI. The same `bspc` command sequences go to it and to `bsp-core`, and their `wm -d` dumps and `query` outputs must match, apart from the deviations below.
- **Window IDs**: printed in bspwm's hex format (`0x00C00003`). XWayland windows use their real X11 IDs; native Wayland windows get IDs from a range X11 never uses.
- **Monitor names**: DRM connector names (`eDP-1`, `HDMI-A-1`, `DP-2`), which mostly match what xrandr reports.
- **Units**: `border_width`, `window_gap`, padding and split rectangles are logical pixels; with a scale of 2, a 2 px border is 4 physical pixels.
- **Rules**: native Wayland windows match `app_id` as class and instance, and title as name; XWayland windows keep real class and instance.

### Deliberate deviations

| bspwm behavior | Here | Why |
| --- | --- | --- |
| `bspc wm -r` restarts and keeps windows | Live reload: re-reads `bspwmrc` and sxhkdrc without restarting | Restarting a Wayland compositor kills every client |
| `--dump-state` / `--load-state` across restarts | Kept for debugging only | No restart to survive |
| EWMH and ICCCM atoms | foreign-toplevel and ext-workspace protocols; EWMH still served to XWayland clients | Wayland has no root window properties |
| `_NET_WM_STRUT` reserves space for panels | layer-shell exclusive zones | Wayland panels use layer-shell |
| sxhkd as a separate program | Bundled in `bsp-hotkeys` | No global key grabs on Wayland |
| sxhkd's synchronous (`;`) command stops sxhkd and freezes the keyboard until it exits | Only later hotkey commands wait, at most 32, for at most 10 s; keys keep working | A blocked compositor freezes every client |
| X auto-repeat sends a held key's release and press again and again, so a held `@` hotkey runs over and over, and repeats queue up behind a `;` command | A held hotkey repeats at the keyboard's rate, but an `@` hotkey runs once, on the real release, and no repeat is queued while a `;` command runs | Nothing runs on after the key is let go |
| A screen locker cannot grab the keyboard while another X11 client holds it | The lock ends an X11 client's keyboard grab and refuses new ones until the unlock | The password must reach only the lock screen |
| Any client can grab the keyboard | An X11 client's grab holds only together with a popup of it, and gives that popup the keys (`xwayland::watch_grab`) | Xwayland does not announce a grab on the root window |
| bspwm and sxhkd both grab buttons on the root window; the later grab of a combination fails | An sxhkdrc `buttonN` binding wins over `pointer_modifier` + `pointer_action1..3` and click to focus for the same modifiers and button | One process decides; the sxhkdrc line is the more specific wish |
| `xdo`, `xprop`, `wmctrl` on window IDs | Work on XWayland windows only | They are X11 tools |

## Configuration beyond bspwm

A typical `bspwmrc` calls `xrandr`, `setxkbmap` and `xinput`, which do nothing on Wayland, so their jobs move into new `bspc` domains and standard protocols.

| X11 tool in `bspwmrc` | Replacement | Example |
| --- | --- | --- |
| virtual displays (Hyprland's `hyprctl output create headless`) | `bspc output --create-headless [WxH@HZ]`, `bspc output HEADLESS-1 --remove` | `bspc output --create-headless 1280x720@30` |
| `xrandr` | `bspc output <name> …` (`-m`/`--mode WxH@HZ`, `-s`/`--scale`, `-p`/`--position X Y`, `-t`/`--transform`), plus wlr-output-management so kanshi and wlr-randr work | `bspc output eDP-1 -m 1920x1080@60 -s 1.25 -p 0 0` |
| `xrandr --output NAME --off`, `--auto` | `bspc output <name> --off`, `--on`, also `wlr-randr --off`/`--on` and kanshi `disable` | `bspc output eDP-1 --off` |
| `xrandr --set "vrr_capable"` / the X driver's `VariableRefresh` option | `bspc output <name> --vrr on\|off` (DRM outputs whose connector is `vrr_capable`; off by default), also `wlr-randr --adaptive-sync` | `bspc output DP-1 --vrr on` |
| `setxkbmap` | `bspc input keyboard --layout L --variant V --options O --model M --rules R` (an unknown layout or variant keeps the old keymap and fails; libxkbcommon ignores unknown options and models) | `bspc input keyboard --layout us,ro --options grp:alt_shift_toggle` |
| `xset r rate` | `bspc input keyboard -r <rate> <delay>` (`--repeat`) | `bspc input keyboard -r 40 250` |
| `xinput set-prop` | `bspc input <class or device name> <options>`: classes `keyboard`, `pointer` (not touchpads), `touchpad`, `touch`, `tablet`; options `-a`/`--accel`, `--accel-profile`, `--tap`, `--tap-button-map`, `--drag`, `--drag-lock`, `--natural-scroll`, `--dwt`, `--scroll-method`, `--scroll-button`, `--click-method`, `--left-handed`, `--middle-emulation`, `--events`, `--scroll-factor`. A class setting also reaches devices plugged in later; a device-name setting wins over it. Bare `bspc input` lists devices with their classes | `bspc input touchpad --tap on --natural-scroll on --accel 0.3` |
| `xsetroot -cursor_name` | Not implemented as `bspc config` settings (`cursor_theme`/`cursor_size` were planned); the compositor reads `XCURSOR_THEME` and `XCURSOR_SIZE` from its environment at start | `XCURSOR_THEME=Adwaita XCURSOR_SIZE=24` in the session environment |

These are extensions to `bspc`; stock bspwm rejects them, so a shared `bspwmrc` can guard them with a check for the Wayland session.

## Session, security and operations

Screen sharing and file pickers work through xdg-desktop-portal, the IPC socket is private to you, and every crash leaves a log.

- **Portals**: xdg-desktop-portal-wlr for screen sharing and screenshots (it uses the screencopy protocol), xdg-desktop-portal-gtk for file pickers. `XDG_CURRENT_DESKTOP` is set so the portal picks these.
- **Environment export**: before running `bspwmrc`, the compositor sets `WAYLAND_DISPLAY`, `BSPWM_SOCKET`, `XDG_CURRENT_DESKTOP` and `XDG_SESSION_TYPE`, and pushes them to D-Bus and systemd so portals and services see them.
- **IPC socket**: created in `XDG_RUNTIME_DIR` with mode 0600, in a directory only you can read.
- **Privileged protocols**: screencopy, virtual keyboard and pointer, gamma control and output management are offered only to clients the compositor started itself or that come through the portal. Sandboxed (Flatpak) clients are refused them through the security-context protocol. So are both data-control protocols (wlr and ext: they read every clipboard) and DRM lease (a lease is DRM master over a display).
- **Packages**: `packaging/install.sh` puts every file in place, and the Arch, Debian, Ubuntu, Fedora, openSUSE and Alpine packages are all made from what it installs, so they cannot differ. `packaging/release/build.sh` builds the package of the system it runs on; the release workflow runs it in a container per system, because the names and versions of the libraries differ, and publishes only if every one was built, tested and installed.
- **Logging**: the `tracing` crate, with levels set by `BSPWM_LOG` (for example `BSPWM_LOG=info,bsp_core=debug`), written to standard output. The session launcher (`bspwm-rs-session`) sends it to `$XDG_STATE_HOME/bspwm-rs.log` (default `~/.local/state/bspwm-rs.log`), truncated at each session start (a second session started while one runs logs to `bspwm-rs-vtN.log` instead); from a login screen on a system with systemd it goes to the journal (`journalctl -t bspwm-rs`).
- **Crashes**: a panic hook logs the message and a backtrace (through `tracing`, so into the session log) before `panic = "abort"` exits; you send that log back when something breaks. A separate crash file with the last 200 log lines was planned and is not implemented.

## Reliability and daily use

A broken config must never lock you out, and every risky backend is tested in a VM before it reaches your real session.

- **Emergency keys**: hardcoded, independent of sxhkdrc: Ctrl+Alt+F1–F12 switch TTY, and Ctrl+Alt+Shift+Escape quits `bspwm-rs`. The quit key is implemented and live-verified (`crates/bsp-compositor/src/input.rs` `is_emergency_quit`, `docs/bsp-compositor.md` Hotkeys and config progress); TTY switching is implemented on the `real` backend (`input::vt_switch_target`, `udev_backend`) and live-verified in a VM; the nested backend has no VT to switch.
- **Fallback config** (planned, not implemented): if sxhkdrc or `bspwmrc` fails to load, minimal defaults apply (open a terminal, quit) and the error is shown on screen. Today a missing sxhkdrc leaves only the emergency keys above, a binding that does not parse is skipped, and a `bspwmrc` that cannot be run is only logged.
- **VM stage**: between nested testing and bare metal, `bspwm-rs` runs in a QEMU VM with a virtio GPU to exercise the real DRM backend safely.
- **Suspend and TTY switching**: logind pause and resume signals restore outputs and GPU state; the screen locks before sleep.
- **Frame timing**: each output renders on its own schedule, as close to its refresh as possible, so mixed 60 Hz and 144 Hz monitors both stay smooth; adaptive sync (VRR) is optional.
- **Turning a screen off** (`bspc output NAME --off`): not the same as unplugging. bspwm keeps the windows of a disabled output on its monitor (or moves whole desktops with `remove_disabled_monitors`), which leaves them where nobody can see them, or gives the other screen twenty desktops. Here the windows of desktop N go to desktop N of another monitor, and the empty monitor is kept aside with its desktops, names, layouts and gaps until the screen is on again. The windows do not go back: which ones came from there is not something the user can see. `remove_disabled_monitors` therefore stays without effect. There is always one real screen on: the last one cannot be turned off, a virtual output does not count, and when the last lit one is unplugged, those that are off are turned on and get its windows. `wlopm` (DPMS) remains the way to darken a screen that keeps its windows.
- **Variable refresh rate**: off by default, turned on per output (`bspc output NAME --vrr on`, `wlr-randr --adaptive-sync enabled`). The wish is kept by connector name in the DRM backend, so a monitor unplugged and plugged back gets it again, and it is applied again after a VT switch and a mode change. Smithay keeps `VRR_ENABLED` in the CRTC's pending atomic state, which a resume and a mode change leave alone; turning it on is test-committed first, so a driver that refuses fails the command, and the model always takes the state the backend reports back (`DrmCompositor::vrr_enabled`), refused or not. A change made while the session is paused is applied at the resume; if the driver refuses it then, the output reports off again (`bspc output`, wlr heads) while the wish stays remembered. A `wlr-output-management` configuration that fails part-way through (the mode switched, then adaptive sync refused) is undone for the outputs it names before `failed` is sent. Only a connector whose `vrr_capable` property is set can turn it on; HDMI needs a modeset for the change (Smithay's `VrrSupport::RequiresModeset`), which can blank the screen for a moment. Cursor-only frames are not skipped while it is on, so moving the pointer can raise the refresh rate.
- **Explicit sync (`linux-drm-syncobj-v1`)**: offered only when the primary GPU can wait on a syncobj point with an eventfd (`supports_syncobj_eventfd`; virtio-gpu cannot, so the VM never offers it). Smithay does the protocol, moves the acquire and release points into the surface's buffer, and signals the release point when the last reference to the buffer (texture or scanout framebuffer) is gone. It assumes a commit's acquire point is already signalled, so every surface gets a pre-commit hook that holds a commit with a new dmabuf behind a `DrmSyncPointBlocker` until its acquire point signals (the `blocker_cleared` call that the FIFO barriers already use then applies it). This is what Smithay's documentation asks and what anvil does. Beyond it, each wait is remembered on its surface so a point that never signals cannot hold its eventfd and client forever: a destroyed surface's waits are given up (their calloop sources removed), and a surface keeps at most 16, a newer wait giving up the oldest. The blocker is wrapped so that a given-up wait counts as released and the client's transaction queue is re-checked: a surviving surface whose transaction held it (a synchronized subsurface's parent) is never left frozen, at the cost of showing that buffer unwaited. The global follows the primary GPU (found by its render node; `backends` is keyed by card node): removing that GPU disables it, drops its device and removes the global five seconds later (a one-shot timer, so a client binding it meanwhile is not killed). `DrmSyncobjState::into_global` invalidates the imported timelines and means to wake their pending waits, but it writes 1 byte to each eventfd, which an eventfd refuses (it takes 8), and ignores the error, so nothing wakes. The surfaces with outstanding waits are therefore kept in a registry (weakly), and the removal gives up every one of their waits and re-checks their clients' transaction queues: what was held is shown unwaited. Timelines imported before the removal stay on the dead device, so a later commit with such a point cannot be waited on; it is shown unwaited and also gives up its surface's older waits, which it would otherwise queue behind forever. The GPU coming back creates a new global, and clients holding the old manager import new timelines on the new device. A client importing a timeline while the GPU is gone gets Smithay's `invalid_timeline` protocol error, which Smithay gives no gentler way around. A dmabuf without an acquire point is not waited on (implicit sync is left to the driver, as before).
- **DRM lease (`wp_drm_lease_v1`)**: a connector with the `non-desktop` property (a VR headset) never becomes an output or a bspwm monitor; it is offered for lease on its GPU's global, with its CRTC, a primary plane and a cursor plane if one is free. Unplugging withdraws it and revokes its lease; the other connectors of that lease are offered again (Smithay's `withdraw_connector` forgets the lease without doing so). Which ones comes from a record of every lease Smithay still lists, which outlives `revoke_all`, so this also works for a revoked lease whose client has not destroyed it yet; a connector already offered is not offered twice. A connector whose properties cannot be read when it connects keeps its classification if it is already recorded as non-desktop (an unknown one becomes an output), and a GPU node udev reports twice is opened only once. Revoking a lease is a DRM-master ioctl, so a VT switch the compositor makes, and its exit, revoke every lease in `hand_over_screen`, while master is still held; a session pause the compositor did not ask for arrives after master is gone, and then the lease clients can only be told their leases are finished (the kernel ends such a lease when its client closes it). While paused nothing is offered: the connectors are withdrawn rather than suspended with Smithay's `suspend`, whose bookkeeping offered a connector twice when a client ended a lease during the pause; the resume offers them again after its connector rescan, so a headset unplugged meanwhile is not. A removed GPU's global is disabled but never removed, because Smithay's `DrmLeaseState::disable_global` takes its `GlobalId` and keeps it private; the disabled globals left behind are bounded by how often a GPU is unplugged. Smithay's handler must return a lease state for any GPU it names; a state is therefore only ever replaced, never removed: a removed GPU keeps its disabled one until a GPU with the same node is added and its new state replaces it (objects of the old global then reach the new state, which ignores them). That keeps the lookup total; the one `unreachable!` left is the same construction as Xwayland's `xwm_state`.
- **Pointer warp (`wp_pointer_warp_v1`)**: a request is honoured only when the pointer's focus is on the target surface's tree, the serial is the pointer's last enter serial, and the position is inside the surface. A position outside is refused rather than clamped: the protocol says the compositor should reject it. Two more refusals keep the pointer usable: a global position on no output (the off-screen part of a floating window), where no other move ever leaves it, and one outside an active confinement's region, where every later move would be refused and the pointer stuck. The move uses the same path as every other pointer move, from the request dispatch, never inside a pointer grab. Under an active lock that path is not allowed: a locked pointer may not get `motion`, and giving focus to another surface of the tree would end a oneshot lock. There the warp only sets the pointer's location, as the lock's cursor position hint does, and only when the position is on the locked surface itself; anywhere else it is refused.
- **Session entry**: `bspwm-rs.desktop` in `/usr/share/wayland-sessions` for display managers, plus a plain launcher for starting from a TTY.
- **Code docs**: `#![deny(missing_docs)]` on every crate's public API, so each public function has a doc comment that its crate file mirrors.

## Documentation and maintenance

User docs cover only what differs from bspwm, and dependencies and performance change only on purpose.

- **Migration guide**: `docs/migrating.md` lists every change an existing `bspwmrc` needs: `xrandr`, `setxkbmap` and `xinput` to `bspc-rs output` and `input`; polybar to a layer-shell bar; picom removed; `bspc` versus `bspc-rs`. It doubles as the checklist for testing on a real config.
- **Man pages**: `bspwm-rs(1)` and `bspc-rs(1)`, generated from the same source as `--help`, documenting extensions and deviations and pointing to bspwm's man page for everything identical.
- **Keep the X11 session**: bspwm on X11 stays installed and selectable in the display manager until `bspwm-rs` has run for a few weeks without crashes.
- **Performance regressions**: CI benchmarks tree layout and IPC parsing on every change and fails on a notable slowdown; idle CPU and memory are still measured on real hardware.
- **Smithay pinned to a commit**: upgraded deliberately, one step at a time, with each upgrade recorded in the changelog. Since 2026-12-23 it is commit `907cdaa` of the development branch, not the 0.7 release, whose X11 window manager names the root window as the active window; Wine 11 then minimises a starting game (black screen until the desktop is switched twice).
- **Fuzzing**: both the IPC parser and the sxhkdrc parser are fuzzed, since both read input that can be malformed.

## Project basics

The project is GPL-3.0-or-later. Logic ported from bspwm and sxhkd stays under their BSD-2-Clause license, whose notice is in `NOTICE` and goes into every package; Smithay's MIT license and those of the other libraries are compatible.

| Item | Decision |
| --- | --- |
| License | GPL-3.0-or-later (BSD-2-Clause until 2026-12-24), with the copyright notices of bspwm and sxhkd kept in `NOTICE` |
| Minimum Rust version | Smithay's minimum when the core was written, raised only on purpose and noted in the changelog |
| CI checks | `clippy -D warnings` with a fixed Rust version, tests with both backends, property tests, differential tests against bspwm, every renderer feature combination, and the `bsp-core` dependency check |
| `bspc` | `bspc-rs`, a compatible client, named to avoid clashing with bspwm's `bspc`; scripts that call `bspc` still work through the stock `bspc` with `BSPWM_SOCKET` set |
| Binary name | `bspwm-rs`, distinct from `bspwm` so both can be installed side by side |

## Roadmap

The core and IPC need no display and can be fully tested in CI; from the nested compositor on, each item is tested on the user's machine.

| # | Item | Delivers | Tested by | Status |
| --- | --- | --- | --- | --- |
| 1 | Core | Tree and every operation (split, rotate, flip, balance, equalize, circulate, swap, transplant), desktops, monitors, rules; unit and property tests | CI: unit, property and differential tests against bspwm 0.9.12 | Done (differential testing against real bspwm needs bsp-ipc's wire format, the IPC) |
| 2 | IPC | bspwm socket protocol, all `bspc` domains, `subscribe`, `query`, `wm -d` JSON; tested against a fake adapter | CI: fake adapter, differential tests against bspwm 0.9.12 | Done, including wired into a live compositor: wire framing, full command parsing, selector parsing/structural resolution, report/event/JSON formatting, the executor, `FakeAdapter`, a real non-blocking socket server, and a working `bspc-rs` client — exercised end to end both in `crates/bsp-ipc/tests/integration.rs` and against the real, running `bspwm-rs` (`docs/bsp-compositor.md`, Nested compositor progress: `bspc-rs query`/`node -t floating` against a live `alacritty` client). `node --move`/`--resize` are also now implemented and live-verified, ported from bspwm 0.9.12's actual `src/tree.c`/`src/window.c` source (fetched and read directly rather than recalled) and confirmed against two real clients on a running compositor. Remaining: differential testing against real bspwm (needs Xvfb CI infra), and the deferred executor/selector gaps `docs/bsp-ipc.md`'s IPC progress section lists (cross-tree `node --swap`, the stacking list). Focus history is implemented (`docs/bsp-core.md`) |
| 3 | Nested compositor | winit backend, xdg-shell, tiling through the core, focus, borders | User, inside current session | Done for the core loop plus IPC plus rule matching: run and confirmed against real clients (tiling, focus, borders, multi-window splits) inside a live Wayland session, `bsp-ipc`'s socket server is wired into the event loop — `bspc-rs` commands (`query`, `node -t floating`, `wm -g`, `rule`, …) work against the running compositor end to end — and `bspc rule` entries are matched against a window's `app_id`/title at map time and applied (`docs/bsp-compositor.md`, Nested compositor progress). Not done: `bsp-hotkeys`, `bspwmrc`, rule `monitor=`/`desktop=`/`node=`/`rectangle=` targeting, `manage=false`, `center`/`follow`, popup grabs, xdg-decoration, a generic (non-`GlesRenderer`-only) renderer |
| 4 | Hotkeys and config | sxhkdrc parser, chords, pointer bindings, `bspwmrc` run at startup, live reload | User, nested | `bsp-hotkeys`' pure grammar/matcher, its `bsp-compositor` wiring, the `Ctrl+Alt+Shift+Escape` emergency quit key, running `bspwmrc` at startup, and `SIGUSR1` sxhkdrc reload are all done and live-verified: sxhkdrc is read at startup and matched against real keyboard events end to end, both dispatch paths (`Dispatch::InlineBspc`/`Shell`) and an explicit `shift`-modified chord confirmed against a running compositor and a real client (catching and fixing two real bugs along the way); the emergency key was confirmed with no sxhkdrc loaded at all; `bspwmrc` is resolved from the same path and `execl`'d the same way bspwm itself does, confirmed via a test script receiving its run-level argument; `SIGUSR1` was confirmed by swapping sxhkdrc mid-run and checking the old binding stopped firing while the new one worked; `bspc config hotkeys_inline_bspc` (the off switch forcing every binding through the shell) is implemented as a compositor-local `State` field and confirmed live in both states, over the socket and via real key presses; `bspc wm -r` re-runs `bspwmrc` and re-reads sxhkdrc as a live reload rather than restarting the process (this row's own "restarting kills every client" decision), confirmed live via a test `bspwmrc`'s marker file and a swapped sxhkdrc, both over the socket and via a hotkey bound to `bspc wm -r`; pointer bindings (`bspc config pointer_modifier`/`pointer_action1..3`/`click_to_focus`) are also done, ported from bspwm 0.9.12's actual `src/pointer.c`/`src/events.c`/`src/window.c` source and confirmed live against two real clients — dragging a floating window (move and resize from a corner) and dragging one tiled window into another (confirming the swap) (`docs/bsp-hotkeys.md`/`docs/bsp-compositor.md`, Hotkeys and config progress); full modifier coverage (`hyper`/`meta`/`mode_switch`/`mod1`..`mod5`, alongside the already-working `shift`/`control`/`lock`/`alt`/`super`) is also done and live-verified, for both sxhkdrc chords and `pointer_modifier` (`docs/bsp-compositor.md`, Hotkeys and config progress — includes a real bug found and fixed by that live testing, not just the feature itself). |
| 5 | Real hardware | DRM/KMS, udev, libseat, multi-monitor, hotplug, hybrid GPUs, `bspc output` and `bspc input` commands | User, bare TTY | Done (all live-verified in QEMU VMs except where noted): `bsp-core`'s monitor position ordering (`Rect::compare`/`Wm::reorder_monitor`, porting bspwm's `rect_cmp()`/`reorder_monitor()`), `bspc output`/`bspc input`'s grammar and wire plumbing (`bsp-ipc`), and a libseat session + udev device enumeration probe (`bsp-compositor::udev_backend`, cargo feature `real`) are done and live-verified in an isolated QEMU VM — session open/pause/resume and GPU/device enumeration all confirmed against real (virtual) hardware, see `docs/bsp-compositor.md`. Stage C is done and live-verified in the VM: `State` is generic over a `Backend` trait and `udev_backend` is a full DRM/KMS backend (GBM/EGL, per-connector `Output` + `Monitor`, connector hotplug, vblank-driven rendering, libinput). Stage D is done too: `Ctrl+Alt+F1`–`F12` switches VT and back, with session pause/resume restoring rendering. Stage E is done and live-verified: `bspc output`/`bspc input` drive real DRM modes/scale/position, keyboard repeat and pointer acceleration. Cursor drawing is done too (xcursor default arrow or client surface, live-verified). `linux-dmabuf` is advertised and imports on the primary GPU (verified with a virgl GPU: 3 client dmabufs imported, an EGL client at ~630 FPS). Hybrid GPUs are implemented (render on the primary, copy to a secondary's scanout, with fallback), verified only with two *software-rendered* virtual GPUs — real dual-GPU hardware (e.g. integrated + discrete) is untested, with debug logging to diagnose it (`docs/bsp-compositor.md`, "Hybrid GPUs"); GPU hot-remove/add was verified, connector-level hotplug (a monitor plugged in/out) was not (no way to simulate it in the VM). Not implemented: presentation-time, tablet/touch. DRM lease, explicit sync and variable refresh rate (`bspc output --vrr`) are implemented but untested: the VM has no headset, no syncobj eventfd and no VRR connector |
| 6 | Protocols | layer-shell (waybar), xdg-output, foreign-toplevel, ext-workspace, screencopy, session lock, idle, clipboard, output management, gamma control, virtual keyboard and pointer, input method, xdg-activation, shortcuts inhibit, tearing control, security context; portals | User | Started: clipboard, primary selection, data-control, xdg-output, layer-shell (waybar, swaybg), idle-notify/inhibit, foreign-toplevel-list, xdg-activation, shortcuts-inhibit, virtual keyboard, cursor-shape, viewporter, wlr-foreign-toplevel-management, ext-workspace, virtual-pointer, output-management, screencopy, session-lock, security-context, pointer-constraints, decorations, fractional-scale, presentation-time, ext-image-copy-capture and output-power are done and live-verified (gamma-control ramp write, input-method composition and portals implemented but untested in the VM). Also done: dmabuf capture buffers, toplevel capture sources, wlr-export-dmabuf, alpha-modifier, fifo, commit-timing, xdg-dialog/foreign/toplevel-icon/tag/system-bell/toplevel-drag, xwayland keyboard grab, tablet (live-verified with a virtual Wacom pen). Implemented but untested: pointer gestures and touch (nothing to inject them with in the VM), ext-data-control and pointer-warp (probe subcommands exist, not yet run in the VM). Not done: showing toplevel icons/tags anywhere (bspwm has no title bars) — see `docs/bsp-compositor.md`, Protocols progress |
| — | `external_rules_command` | Runs for each new window, effects merged over the rules' | User | Done: asynchronous (a calloop source reads its output), the window stays pending, and after two seconds the command is killed and the window managed without it |
| 7 | XWayland | Lazy start, X11 class and instance for rules | User | Done, live-verified: lazy start and lazy stop, `WM_CLASS` class/instance rules, tiling, keyboard focus, clipboard both ways, bspwm's window-type defaults (dialog/toolbar/dock), `_NET_WM_STRUT_PARTIAL` struts with `ignore_ewmh_struts`, keyboard grab. Not done: `_NET_ACTIVE_WINDOW` requests (Smithay does not pass them on), struts set after mapping (`docs/bsp-compositor.md`, XWayland progress) |
| 8 | Hardening | IPC fuzzing, profiling against the budget, fractional scaling, pointer constraints for games | CI and user | In progress: IPC fuzzing done (proptest), fractional scaling and pointer constraints done; sxhkdrc fuzzing and profiling open |

## Crate docs

- [bsp-core](bsp-core.md)
- [bsp-ipc](bsp-ipc.md)
- [bsp-hotkeys](bsp-hotkeys.md)
- [bsp-compositor](bsp-compositor.md)

Every added, changed or removed function is logged in [CHANGELOG.md](../CHANGELOG.md).
