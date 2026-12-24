# bspwm-rs

**A calm desktop that arranges your windows for you.**

![bspwm-rs with three windows side by side: a text file, a file manager and a terminal](docs/images/desktop.png)

Open a program and it fills the screen. Open another and the two share the space, side by side. You don't have to drag anything into place: new windows make room for each other, and you move between them with a few keys. This is called a *tiling* desktop.

bspwm-rs is a desktop of this kind for Linux. It works like [bspwm](https://github.com/baskerville/bspwm), a well-loved tiling window manager, but runs on Wayland, the modern way Linux draws the screen. **You don't need to know bspwm, or any of these words, to start.** The guide below takes you from an empty screen to a comfortable desktop.

## Is it for me?

You will probably like it if you:

- prefer the keyboard to the mouse (the mouse still works);
- like a quiet screen, without animations or pop-ups;
- enjoy adjusting things in a text file. Settings live in two small files that already come filled in.

It may not be for you yet if you want a settings window with buttons, or need something that has been proven for years. bspwm-rs is young. It is tested thoroughly, but mostly in virtual machines, so save your work often. Your current desktop stays installed next to it, and you can go back at any time.

## Install

There is a ready-made package for each of these systems, for ordinary PCs (64-bit Intel or AMD). Open a terminal and paste the lines for yours. They also bring a terminal, a program launcher and support for older programs.

**Debian 13**

```
wget https://github.com/vitdevelop/bspwm-rs/releases/latest/download/bspwm-rs-debian13-amd64.deb
sudo apt install ./bspwm-rs-debian13-amd64.deb
```

**Ubuntu 26.04**

```
wget https://github.com/vitdevelop/bspwm-rs/releases/latest/download/bspwm-rs-ubuntu26.04-amd64.deb
sudo apt install ./bspwm-rs-ubuntu26.04-amd64.deb
```

**Ubuntu 24.04**

```
wget https://github.com/vitdevelop/bspwm-rs/releases/latest/download/bspwm-rs-ubuntu24.04-amd64.deb
sudo apt install ./bspwm-rs-ubuntu24.04-amd64.deb
```

**Fedora 45**

```
sudo dnf install https://github.com/vitdevelop/bspwm-rs/releases/latest/download/bspwm-rs-fedora45-x86_64.rpm
```

**openSUSE Tumbleweed**

```
sudo zypper install --recommends --allow-unsigned-rpm https://github.com/vitdevelop/bspwm-rs/releases/latest/download/bspwm-rs-opensuse-tumbleweed-x86_64.rpm
```

**Arch Linux** and systems based on it, such as EndeavourOS (the second line also updates your system)

```
curl -LO https://github.com/vitdevelop/bspwm-rs/releases/latest/download/bspwm-rs-arch-x86_64.pkg.tar.zst
sudo pacman -Syu --needed alacritty rofi xorg-xwayland ttf-dejavu adwaita-cursors
sudo pacman -U bspwm-rs-arch-x86_64.pkg.tar.zst
```

**Alpine 3.25** needs a few more steps: see [Alpine](docs/getting-started.md#alpine).

**Another system, or another version?** You can [build it yourself](docs/getting-started.md#build-it-yourself) in a few minutes.

The packages don't update themselves. For a newer version, run the same lines again. All files are on the [releases page](https://github.com/vitdevelop/bspwm-rs/releases), with a list of checksums.

## Log in

Then log out, choose **bspwm-rs** in the session menu of your login screen, and log in. You will see an empty screen. That's right! Remember three keys (**Super** is the key with the Windows or Cmd logo):

| Press | To |
| --- | --- |
| **Super + Enter** | open a terminal |
| **Super + Space** | open the program launcher |
| **Super + Alt + Q** | leave (this closes your programs, so save first) |

**Next: [Getting started](docs/getting-started.md)** walks you through the rest, step by step and with pictures.

## Guides

| | |
| --- | --- |
| [Getting started](docs/getting-started.md) | Install it, log in, and learn the keys you will use all day. Also what to do when something goes wrong. |
| [Make it yours](docs/configuration.md) | Wallpaper, colors, a bar, your keyboard layout, screens, touchpad, your own keys. Ready to copy. |
| [Coming from bspwm](docs/migrating.md) | You already use bspwm on X11: what stays the same and what changes. |

After installing, the full reference is in the manual: `man bspc-rs` (every command and setting), `man bspwm-rs-sxhkdrc` (keys and touchpad gestures) and `man bspwm-rs` (the program itself).

## What works

- Everything bspwm 0.9.12 does with windows, desktops and monitors, with the same commands and the same two configuration files
- Several screens and graphics cards, plugging screens in and out, scaling, variable refresh rate
- Bars, launchers, wallpapers, notifications, screenshots, screen sharing, lock screens and login screens made for Wayland
- Older X11 programs, through Xwayland
- Touchpad gestures, touchscreens and drawing tablets

One thing hasn't been tried yet: input methods, which you need to type Chinese, Japanese or Korean, for example. Smaller gaps are listed in [Coming from bspwm](docs/migrating.md#where-bspwm-rs-differs-from-bspwm). Found something else? Please [open an issue](https://github.com/vitdevelop/bspwm-rs/issues) and say what you did, what you expected and what happened. The [troubleshooting section](docs/getting-started.md#if-something-goes-wrong) shows where to find the log, which helps a lot.

## For developers

bspwm-rs is written in Rust on [Smithay](https://github.com/Smithay/smithay). [CONTRIBUTING.md](CONTRIBUTING.md) explains how the code is organized, how to build and test it, and where the technical documents are.

## Thanks

To [bspwm](https://github.com/baskerville/bspwm) and [sxhkd](https://github.com/baskerville/sxhkd), whose design this follows, and to [Smithay](https://github.com/Smithay/smithay), which makes a Wayland desktop in Rust possible.

## License

bspwm-rs is free software under the [GNU General Public License](LICENSE), version 3 or later: you may use, study, share and change it, and a changed version you pass on must stay free in the same way. Parts come from bspwm and sxhkd; their terms are in [NOTICE](NOTICE).
