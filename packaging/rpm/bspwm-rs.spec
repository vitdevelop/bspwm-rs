# Wraps the files packaging/install.sh put into %%{stage}; see
# packaging/release/build.sh, which calls this for Fedora and openSUSE.
%global debug_package %{nil}
# Keep the symbols and line tables a panic backtrace needs.
%global __strip /bin/true
%global __brp_strip %{nil}
%global __brp_strip_static_archive %{nil}
%global __brp_strip_comment_note %{nil}

Name:           bspwm-rs
Version:        %{pkgversion}
Release:        1%{?dist}
Summary:        Wayland compositor that behaves like bspwm
License:        GPL-3.0-or-later
URL:            https://github.com/vitdevelop/bspwm-rs

# The linked libraries are found by rpm; EGL and GLES are opened at run time.
Requires:       libEGL.so.1()(64bit)
Requires:       libGLESv2.so.2()(64bit)
%if 0%{?suse_version}
Requires:       Mesa-dri
Recommends:     xwayland
Recommends:     dejavu-fonts
Recommends:     dbus-1-tools
%else
Requires:       mesa-libEGL
Requires:       mesa-dri-drivers
Recommends:     xorg-x11-server-Xwayland
Recommends:     dejavu-sans-mono-fonts
Recommends:     dbus-tools
%endif
Requires:       procps
Recommends:     foot
Recommends:     rofi
Recommends:     adwaita-cursor-theme

%description
A tiling window manager for Wayland that takes the bspc commands and the
bspwmrc and sxhkdrc files of bspwm.

%install
cp -a %{stage}/. %{buildroot}/

%files
%{_bindir}/bspwm-rs
%{_bindir}/bspc-rs
%{_bindir}/bspwm-rs-session
%{_bindir}/bspwm-rs-setup
%{_datadir}/bspwm-rs
%{_datadir}/wayland-sessions/bspwm-rs.desktop
%{_datadir}/xdg-desktop-portal/bspwm-rs-portals.conf
%{_mandir}/man1/bspwm-rs.1*
%{_mandir}/man1/bspc-rs.1*
%{_mandir}/man5/bspwm-rs-sxhkdrc.5*
%{_datadir}/doc/bspwm-rs
%license %{_datadir}/licenses/bspwm-rs/LICENSE
%license %{_datadir}/licenses/bspwm-rs/NOTICE
%dir %{_datadir}/licenses/bspwm-rs
