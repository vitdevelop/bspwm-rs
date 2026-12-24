#!/bin/sh
# Builds the bspwm-rs package of the Linux system this runs on. Made for a clean
# container; the release workflow and a test by hand run the same thing:
#
#   docker run --rm -v "$PWD":/src:ro -v "$PWD/dist":/dist debian:trixie sh /src/packaging/release/build.sh
#
# Steps can be given by name (deps, compile, check, package); default is all.
# `deps` alone also shows what is needed to build on that system.
set -eu
SRC=$(cd "$(dirname "$0")/../.." && pwd)
DIST=${DIST:-/dist}
WORK=${WORK:-/work}
. /etc/os-release
export CARGO_TARGET_DIR="$WORK/target" CARGO_TERM_COLOR="${CARGO_TERM_COLOR:-never}"
version=$(sed -n 's/^version = "\(.*\)"/\1/p' "$SRC/Cargo.toml" | head -1)
say() { printf '\n== %s\n' "$*"; }

deps() {
	say "tools and libraries for $PRETTY_NAME"
	case "$ID" in
	debian | ubuntu)
		export DEBIAN_FRONTEND=noninteractive
		apt-get update -q
		apt-get install -q -y --no-install-recommends build-essential pkg-config git curl ca-certificates cargo \
			libinput-dev libxkbcommon-dev libseat-dev libudev-dev libdrm-dev libgbm-dev libpixman-1-dev libwayland-dev
		;;
	fedora)
		dnf install -y gcc git curl pkgconf-pkg-config rpm-build cargo \
			libinput-devel libxkbcommon-devel libseat-devel systemd-devel libdrm-devel mesa-libgbm-devel pixman-devel wayland-devel
		;;
	opensuse*)
		zypper --non-interactive install gcc git curl tar gzip pkgconf-pkg-config rpm-build cargo \
			libinput-devel libxkbcommon-devel seatd-devel systemd-devel libdrm-devel libgbm-devel libpixman-1-0-devel wayland-devel
		;;
	alpine)
		apk add build-base git curl pkgconf abuild cargo \
			libinput-dev libxkbcommon-dev libseat-dev eudev-dev libdrm-dev mesa-dev pixman-dev wayland-dev
		;;
	arch)
		pacman -Syu --noconfirm --needed base-devel git rust \
			libinput libxkbcommon seatd systemd-libs libdrm mesa pixman wayland
		;;
	*) echo "no package for $PRETTY_NAME" >&2; exit 1 ;;
	esac
	# Smithay needs Rust 1.88; older systems get a current one from rustup.
	if [ "$(cargo --version | sed 's/^cargo 1\.\([0-9]*\).*/\1/')" -lt 88 ]; then
		say "$(cargo --version) is too old, using rustup"
		curl -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
	fi
}

compile() {
	say "compile"
	cargo --version
	cd "$SRC"
	cargo build --release --locked --no-default-features --features real -p bsp-compositor -p bspc-rs
}

check() {
	say "test"
	cd "$SRC"
	# As in packaging/arch/PKGBUILD: every crate, the compositor with the
	# backend that is packaged. Unoptimised, which compiles much faster.
	cargo test --locked --workspace --exclude bsp-compositor
	cargo test --locked --no-default-features --features real -p bsp-compositor
}

