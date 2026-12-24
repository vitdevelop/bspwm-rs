#!/bin/sh
# Installs the session config into ~/.config. Never overwrites an existing file
# unless --force is given; that keeps a copy (.bak, .bak.1, ...) of a config it
# replaces. --no-launcher skips ~/.local/bin/bspwm-rs-session.
#
# Run from a source checkout it also installs the launcher into ~/.local/bin;
# an installed bspwm-rs has this script as `bspwm-rs-setup` next to the configs in
# /usr/share/bspwm-rs/session and the launcher in /usr/bin.
set -eu
HERE=$(cd "$(dirname "$0")" && pwd)
SRC=$HERE
[ -f "$SRC/bspwmrc" ] || SRC=/usr/share/bspwm-rs/session
REPO=$(cd "$HERE/../.." 2>/dev/null && pwd || echo /usr)
CFG="${XDG_CONFIG_HOME:-$HOME/.config}"
force=0; launcher=1
for a in "$@"; do
	case "$a" in
	--force) force=1 ;;
	--no-launcher) launcher=0 ;;
	esac
done

put() { # put <mode> <src> <dst>
	if [ -e "$3" ] && [ "$force" = 0 ]; then echo "exists, kept: $3"; return; fi
	mkdir -p "$(dirname "$3")"
	sed "s|@REPO@|$REPO|g" "$2" > "$3"; chmod "$1" "$3"; echo "installed:   $3"
}
backup() { # backup <src> <dst>: copies dst aside if `put` would change it
	[ "$force" = 1 ] && [ -e "$2" ] || return 0
	sed "s|@REPO@|$REPO|g" "$1" | cmp -s - "$2" && return 0
	bak=$2.bak; n=1
	while [ -e "$bak" ]; do bak=$2.bak.$n; n=$((n + 1)); done
	cp -p "$2" "$bak"; echo "backup:      $bak"
}
backup "$SRC/bspwmrc" "$CFG/bspwm/bspwmrc"
backup "$SRC/sxhkdrc" "$CFG/sxhkd/sxhkdrc"
put 755 "$SRC/bspwmrc" "$CFG/bspwm/bspwmrc"
put 644 "$SRC/sxhkdrc" "$CFG/sxhkd/sxhkdrc"
# only from a source checkout: a packaged install has the launcher in /usr/bin
[ "$launcher" = 1 ] && [ -f "$SRC/bspwm-rs-session" ] && put 755 "$SRC/bspwm-rs-session" "$HOME/.local/bin/bspwm-rs-session"
exit 0
