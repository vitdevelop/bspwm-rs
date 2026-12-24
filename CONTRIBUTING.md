# Contributing

Thank you for looking under the hood! Bug reports, ideas and corrections to the guides help as much as code. This page is for everyone who wants to read, build or change the code. If you want to *use* bspwm-rs, start with [Getting started](docs/getting-started.md).

## How it is built

bspwm-rs is a Wayland compositor written in Rust on [Smithay](https://github.com/Smithay/smithay). It represents windows as the leaves of a full binary tree and aims at exact [bspwm](https://github.com/baskerville/bspwm) 0.9.12 behavior: the same tree, the same `bspc` commands over the same kind of control socket, the same `bspwmrc` and `sxhkdrc`.

It only responds to Wayland events and to the messages it receives on a dedicated socket. `bspc-rs` writes those messages; stock `bspc` works too when `BSPWM_SOCKET` points at the socket. sxhkd is replaced by a built-in matcher for `sxhkdrc`, because a Wayland client cannot grab keys. Bindings that only run `bspc` are executed inside the compositor without spawning a process.

The window tree, its operations and the `bspc` grammar are separate crates with no Wayland dependency, so they are tested without a display.

| Crate | Role | Document |
| --- | --- | --- |
| `bsp-core` | The tree, desktops, monitors, rules, focus history | [docs/bsp-core.md](docs/bsp-core.md) |
| `bsp-ipc` | The `bspc` protocol: parsing, selectors, the executor, reports and events | [docs/bsp-ipc.md](docs/bsp-ipc.md) |
| `bsp-hotkeys` | The `sxhkdrc` parser and chord matcher | [docs/bsp-hotkeys.md](docs/bsp-hotkeys.md) |
| `bsp-compositor` | The compositor (`bspwm-rs`): rendering, input, outputs, protocols, XWayland | [docs/bsp-compositor.md](docs/bsp-compositor.md) |
| `bspc-rs` | The command-line client | [docs/man/bspc-rs.1](docs/man/bspc-rs.1) |

[docs/design.md](docs/design.md) holds the goal, decisions, architecture, performance budget, compatibility with bspwm, roadmap, and the rules the implementation must follow. [CHANGELOG.md](CHANGELOG.md) lists every function added, changed or removed.

## Send a change

1. For anything bigger than a small fix, [open an issue](https://github.com/vitdevelop/bspwm-rs/issues) first, so that nobody works on something in vain.
2. Fork the repository on GitHub, and make a branch from `master` in your copy.
3. Make the change, [test it](#build-and-test), and follow the [rules](#rules-for-a-change).
4. Open a pull request against `master`. GitHub then runs the lints and the tests; they have to pass.

By sending a change you agree that it is published under the project's license, [GPL-3.0-or-later](LICENSE). Code taken from another project needs a compatible license, and its notice goes into [NOTICE](NOTICE).

## Build and test

```
cargo test --workspace
cargo test -p bsp-compositor --no-default-features --features real
cargo clippy --workspace --all-targets
```

The compositor has two backends:

- `nested`, the default feature, runs inside another Wayland compositor and is meant for development: `cargo run -p bsp-compositor`.
- `real` is the DRM/KMS backend that runs on a text console: `cargo build --release -p bsp-compositor -p bspc-rs --no-default-features --features real`. Try changes to it in a virtual machine, because a mistake can lock up your screen.

To install a `real` release build, run `sudo packaging/install.sh` (`--uninstall` removes it). To try one without installing it, run `contrib/session/install.sh` (default config and launcher; it keeps existing files) and then `~/.local/bin/bspwm-rs-session` from a text console.

## Packages and releases

`packaging/install.sh` puts every file in place. All packages are made from what it installs, so a new file only has to be added there (and to `%files` in `packaging/rpm/bspwm-rs.spec`).

- `packaging/arch/PKGBUILD` builds the Arch package from this checkout, uncommitted changes included. The version is taken from `Cargo.toml` and the git revision. Build files stay in `packaging/arch/src` and `packaging/arch/pkg`; `makepkg -C` starts from a clean build.
- `packaging/release/build.sh` builds the package of the system it runs on, in a container: `docker run --rm -v "$PWD":/src:ro -v "$PWD/dist":/dist debian:trixie sh /src/packaging/release/build.sh`. `packaging/release/try-install.sh` then installs it in a clean one.

To publish a release, set the version in `Cargo.toml`, commit, and push a tag with the same version: `git tag v0.1.0 && git push origin v0.1.0`. `.github/workflows/release.yml` then builds, tests and installs the package on every system and attaches them all to a GitHub release; if one fails, nothing is published. Started by hand on the *Actions* page, it builds the packages and publishes nothing.

A new system needs its packages in `packaging/release/build.sh`, an install line in `try-install.sh`, its image in `release.yml`, and a section in [README.md](README.md#install).

## Status

Tested in a QEMU VM (virtio-gpu, software rendering): every `bspc` domain, `subscribe`, `query` and `wm -d`; the DRM/KMS backend with libseat, GBM/EGL, multiple GPUs, hotplug and VT switching; the Wayland protocols that bars, launchers, screen capture and lock screens need; and XWayland, started on the first X11 client and stopped when unused.

Not done: `_NET_ACTIVE_WINDOW` and `_NET_WM_STATE` requests from X11 clients other than fullscreen are not passed on by Smithay, `bspc wm -l` is refused (clients do not survive a compositor restart; `wm -r` reloads live), and input methods are served (`text-input-v3`, `input-method-v2`) but have not been tested with a real engine.

## Rules for a change

Read *Development rules* in [docs/design.md](docs/design.md#development-rules) first. In short:

- Every commit that adds, changes or removes a public function also updates the *Public functions* table in that crate's document and adds a row to `CHANGELOG.md`.
- A design decision changes `docs/design.md`.
- A new `bspc` command, option or setting goes into `docs/man/bspc-rs.1`; `crates/bsp-ipc/tests/manpage.rs` fails without it. Read the manuals from the source tree with `man -l docs/man/bspc-rs.1`.
- Something users see or press also belongs in [Getting started](docs/getting-started.md) or [Make it yours](docs/configuration.md), in plain words. Try each command there before you write it down.
- Screenshots in `docs/images` come from a virtual machine with a neutral user name, so that they show nobody's files, names or accounts.