stage() {
	rm -rf "$WORK/stage"
	"$SRC/packaging/install.sh" --prefix /usr --destdir "$WORK/stage" --target "$CARGO_TARGET_DIR/release"
	gzip -9n "$WORK"/stage/usr/share/man/man*/*
}

package() {
	say "package $version"
	mkdir -p "$DIST"
	case "$ID" in
	debian | ubuntu) deb ;;
	fedora) rpm_package "$DIST/bspwm-rs-fedora$VERSION_ID-x86_64.rpm" ;;
	opensuse-tumbleweed) rpm_package "$DIST/bspwm-rs-opensuse-tumbleweed-x86_64.rpm" ;;
	alpine) apk_package ;;
	arch) arch_package ;;
	esac
	ls -l "$DIST"
}

deb() {
	stage
	# dpkg-shlibdeps finds the libraries the programs are linked to; EGL and
	# GLES are opened at run time and named by hand.
	mkdir -p "$WORK/deb/debian"
	cd "$WORK/deb"
	printf 'Source: bspwm-rs\n\nPackage: bspwm-rs\nArchitecture: any\n' > debian/control
	libs=$(dpkg-shlibdeps -O "$WORK/stage/usr/bin/bspwm-rs" "$WORK/stage/usr/bin/bspc-rs" | sed -n 's/^shlibs:Depends=//p')
	[ -n "$libs" ]
	# where Debian looks for it
	cp "$SRC/NOTICE" "$WORK/stage/usr/share/doc/bspwm-rs/copyright"
	mkdir -p "$WORK/stage/DEBIAN"
	cat > "$WORK/stage/DEBIAN/control" <<-CONTROL
		Package: bspwm-rs
		Version: $version-1~$ID$VERSION_ID
		Architecture: $(dpkg --print-architecture)
		Maintainer: vitdevelop <https://github.com/vitdevelop/bspwm-rs>
		Installed-Size: $(du -sk "$WORK/stage/usr" | cut -f1)
		Depends: $libs, libegl1, libgles2, libgl1-mesa-dri, procps
		Recommends: foot | alacritty | kitty | x-terminal-emulator, rofi | fuzzel | wofi, xwayland, fonts-dejavu-core, adwaita-icon-theme, dbus-bin
		Suggests: waybar, swaybg, kanshi, dunst, grim, slurp, wl-clipboard, swaylock, brightnessctl, playerctl, xdg-desktop-portal-wlr, xdg-desktop-portal-gtk
		Section: x11
		Priority: optional
		Homepage: https://github.com/vitdevelop/bspwm-rs
		Description: Wayland compositor that behaves like bspwm
		 A tiling window manager for Wayland that takes the bspc commands and the
		 bspwmrc and sxhkdrc files of bspwm.
	CONTROL
	dpkg-deb --root-owner-group --build "$WORK/stage" "$DIST/bspwm-rs-$ID$VERSION_ID-$(dpkg --print-architecture).deb"
}

rpm_package() {
	stage
	rpmbuild -bb --define "_topdir $WORK/rpm" --define "stage $WORK/stage" --define "pkgversion $version" "$SRC/packaging/rpm/bspwm-rs.spec"
	cp "$WORK"/rpm/RPMS/*/bspwm-rs-*.rpm "$1"
}

apk_package() {
	stage
	rm -rf "$WORK/apk"
	mkdir -p "$WORK/apk/bspwm-rs"
	sed "s/^pkgver=.*/pkgver=$version/" "$SRC/packaging/alpine/APKBUILD" > "$WORK/apk/bspwm-rs/APKBUILD"
	cd "$WORK/apk/bspwm-rs"
	# A key only for this build: users install with --allow-untrusted.
	[ -f /root/.abuild/abuild.conf ] || abuild-keygen -a -n
	STAGE="$WORK/stage" REPODEST="$WORK/apk/out" abuild -F -d -K rootpkg
	cp "$(find "$WORK/apk/out" -name 'bspwm-rs-[0-9]*.apk')" "$DIST/bspwm-rs-alpine${VERSION_ID%.*}-x86_64.apk"
}

arch_package() {
	# makepkg refuses to run as root, and builds in the source tree.
	id builder >/dev/null 2>&1 || useradd -m builder
	rm -rf "$WORK/arch"
	mkdir -p "$WORK/arch"
	# Without what earlier builds by hand left in the checkout.
	tar -C "$SRC" -cf - --exclude=./target --exclude=./dist --exclude=./packaging/arch/src --exclude=./packaging/arch/pkg \
		--exclude='./packaging/arch/*.pkg.tar.zst' . | tar -C "$WORK/arch" -xf -
	chown -R builder: "$WORK/arch"
	# Compiled and tested by the steps before; the PKGBUILD does both itself.
	su builder -c "cd '$WORK/arch/packaging/arch' && makepkg --nodeps --noconfirm"
	cp "$WORK"/arch/packaging/arch/bspwm-rs-git-[0-9]*-x86_64.pkg.tar.zst "$DIST/bspwm-rs-arch-x86_64.pkg.tar.zst"
}

[ $# -gt 0 ] || {
	# makepkg compiles and tests on its own
	if [ "$ID" = arch ]; then set -- deps package; else set -- deps compile check package; fi
}
for step in "$@"; do
	[ ! -f "$HOME/.cargo/env" ] || . "$HOME/.cargo/env"
	"$step"
done
