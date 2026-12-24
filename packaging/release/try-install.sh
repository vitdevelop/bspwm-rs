#!/bin/sh
# Installs the package from /dist in a clean container of its system, the way
# README.md says, and checks that it is complete. Used by the release workflow:
#
#   docker run --rm -v "$PWD/packaging":/packaging:ro -v "$PWD/dist":/dist:ro debian:trixie sh /packaging/release/try-install.sh
#
# It cannot start the session: that needs a screen.
set -eu
. /etc/os-release
cd /dist
case "$ID" in
debian | ubuntu)
	export DEBIAN_FRONTEND=noninteractive
	apt-get update -q
	apt-get install -q -y "./$(basename "$(ls bspwm-rs-"$ID$VERSION_ID"-*.deb)")"
	;;
fedora) dnf install -y ./bspwm-rs-fedora"$VERSION_ID"-x86_64.rpm ;;
opensuse*) zypper --non-interactive install --recommends --allow-unsigned-rpm ./bspwm-rs-opensuse-tumbleweed-x86_64.rpm ;;
alpine) apk add --allow-untrusted ./bspwm-rs-alpine"${VERSION_ID%.*}"-x86_64.apk ;;
arch) pacman -Syu --noconfirm && pacman -U --noconfirm ./bspwm-rs-arch-x86_64.pkg.tar.zst ;;
*) echo "no package for $PRETTY_NAME" >&2; exit 1 ;;
esac

echo
echo "== check on $PRETTY_NAME"
bad=0
missing=$(ldd /usr/bin/bspwm-rs /usr/bin/bspc-rs 2>&1 | grep -iE 'not found|no such file' || true)
[ -z "$missing" ] || { echo "libraries missing: $missing"; bad=1; }
for file in /usr/bin/bspwm-rs /usr/bin/bspc-rs /usr/bin/bspwm-rs-session /usr/bin/bspwm-rs-setup \
	/usr/share/wayland-sessions/bspwm-rs.desktop /usr/share/xdg-desktop-portal/bspwm-rs-portals.conf \
	/usr/share/bspwm-rs/session/bspwmrc /usr/share/bspwm-rs/session/sxhkdrc \
	/usr/share/licenses/bspwm-rs/LICENSE /usr/share/licenses/bspwm-rs/NOTICE; do
	[ -s "$file" ] || { echo "missing: $file"; bad=1; }
done
for lib in libEGL.so.1 libGLESv2.so.2; do
	[ -n "$(find /usr/lib* -name "$lib" 2>/dev/null)" ] || { echo "missing: $lib"; bad=1; }
done
# The setup a first login runs: starter settings for a new user.
HOME=$(mktemp -d) XDG_CONFIG_HOME='' bspwm-rs-setup | grep -c '^installed' | grep -qx 2 || { echo "bspwm-rs-setup did not install two files"; bad=1; }
# Talks to no session, so it must fail with a message, not a missing library.
bspc-rs query -M 2>&1 | head -2
[ "$bad" = 0 ] && echo "ok: $PRETTY_NAME"
exit "$bad"
