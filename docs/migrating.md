# Coming from bspwm

You already know bspwm, so most of this will feel like home: the tree, `bspc`, `bspwmrc` and `sxhkdrc` are the same. This page lists only what is different. (New to all of this? [Getting started](getting-started.md) is the better page.)

## The short version

1. [Install bspwm-rs](getting-started.md#1-install). Keep bspwm on X11 installed next to it until you trust the new one; the login screen lets you choose.
2. Your `~/.config/bspwm/bspwmrc` and `~/.config/sxhkd/sxhkdrc` are used as they are. If you have a `bspwmrc`, nothing is copied over it or added next to it.
3. In `bspwmrc`, replace the X11 tools as in the table below. Remove `sxhkd` and `picom`; both jobs are built in.
4. Log in, and look in the [log](getting-started.md#if-something-goes-wrong) for lines that were not understood.

Want to use one `bspwmrc` for both? Put the parts that belong to one of them behind a check:

```
if [ "$XDG_SESSION_TYPE" = wayland ]; then
	bspc input keyboard -r 40 300
else
	xset r rate 300 40
fi
```

## What replaces what

| For | On bspwm (X11) | On bspwm-rs (Wayland) |
| --- | --- | --- |
| Hotkeys | the `sxhkd` program | built in; reads the same `sxhkdrc` |
| Commands | `bspc` | `bspc` inside the session (it is `bspc-rs`; the original `bspc` works too) |
| Screens | `xrandr --output HDMI-1 --mode 1920x1080` | `bspc output HDMI-A-1 -m 1920x1080@60`, or kanshi, wlr-randr |
| Screen off and on | `xrandr --output eDP-1 --off`, `--auto` | `bspc output eDP-1 --off`, `--on` |
| Keyboard layout | `setxkbmap us,de` | `bspc input keyboard --layout us,de`, or [`session.env`](configuration.md#your-keyboard-layout) |
| Key repeat | `xset r rate 300 40` (delay, rate) | `bspc input keyboard -r 40 300` (rate, delay) |
| Touchpad, mouse | `xinput set-prop …` | [`bspc input touchpad …`](configuration.md#touchpad-and-mouse) |
| Bar | polybar, lemonbar | any bar that uses layer-shell, such as [Waybar](configuration.md#a-bar) |
| Wallpaper | feh, nitrogen | swaybg, or another Wayland one |
| Shadows, transparency | picom | not needed: bspwm-rs draws the screen itself, without effects |
| Launcher | rofi, dmenu | the same (an older rofi and dmenu run through Xwayland), or fuzzel, wofi |
| Screenshots | maim, scrot | grim and slurp |
| Clipboard | xclip, xsel | wl-clipboard |
| Lock screen | i3lock, slock | swaylock |
| Autostart | `program &` | `bspc wm --spawn program`: started once, also when `bspwmrc` runs again, and stopped with the session |
| Restart | `bspc wm -r` | the same command reads the settings again, and your windows stay open |
| Window tools | `xdo`, `xprop`, `wmctrl` | only for X11 programs; use `bspc query` for the others |
| Virtual screen | a dummy `xrandr` output | `bspc output --create-headless 1920x1080@60`, and `bspc output HEADLESS-1 --remove` |

## Where bspwm-rs differs from bspwm

The fine print, for scripts and unusual setups. Everything not listed here is meant to match bspwm 0.9.12; if it doesn't, that is a bug and we would like to hear about it.

**Settings and rules**

- These settings are accepted and stored, and change nothing (there is nothing on Wayland for them to change): `mapping_events_count`, `remove_disabled_monitors`, `merge_overlapping_monitors`.
- A screen turned off (`bspc output NAME --off`, `wlr-randr`, kanshi) always gives its windows to the same desktops of another monitor, and its own monitor leaves the list until the screen is on again. bspwm keeps the windows on the monitor of a disabled output, or moves its desktops with `remove_disabled_monitors`.
- An unplugged output keeps its monitor (desktops and windows) unwired until an output of the same name returns, as in bspwm; `remove_unplugged_monitors true` moves its desktops to the last wired monitor and removes it. The focus moves to a monitor that is shown; bspwm leaves it on the unplugged one.
- `external_rules_command` runs asynchronously and the window stays pending until it closes its output, as in bspwm (the script may call `bspc`). It is killed after two seconds and the window is then managed without its answer. A Wayland window's first argument (the window id) is `0`.
- `pointer_follows_focus` and `pointer_follows_monitor` move the pointer after a `bspc` command, a hotkey, a new window or a closed one changed the focus, not after a click (the pointer is already there).
- `focus_follows_pointer` reacts to real pointer motion only, as bspwm's `motion_notify()`: a window appearing under a resting pointer (a desktop switch, a closed window) does not take the focus.
- `ignore_ewmh_focus` covers `xdg_activation_v1` requests; an X11 `_NET_ACTIVE_WINDOW` is not passed on by Smithay, so it is never honoured either way.
- An activation request without a valid recent input serial marks the window urgent instead of focusing it.
- A window's class and instance for `bspc rule` are its `app_id` (both) and title (name) for a native Wayland window.

**Windows and focus**

- `bspc node -k` disconnects a Wayland client (all its windows go, as an X11 client's would) and uses `XKillClient` for an X11 window. The node leaves the tree when the window is destroyed.
- `bspc node -f next` and `prev` walk splits as well as windows, as in bspwm; use `next.window` to skip splits.
- `honor_size_hints` (setting, rule and `config -n`) applies bspwm's `apply_size_hints()`. A Wayland window only has a minimum and a maximum size (xdg `set_min_size`/`set_max_size`); an X11 window has all of `WM_NORMAL_HINTS`.
- Preselection feedback (`presel_feedback`, `presel_feedback_color`) is an opaque rectangle over the part of the node the next window will take.
- Node ids are bspwm-rs's own numbers, also for X11 windows. In bspwm a window's node id is its X window id, so scripts that pass ids between `bspc` and `xdotool` or `xprop` do not work.
- `bspc wm -r` keeps settings and rules whose lines you removed from `bspwmrc`. Put `bspc rule -r '*:*:*'` above the first rule, or rules are added again at each reload.
- `sticky` works as in bspwm (it follows the monitor's shown desktop through focus, `desktop -a`, `-s` and `-m`).
- Stacking, borders and gaps follow bspwm's stack levels and `apply_layout()`; a border frames the rectangle the window is given (after its size hints), not the size a client commits, so a client that draws smaller than it was told shows a gap inside its border.

**Pointer, keyboard, outputs**

- The pointer stays on an output: with outputs of different sizes it is pulled to the nearest one.
- Output names are DRM connector names (`HDMI-A-1`, `eDP-1`); there is no primary output, so the `primary` monitor descriptor matches nothing (bspwm's is the RandR primary).
- Screen capture, virtual input, gamma control and output management are offered only to clients the compositor started itself or that come through the portal (`docs/design.md`, Privileged protocols); an X11 tool or a Flatpak app cannot use them.

**IPC**

- `subscribe` lines carry the `status_prefix` (`W` by default) and follow bspwm's formats; `node_stack`, `node_add` and the other events are sent for changes the compositor makes itself (a click, a new window), not just for `bspc` commands.
- A `bspc` reply is written whole, without blocking the compositor (a reader stuck for 2 s is dropped); a `subscribe` reader that falls more than 1 MiB behind is dropped.
- Each instance has its own control socket: the first binds `$XDG_RUNTIME_DIR/bspwm-rs-socket`, a second one (another VT) `bspwm-rs-$WAYLAND_DISPLAY-socket`, and each exports `BSPWM_SOCKET` to what it starts.
- `wm -l` (load a `wm -d` dump) is refused: bspwm uses it when `wm -r` re-execs the window manager with the same X windows, but a Wayland compositor's clients do not survive a restart, and `wm -r` reloads the configuration live instead. `wm -o` has nothing to adopt for the same reason. `wm -a NAME WxH+X+Y` adds a monitor that no output shows (unwired), which an output of that name shows once it appears.

**X11 windows**

- X11 windows get the EWMH state bspwm writes: `_NET_WM_STATE` (fullscreen, sticky, hidden, above, below, demands attention, plus `_NET_WM_STATE_FOCUSED`), `_NET_WM_DESKTOP`, and the root's `_NET_NUMBER_OF_DESKTOPS`, `_NET_DESKTOP_NAMES` and `_NET_CURRENT_DESKTOP` (desktops numbered across every monitor, as bspwm does).
- The ICCCM urgency hint marks the node urgent. `_NET_WM_STATE` change requests other than fullscreen (sticky, above, below, demands attention) and `_NET_CURRENT_DESKTOP` requests are not passed on by Smithay, so they are not honoured.
- An X11 window on a desktop that is not shown is unmapped in X (as bspwm does), which ends any pointer or keyboard grab it holds.

## The files that come with it

These are in `contrib/session/`, and in `/usr/share/bspwm-rs/session` when installed as a package:

| File | Goes to | What it is |
| --- | --- | --- |
| `bspwmrc` | `~/.config/bspwm/bspwmrc` | default settings: ten desktops, gaps, colors, and a few helper programs that start if they are installed. They are started with `bspc wm --spawn`, so they get the compositor's environment, not what the script exports |
| `sxhkdrc` | `~/.config/sxhkd/sxhkdrc` | the [starter keys](getting-started.md#the-keys-on-one-page) |
| `bspwm-rs-session` | `/usr/bin`, or `/usr/local/bin` from source | starts the session: makes `bspc` available, passes on the keyboard settings from `~/.config/bspwm-rs/session.env`, and writes the log |

The first two are copied on the first start, and only if you have no `bspwmrc`. `bspwm-rs-setup` (from source: `contrib/session/install.sh`) copies them by hand: it adds what is missing and leaves existing files alone. With `--force` it replaces them and keeps your old ones as `.bak`.

**Updating from a version before 2026-12-24?** The keyboard is now plain US English unless you choose a layout. If yours changed, set it in [`session.env`](configuration.md#your-keyboard-layout).

## Login screens

The package adds *bspwm-rs* to the session list in `/usr/share/wayland-sessions`, where greetd (regreet, gtkgreet, tuigreet), GDM and SDDM look. Started from there, the log goes to the journal, `journalctl -t bspwm-rs` (without systemd, to `~/.local/state/bspwm-rs.log`).

- **regreet** with `skip_selection = true` starts the last chosen session. Pick bspwm-rs once from its session menu.
- The Arch package counts as a `wayland-compositor`, which `greetd-regreet` needs, so you don't have to install another one for it.
- **bspwm-rs can also run the login screen itself.** Start `bspwm-rs-session` with its own `XDG_CONFIG_HOME`, and give it a `bspwmrc` there that starts the greeter and then runs `bspc quit`. Don't put an `sxhkdrc` there: keys that open programs don't belong on a login screen. For another keyboard layout, add `bspwm-rs/session.env` in the same folder.
