# Make it yours

Every recipe here is short, and you can copy it as it is. Take the ones you like and leave the rest. If you are new, read [Getting started](getting-started.md) first.

The commands that install programs are written for Arch Linux, as `sudo pacman -S something`. On Debian or Ubuntu write `sudo apt install something`, on Fedora `sudo dnf install something`, on openSUSE `sudo zypper install something`; the names are nearly always the same.

- [How settings work](#how-settings-work)
- **Looks:** [Gaps, borders and colors](#gaps-borders-and-colors) · [A wallpaper](#a-wallpaper) · [A bar](#a-bar)
- **Devices:** [Your keyboard layout](#your-keyboard-layout) · [Touchpad and mouse](#touchpad-and-mouse) · [Screens](#screens)
- **Habits:** [Your own keys](#your-own-keys) · [Touchpad gestures](#touchpad-gestures) · [Programs that start by themselves](#programs-that-start-by-themselves) · [A place for each program](#a-place-for-each-program)

## How settings work

There are three small text files:

| File | What is in it |
| --- | --- |
| `~/.config/bspwm/bspwmrc` | how things look, and which programs start by themselves |
| `~/.config/sxhkd/sxhkdrc` | the keys |
| `~/.config/bspwm-rs/session.env` | the keyboard layout. You create this one if you need it |

(`~` is your home folder. Folders that start with a dot are hidden; most file managers show them with **Ctrl + H**.)

1. Open the file in any text editor. An easy one for the terminal is nano. Install it once with `sudo pacman -S nano`, then type `nano ~/.config/bspwm/bspwmrc`. **Ctrl + O** and Enter saves, **Ctrl + X** closes it.
2. Change something and save. A line that starts with `#` is a note, or a setting that is switched off. Remove the `#` to switch it on.
3. Press **Super + Escape**. The change is there at once, and your windows stay open. Only a line that you *removed* keeps its effect until you log in again.

**Try before you write.** Most lines in `bspwmrc` are commands that you can type into a terminal to see what they do. This makes the gaps wider right away:

```
bspc config window_gap 24
```

It lasts until you press Super + Escape or log out. If you like it, put the same line into `bspwmrc`.

**Made a mistake?** A line with a typing mistake is skipped and the others still work. To get the original files back, run `bspwm-rs-setup --force`; yours are kept with `.bak` at the end.

## Gaps, borders and colors

In `bspwmrc`, find these lines and change the values:

```
bspc config window_gap 24                       # space between windows
bspc config border_width 2                      # thickness of the border
bspc config focused_border_color '#f0c987'      # the window you are typing in
bspc config normal_border_color '#586e75'       # the others
```

Colors are written as `#` and six digits or letters; search the web for "color picker" to find yours. The values above are the ones in the picture on the [front page](../README.md).

## A wallpaper

1. Install the program that shows it: `sudo pacman -S swaybg`
2. In `bspwmrc`, find the line that starts with `wallpaper=` and put in your picture:

   ```
   wallpaper=$HOME/Pictures/mountains.png
   ```

3. Press **Super + Escape**.

No picture yet? `sudo pacman -S archlinux-wallpaper` brings some, in `/usr/share/backgrounds/archlinux`. The default settings use one of them.

## A bar

A bar shows your desktops, the time, the battery and so on. bspwm-rs doesn't come with one and doesn't mind which one you use: any bar made for Wayland that supports *layer-shell* works. Here is an example with [Waybar](https://github.com/Alexays/Waybar).

![A bar at the top of the screen with the desktops, the time, and the use of processor and memory](images/bar.png)

1. `sudo pacman -S waybar`
2. Create the file `~/.config/waybar/config.jsonc` (make the folder first with `mkdir -p ~/.config/waybar`):

   ```
   {
     "layer": "top",
     "modules-left": ["ext/workspaces"],
     "modules-center": ["clock"],
     "modules-right": ["cpu", "memory"],
     "ext/workspaces": { "format": "{name}", "on-click": "activate", "sort-by-id": true }
   }
   ```

3. In `bspwmrc`, remove the `#` in front of `start waybar`. For another bar, write its name instead.
4. Press **Super + Escape**.

`ext/workspaces` is the part that shows the desktops. If you already have a Waybar setup from another desktop, use it in place of `sway/workspaces` or `hyprland/workspaces`. Scripts for bspwm bars, which read `bspc subscribe report`, work too.

## Your keyboard layout

The keyboard is US English until you choose another one. Create `~/.config/bspwm-rs/session.env` (make the folder first with `mkdir -p ~/.config/bspwm-rs`):

```
XKB_DEFAULT_LAYOUT=us,de
XKB_DEFAULT_OPTIONS=grp:alt_shift_toggle
```

This gives you two layouts, US and German, and **Alt + Shift** switches between them. For a single layout, write only that one and leave the second line out. It takes effect at the next login. To try it now, type this in a terminal:

```
bspc input keyboard --layout us,de --options grp:alt_shift_toggle
```

`localectl list-x11-keymap-layouts` lists all layouts, and `localectl list-x11-keymap-options` all options. A popular one is `caps:escape`, which turns Caps Lock into Escape. Separate several options with a comma.

How fast a held key repeats is a line in `bspwmrc`: first how many times per second, then how many milliseconds to wait before it starts.

```
bspc input keyboard -r 40 300
```

## Touchpad and mouse

Put the lines you like into `bspwmrc`:

```
bspc input touchpad --tap on                # tap to click
bspc input touchpad --natural-scroll on     # the page follows your fingers
bspc input touchpad --dwt on                # ignore the touchpad while typing
bspc input touchpad --accel 0.3             # pointer speed, from -1 to 1
bspc input touchpad --scroll-factor 0.7     # slower scrolling
bspc input pointer --accel -0.2             # the same for mice

bspc config focus_follows_pointer true      # no click needed: the window under the pointer is the one you type in
bspc config cursor_hide_on_typing true      # hide the pointer while you type
```

`bspc input` lists your devices. Add a name in quotes, such as `bspc input "Logitech USB Mouse"`, to see what one of them can do.

## Screens

`bspc output` lists your screens, with names like `eDP-1` (usually the built-in screen of a laptop) or `HDMI-A-1`. Add a name to see its settings and the sizes it can show. Use the names from your list in these lines:

```
bspc output eDP-1 --scale 1.5                    # everything larger
bspc output HDMI-A-1 -m 1920x1080@60             # size and refresh rate
bspc output HDMI-A-1 -p 1920 0                   # place it to the right of a 1920 wide screen
```

Try them in a terminal, then put the ones that fit into `bspwmrc`. Each screen has its own ten desktops.

**Turn a screen off**, for example the one of your laptop while you work on a bigger one:

```
bspc output eDP-1 --off
bspc output eDP-1 --on
```

Nothing gets lost: windows on desktop 2 of that screen move to desktop 2 of the other one, and so on. They stay there when you turn the screen on again. The last screen that is on can't be turned off. If you unplug it, the one you had turned off comes back by itself, with all your windows.

To do this whenever you close the lid, add this to `sxhkdrc`:

```
# lid closed: use only the other screen
switch:lid:{on,off}
	bspc output eDP-1 --{off,on}
```

With a second screen connected, closing the lid normally doesn't put the laptop to sleep. If yours does, set `HandleLidSwitchDocked=ignore` in `/etc/systemd/logind.conf`. And if you open the lid while the screen is locked, the laptop's screen stays dark: unlock on the other one, then close and open the lid once more.

**Different places, different screens.** `kanshi` recognises which screens are connected and arranges them for you. Install it (`sudo pacman -S kanshi`), describe your places in `~/.config/kanshi/config`, and it starts at your next login:

```
profile desk {
	output HDMI-A-1 enable
	output eDP-1 disable
}

profile travel {
	output eDP-1 enable
}
```

Use your own names from `bspc output`. A profile applies when exactly the screens it lists are connected, so write one for each combination you use.

**When you unplug a screen**, its windows wait, out of sight, until you plug it in again. To take them with you, turn the screen off first, with `bspc output HDMI-A-1 --off`, and unplug it then.

## Your own keys

`sxhkdrc` is easy to read: a line with the key, and below it, indented with a tab, what should happen. Add your own at the end:

```
# open the browser
super + b
	firefox

# picture of a part of the screen, copied to the clipboard
Print
	grim -g "$(slurp)" - | wl-copy

# picture of the whole screen, saved in Pictures
shift + Print
	grim ~/Pictures/screenshot-$(date +%F-%H%M%S).png

# lock the screen
super + x
	swaylock -f -c 1f3a4d

# volume and brightness keys
XF86Audio{Raise,Lower}Volume
	wpctl set-volume @DEFAULT_AUDIO_SINK@ 5%{+,-}
XF86AudioMute
	wpctl set-mute @DEFAULT_AUDIO_SINK@ toggle
XF86MonBrightness{Up,Down}
	brightnessctl set {+5%,5%-}
```

Install the programs they use: `sudo pacman -S --needed grim slurp wl-clipboard swaylock wireplumber brightnessctl`. Then press **Super + Escape**.

After locking the screen, type your usual password and press Enter to come back; there is no box to type in, just a plain color.

Curly brackets write several keys at once. In the volume lines, *Raise* goes with `+` and *Lower* with `-`. If a key is already used further up in the file, change it there instead of adding it twice.

Do you use the same `sxhkdrc` on several computers? Keys for only one of them can go into `~/.config/bspwm-rs/sxhkdrc` there. It is read as well.

All the details are in `man bspwm-rs-sxhkdrc`.

## Touchpad gestures

These go into `sxhkdrc` too:

```
# three fingers left or right: next or previous desktop
gesture:swipe:3:{left,right}
	bspc desktop -f {next,prev}.local

# four fingers together: the program launcher
gesture:pinch:4:in
	rofi -show drun
```

Use three fingers or more, because two are for scrolling.

## Programs that start by themselves

In `bspwmrc`, in the part called *Autostart*, add a line with `start` and the program:

```
start udiskie    # makes USB sticks available when you plug them in
```

It starts when you log in, if it is installed. Reading the settings again with Super + Escape doesn't start it twice. The default settings already do this for a few helpers: `swaybg` (wallpaper), `dunst` (notifications), `kanshi` (switches between screen setups you describe), `gammastep` (warmer light in the evening) and `cliphist` (clipboard history). Install the ones you want, and they start at your next login. `kanshi` and `gammastep` also need a short settings file of their own (`man kanshi`, `man gammastep`).

## A place for each program

Rules say where a program's window goes. In `bspwmrc`:

```
bspc rule -a firefox desktop='^2' follow=on     # always on desktop 2, and take me there
bspc rule -a thunar state=floating center=on    # float in the middle of the screen
```

`^2` means the second desktop.

Put this line above your first rule. It clears the old rules when the file is read again, so that rules you changed or removed don't stay behind:

```
bspc rule -r '*:*:*'
```

The first word is the name the program gives itself, which isn't always the name you know. To find it, type this in a terminal and click the window you want to know about within three seconds:

```
sleep 3; bspc query -T -n | grep -o '"className":"[^"]*"'
```

It prints something like `"className":"Alacritty"`. The word after the colon is the name to use. Capital letters matter.

## More

`man bspc-rs` lists every setting and command, and has examples at the end. The settings above are only the ones most people want first.

Something missing here, or harder than it should be? Please [tell us](https://github.com/vitdevelop/bspwm-rs/issues).
