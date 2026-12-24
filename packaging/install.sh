#!/bin/sh
# Installs bspwm-rs for everyone on this computer, from a finished build:
#
#   cargo build --release --locked --no-default-features --features real -p bsp-compositor -p bspc-rs
#   sudo packaging/install.sh
#
# --uninstall     remove what this script installs (not the settings in ~/.config)
# --prefix DIR    where to install; default /usr/local
# --destdir DIR   put everything below DIR instead of /, to make a package
# --target DIR    where the built programs are; default target/release here
#
# The packages are made with it too, so that they all hold the same files.
set -eu
umask 022 # new folders must be readable for everyone, whatever root's own umask
root=$(cd "$(dirname "$0")/.." && pwd)
prefix=/usr/local destdir='' target=$root/target/release remove=0
usage() { sed -n '2,/^set /{/^#/s/^# \{0,1\}//p}' "$0"; }
while [ $# -gt 0 ]; do
	case "$1" in
	--uninstall) remove=1 ;;
	--prefix | --destdir | --target)
		[ $# -ge 2 ] || { echo "$1 needs a folder" >&2; exit 2; }
		case "$1" in
		--prefix) prefix=${2%/} ;;
		--destdir) destdir=${2%/} ;;
		--target) target=${2%/} ;;
		esac
		shift ;;
	-h | --help) usage; exit 0 ;;
	*) echo "unknown option: $1" >&2; usage >&2; exit 2 ;;
	esac
	shift
done
case "$prefix" in /*) ;; *) echo "--prefix needs a full path, such as /usr/local" >&2; exit 2 ;; esac

if [ "$remove" = 0 ]; then
	for program in bspwm-rs bspc-rs; do
		[ -x "$target/$program" ] || {
			echo "$target/$program is missing. Build it first, as your normal user:" >&2
			echo "  cargo build --release --locked --no-default-features --features real -p bsp-compositor -p bspc-rs" >&2
			exit 1
		}
	done
fi
if [ -z "$destdir" ] && [ "$(id -u)" != 0 ]; then
	echo "this changes system folders; run it with sudo" >&2
	exit 1
fi

entry=/usr/share/wayland-sessions/bspwm-rs.desktop
if [ -z "$destdir" ] && [ "$prefix" != /usr ] && [ -e /usr/bin/bspwm-rs ] && [ "$remove" = 0 ]; then
	echo "bspwm-rs is already installed as a package (/usr/bin/bspwm-rs). Remove that first:" >&2
	echo "both would use the same entry on the login screen." >&2
	exit 1
fi

# put <mode> <source> <destination> [sed expression]
put() {
	dst=$destdir$3
	if [ "$remove" = 1 ]; then
		if [ -e "$dst" ]; then rm -f "$dst"; echo "removed   $dst"; fi
		return 0
	fi
	mkdir -p "$(dirname "$dst")"
	# Not written over in place: a running program must keep its own file.
	new=$dst.new.$$
	if [ $# -ge 4 ]; then sed "$4" "$2" > "$new"; else cp "$2" "$new"; fi
	chmod "$1" "$new"
	mv -f "$new" "$dst"
	[ -n "$destdir" ] || echo "installed $dst"
}

bin=$prefix/bin share=$prefix/share
put 755 "$target/bspwm-rs" "$bin/bspwm-rs"
put 755 "$target/bspc-rs" "$bin/bspc-rs"

# starts the session; and the first-run setup, which copies the starter settings
# into ~/.config and never overwrites any
session=$root/contrib/session
put 755 "$session/bspwm-rs-session" "$bin/bspwm-rs-session" "s|@REPO@/target/release|$bin|"
put 755 "$session/install.sh" "$bin/bspwm-rs-setup" "s|/usr/share/bspwm-rs|$share/bspwm-rs|"
put 755 "$session/bspwmrc" "$share/bspwm-rs/session/bspwmrc"
put 644 "$session/sxhkdrc" "$share/bspwm-rs/session/sxhkdrc"

# The entry on the login screen. Always below /usr/share: that is the only folder
# every login screen looks in. It names the full path, because a login screen may
# not search /usr/local/bin.
# When removing, only if it is ours and not a package's.
if [ "$remove" = 0 ] || grep -qsx "Exec=$bin/bspwm-rs-session" "$destdir$entry"; then
	put 644 "$session/bspwm-rs.desktop" "$entry" "s|=bspwm-rs-session\$|=$bin/bspwm-rs-session|"
fi
# screenshots and screen sharing
put 644 "$root/contrib/portals/bspwm-rs-portals.conf" "$share/xdg-desktop-portal/bspwm-rs-portals.conf"

for page in bspwm-rs.1 bspc-rs.1 bspwm-rs-sxhkdrc.5; do
	put 644 "$root/docs/man/$page" "$share/man/man${page##*.}/$page"
done
licenses=$share/licenses/bspwm-rs
put 644 "$root/LICENSE" "$licenses/LICENSE"
put 644 "$root/NOTICE" "$licenses/NOTICE"

doc=$share/doc/bspwm-rs
put 644 "$root/README.md" "$doc/README.md"
for page in getting-started configuration migrating; do
	put 644 "$root/docs/$page.md" "$doc/docs/$page.md"
done
for picture in "$root"/docs/images/*.png; do
	put 644 "$picture" "$doc/docs/images/$(basename "$picture")"
done

if [ "$remove" = 1 ]; then
	# Only folders that are bspwm-rs's own, and only once empty.
	for dir in "$doc/docs/images" "$doc/docs" "$doc" "$licenses" "$share/bspwm-rs/session" "$share/bspwm-rs"; do
		[ ! -d "$destdir$dir" ] || rmdir "$destdir$dir" 2>/dev/null || true
	done
elif [ -z "$destdir" ]; then
	echo
	echo "Done. Log out and choose bspwm-rs on the login screen, or run bspwm-rs-session on a text console."
fi
