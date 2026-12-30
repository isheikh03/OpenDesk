#!/bin/bash
# Builds an installable package: dist/opendesk_<version>_<arch>.deb
#
# The package works on the build machine's Ubuntu or Debian version and newer, so
# build on the oldest one you need to support.
set -euo pipefail
cd "$(dirname "$0")/.."

if ! command -v nasm >/dev/null; then
    echo "nasm is required, or video encoding silently becomes much slower." >&2
    echo "Install it with: sudo apt install nasm" >&2
    exit 1
fi

cargo build --profile dist -p opendesk
target_dir=$(cargo metadata --format-version 1 --no-deps \
    | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')
version=$(cargo metadata --format-version 1 --no-deps \
    | python3 -c 'import json,sys; print(next(p["version"] for p in json.load(sys.stdin)["packages"] if p["name"]=="opendesk"))')
arch=$(dpkg --print-architecture)

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
root="$work/root"
install -D -m 755 "$target_dir/dist/opendesk" "$root/usr/bin/opendesk"
strip "$root/usr/bin/opendesk"
install -D -m 644 packaging/opendesk.desktop "$root/usr/share/applications/opendesk.desktop"
install -D -m 644 packaging/opendesk.svg "$root/usr/share/icons/hicolor/scalable/apps/opendesk.svg"
for size in 16 24 32 48 64 128 256 512; do
    install -D -m 644 "packaging/icons/opendesk-$size.png" \
        "$root/usr/share/icons/hicolor/${size}x${size}/apps/opendesk.png"
done
install -D -m 644 packaging/deb/70-opendesk-uinput.rules "$root/usr/lib/udev/rules.d/70-opendesk-uinput.rules"
install -D -m 644 packaging/deb/ufw-profile "$root/etc/ufw/applications.d/opendesk"
install -D -m 644 LICENSE "$root/usr/share/doc/opendesk/copyright"
mkdir -p "$root/usr/lib/modules-load.d"
echo uinput > "$root/usr/lib/modules-load.d/opendesk.conf"

# Work out the library packages the program links against.
mkdir -p "$work/debian"
printf 'Source: opendesk\n\nPackage: opendesk\nArchitecture: any\n' > "$work/debian/control"
depends=$(cd "$work" && dpkg-shlibdeps -O root/usr/bin/opendesk 2>/dev/null | sed -n 's/^shlibs:Depends=//p')

mkdir -p "$root/DEBIAN"
cat > "$root/DEBIAN/control" <<CONTROL
Package: opendesk
Version: $version
Architecture: $arch
Maintainer: OpenDesk contributors <noreply@example.invalid>
Section: net
Priority: optional
Depends: $depends, libxkbcommon0, libwayland-client0, libvulkan1
Recommends: zenity | kdialog, mesa-vulkan-drivers, pipewire, xdg-desktop-portal, xdg-desktop-portal-gnome | xdg-desktop-portal-backend, libxkbcommon-x11-0, libxcursor1
Description: Control another computer on your network with an ID and passcode
 OpenDesk shares a computer's screen with, and takes mouse and keyboard input
 from, another computer on the same local network. Connections are encrypted,
 need a passcode, and must be accepted by the person at the shared computer. No
 server or internet connection is involved.
CONTROL
echo /etc/ufw/applications.d/opendesk > "$root/DEBIAN/conffiles"
install -m 755 packaging/deb/postinst "$root/DEBIAN/postinst"
install -m 755 packaging/deb/postrm "$root/DEBIAN/postrm"

mkdir -p dist
out="dist/opendesk_${version}_${arch}.deb"
dpkg-deb --root-owner-group --build "$root" "$out" >/dev/null
echo "Built $out"
