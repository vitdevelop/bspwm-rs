# Getting started

Welcome! This guide takes you from nothing to a desktop you can work in. You don't need to know anything about tiling desktops. Plan about half an hour, most of it waiting for the installation.

1. [What to expect](#what-to-expect)
2. [Install](#1-install)
3. [Log in](#2-log-in)
4. [Your first windows](#3-your-first-windows)
5. [Desktops](#4-desktops-more-room)
6. [When one window needs more space](#5-when-one-window-needs-more-space)
7. [Leaving](#6-leaving)
8. [The keys on one page](#the-keys-on-one-page)
9. [If something goes wrong](#if-something-goes-wrong)
10. [Words you will meet](#words-you-will-meet)

## What to expect

On most desktops, windows lie on top of each other like papers on a table, and you move them around. Here they are laid out like tiles on a wall: each new window gets a free piece of the screen, and the others make room.

There is no start menu, no icons and no taskbar at first. The screen is yours, and you open things with the keyboard. You can add a bar and a wallpaper later. The volume and brightness keys and the screen lock aren't set up at first either; [Your own keys](configuration.md#your-own-keys) adds them in a few minutes.

**Nothing you have is removed.** bspwm-rs becomes one more choice on your login screen. If you don't like it, pick your old desktop next time.

## 1. Install

**[Pick your system on the front page](../README.md#install)** and paste its lines into a terminal: Debian, Ubuntu, Fedora, openSUSE, Arch. To paste into a terminal, press **Ctrl + Shift + V**. When you are asked for your password, type it and press Enter. Nothing appears while you type; that is on purpose. When you see `[Y/n]` or `[y/N]`, type `y` and press Enter.

Did you do that already? Then go on to [Log in](#2-log-in).

Along with bspwm-rs you get a few programs you will want from the first minute:

| What | Its name | What it is for |
| --- | --- | --- |
| a terminal | `foot`, on Arch `alacritty` | typing commands (if you already have another one, such as kitty or Konsole, that works too) |
| a launcher | `rofi` | opening programs |
| Xwayland | `xwayland`; Fedora: `xorg-x11-server-Xwayland`; Arch: `xorg-xwayland` | lets older (X11) programs run |
| a font | DejaVu | without any font, the terminal cannot open |
| a mouse pointer | Adwaita | without one, the pointer is a white square |

**The guides write commands for Arch Linux**, as `sudo pacman -S something`. On another system, the beginning is different and the rest is nearly always the same:

| Your system | To install a program |
| --- | --- |
| Debian, Ubuntu | `sudo apt install something` |
| Fedora | `sudo dnf install something` |
| openSUSE | `sudo zypper install something` |
| Arch | `sudo pacman -S something` |
| Alpine | `doas apk add something` |

### Alpine

Alpine is small on purpose, so a few things that other systems bring along are added by hand. You need the *community* repository; `doas setup-apkrepos -o` turns it on. Then:

```
wget https://github.com/vitdevelop/bspwm-rs/releases/latest/download/bspwm-rs-alpine3.25-x86_64.apk
doas apk add --allow-untrusted ./bspwm-rs-alpine3.25-x86_64.apk
doas apk add foot rofi xwayland font-dejavu adwaita-icon-theme seatd dbus
doas setup-devd udev
doas rc-update add seatd
doas adduser "$USER" seat
doas reboot
```

After the restart, log in on the text screen and run `bspwm-rs-session`. The line with `setup-devd` lets the system notice keyboards, mice and screens; `seatd` and the group `seat` let you use them without being the administrator. If you have a graphical desktop already, both are probably set up, and running the lines again does no harm.

### Build it yourself

For a system without a package, or to get the newest changes before they are released. It takes a few minutes on a fast computer and longer on an older one.

<details>
<summary>On Arch Linux</summary>

```
sudo pacman -Syu --needed base-devel git rust
git clone https://github.com/vitdevelop/bspwm-rs.git
cd bspwm-rs/packaging/arch
makepkg -si
sudo pacman -S --needed alacritty rofi xorg-xwayland ttf-dejavu adwaita-cursors
```

The first line also brings your system up to date. The fourth builds bspwm-rs, tests it and installs it; `makepkg -si --nocheck` skips the tests.

You use rustup instead of the `rust` package? Leave `rust` out of the first line and run `rustup default stable` once. If you installed rustup from its website and not with pacman, also use `makepkg -sid` instead of `makepkg -si`, because pacman doesn't know that you have it.
</details>

<details>
<summary>On any other Linux system</summary>

**1. The tools and libraries.** Find your system, or the one yours is based on:

Debian and Ubuntu:

```
sudo apt install build-essential pkg-config git curl libinput-dev libxkbcommon-dev libseat-dev libudev-dev libdrm-dev libgbm-dev libpixman-1-dev libwayland-dev
sudo apt install foot rofi xwayland fonts-dejavu-core adwaita-icon-theme
```

Fedora:

```
sudo dnf install gcc git curl pkgconf-pkg-config libinput-devel libxkbcommon-devel libseat-devel systemd-devel libdrm-devel mesa-libgbm-devel pixman-devel wayland-devel
sudo dnf install foot rofi xorg-x11-server-Xwayland dejavu-sans-mono-fonts adwaita-cursor-theme
```

openSUSE:

```
sudo zypper install gcc git curl pkgconf-pkg-config libinput-devel libxkbcommon-devel seatd-devel systemd-devel libdrm-devel libgbm-devel libpixman-1-0-devel wayland-devel
sudo zypper install foot rofi xwayland dejavu-fonts adwaita-cursor-theme
```

Anything else: a C compiler, `pkg-config`, git, and the development files of libinput, libxkbcommon, libseat (seatd), libudev, libdrm, Mesa's gbm, pixman and wayland.

**2. Rust, 1.88 or newer.** Some systems have an older one, so this takes it from [rustup.rs](https://rustup.rs). Press Enter when it asks:

```
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
. "$HOME/.cargo/env"
```

**3. Build and install.**

```
git clone https://github.com/vitdevelop/bspwm-rs.git
cd bspwm-rs
cargo build --release --locked --no-default-features --features real -p bsp-compositor -p bspc-rs
sudo packaging/install.sh
```

The last line puts bspwm-rs below `/usr/local`, with its manual pages, and adds it to the login screen. To remove it again, run `sudo packaging/install.sh --uninstall` in the same folder.
</details>

## 2. Log in

**If your computer shows a login screen:** log out and look for a menu with the installed desktops. It is often a small gear, or shows the name of your current desktop; on GNOME's login screen the gear appears after you click your name. Choose **bspwm-rs** and log in as usual.

**If you log in on a black text screen:** log in there and run `bspwm-rs-session`.

You now see an empty, dark screen. **Nothing is broken.** It is waiting for you to open something.

## 3. Your first windows

Most keys here start with **Super**. That is the key with the Windows logo, or Cmd on an Apple keyboard. Hold it and press the other key.

**Press Super + Enter.** A terminal opens and takes the whole screen.

![One terminal filling the screen](images/first-window.png)

(These pictures have a wallpaper, so that you can see where the windows end. Yours comes [a little later](configuration.md#a-wallpaper).)

**Press Super + Enter two more times.** Each new window takes half of the one you were in:

![Three windows: one on the left, two on the right, one above the other](images/tiling.png)

One window always has a slightly brighter border. That is the one you are typing in; we say it has the *focus*.

**Move between them** with **Super + an arrow key**. Or just click a window.

**Swap two windows** with **Super + Shift + an arrow key**. With the mouse: hold **Super**, and drag a window onto another.

**Open other programs** with **Super + Space**. Type the first letters of a name and press Enter. Escape closes the list.

![The program launcher, a list of programs in the middle of the screen](images/launcher.png)

**Close a window** with **Super + W**. The others take back the space.

That's the heart of it. Open a few things, move around, close them. Moving windows is always safe; only closing one can lose work you haven't saved.

## 4. Desktops: more room

When three or four windows feel crowded, use another desktop (some systems call it a workspace). You have ten, like ten separate screens, and they are always there.

- **Super + 2** goes to desktop 2, **Super + 1** back to the first. **Super + 0** is desktop 10.
- **Super + Shift + 2** sends the current window to desktop 2. You stay where you are.
- **Super + Tab** jumps to the desktop you were on before.

Many people give each desktop a job: the browser on 1, work on 2, music on 9. After a few days your fingers know where everything is.

**Do you have two screens?** Each has its own ten desktops, and the number keys act on the screen you are on. **Super + O** takes you to the *other* screen, and **Super + Shift + O** sends the window there. If you connect a screen while you are working, press **Super + Escape** once to give it its ten desktops. Size, position and closing the lid of a laptop are in [Screens](configuration.md#screens).

## 5. When one window needs more space

| Press | What happens |
| --- | --- |
| **Super + F** | The window covers the whole screen. Press it again to go back. |
| **Super + M** | Every window on this desktop gets the full screen, one behind the other. **Super + C** goes to the next one. Press **Super + M** again to see them side by side. |
| **Super + S** | The window *floats* above the others, as on a usual desktop. **Super + T** puts it back among the tiles. |
| **Super + Alt + H, J, K or L** | Makes the window larger to the left, bottom, top or right. Add **Shift** to make it smaller. |

A floating window is handy for a calculator or a small file manager. Hold **Super** and drag it with the left mouse button to move it, or with the right button to change its size. Dialogs, such as *Save as*, float by themselves.

![A file manager floating above three tiled windows](images/floating.png)

## 6. Leaving

**Super + Alt + Q** ends the session and brings you back to the login screen. **All your programs close, so save your work first.** There is no question before it happens.

To restart or turn off the computer, open a terminal and type `reboot` or `poweroff`.

## The keys on one page

| Press | To |
| --- | --- |
| **Super + Enter** | open a terminal |
| **Super + Space** | open the program launcher |
| **Super + W** | close the window (with **Shift**: force it to close) |
| **Super + arrows**, or **H J K L** | move to the window left, below, above, right |
| **Super + Shift + arrows**, or **H J K L** | swap with that window |
| **Super + C** | next window (with **Shift**: previous) |
| **Super + 1** … **9**, **0** | go to desktop 1 … 10 |
| **Super + Shift + 1** … **0** | send the window to that desktop |
| **Super + Tab** | the desktop you were on before |
| **Super + O** | go to the other screen (with **Shift**: send the window there) |
| **Super + F** | full screen, on and off |
| **Super + S**, **Super + T** | float, back to tiles |
| **Super + M** | one window at a time, on and off |
| **Super + Alt + H J K L** | make the window larger (with **Shift**: smaller) |
| **Super + Escape** | read the settings again after you changed them |
| **Super + Alt + Q** | leave |

You can change every one of them: see [Make it yours](configuration.md#your-own-keys).

## If something goes wrong

**First aid.** These two always work, even if the settings are broken:

- **Ctrl + Alt + Shift + Escape** quits bspwm-rs at once. Work you haven't saved is lost.
- **Ctrl + Alt + F3** opens a black text screen while your desktop keeps running. Type your user name and press Enter, then your password (it stays invisible). Now you can run commands. To go back, press **Ctrl + Alt + F1**, and if your desktop isn't there, **Ctrl + Alt + F2**.

| What you see | What to do |
| --- | --- |
| An empty screen after logging in | That is normal. Press **Super + Enter**. |
| Super + Enter does nothing | No terminal or no font is installed. Open the text screen with **Ctrl + Alt + F3** as described above and [install them](#1-install), on Arch with `sudo pacman -S alacritty ttf-dejavu`. Then go back and try again. |
| Super + Space does nothing | Install a launcher: `sudo pacman -S rofi` |
| The mouse pointer is a white square | `sudo pacman -S adwaita-cursors`, then log in again. |
| The keys type the wrong letters | The keyboard is set to US English until you say otherwise: see [Your keyboard layout](configuration.md#your-keyboard-layout). |
| An older program doesn't start | `sudo pacman -S xorg-xwayland`, then log in again. |
| A change in the settings has no effect | Press **Super + Escape**. If it still has none, there may be a typing mistake: such a line is skipped. For `bspwmrc`, the log (below) names it. For `sxhkdrc` there is no message, so compare the spelling of the key with the examples. |
| You want the original settings back | Run `bspwm-rs-setup --force`. It keeps a copy of your files, with `.bak` at the end of the name. |
| **bspwm-rs** is not in the login screen's menu | Some login screens only read the list when they start, so restart the computer once. |

**The log** tells what happened. If you logged in on a text screen, or use Alpine, it is the file `~/.local/state/bspwm-rs.log`. If you came through a login screen, run `journalctl -t bspwm-rs`. Look through it before you share it: it can contain names of programs and files.

**Updating** to a newer version: paste the [install lines](../README.md#install) of your system again and log in again. If you built it yourself, run `git pull` in the `bspwm-rs` folder first and then repeat the build. Your settings stay.

**Removing** it: `sudo apt remove bspwm-rs`, `sudo dnf remove bspwm-rs`, `sudo zypper remove bspwm-rs` or `doas apk del bspwm-rs`; on Arch `sudo pacman -R bspwm-rs-git`. If you built it yourself on another system: `sudo packaging/install.sh --uninstall` in the `bspwm-rs` folder. Your settings stay in `~/.config/bspwm`, `~/.config/sxhkd` and `~/.config/bspwm-rs`; delete those folders if you don't want them any more.

## Words you will meet

| Word | Meaning |
| --- | --- |
| **Tile** | A window that shares the screen with the others, without overlapping |
| **Floating** | A window that lies above the tiles and can be moved freely |
| **Monocle** | The view where one window at a time fills the screen (Super + M) |
| **Focus** | The window with the focus is the one that receives what you type |
| **Desktop** | One of your ten separate screens' worth of windows |
| **Super** | The Windows or Cmd key |
| **`bspwmrc`** | The file with the settings: colors, gaps, programs that start by themselves |
| **`sxhkdrc`** | The file with the keys |
| **`bspc`** | The command that tells bspwm-rs what to do. The settings and keys are made of it |
| **Wayland, X11** | The new and the old way Linux draws windows. bspwm-rs uses the new one and can run programs made for the old one |

**Next: [Make it yours](configuration.md)**, with a wallpaper, a bar, your keyboard layout and your own keys.
