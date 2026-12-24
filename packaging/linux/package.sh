#!/usr/bin/env bash
# Package target/release/rustglide for Linux into dist/:
#   Rustglide-<version>-linux-amd64.deb         Debian, Ubuntu, Mint
#   Rustglide-<version>-linux-x86_64.AppImage   any distribution, no install
#   Rustglide-<version>-linux-x86_64.tar.gz     the binary with its menu entry
set -euo pipefail
cd "$(dirname "$0")/../.."

version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n1)
bin=target/release/rustglide
[ -x "$bin" ] || { echo "error: $bin missing (cargo build --release first)" >&2; exit 1; }
mkdir -p dist
name="dist/Rustglide-$version-linux"

# The files, as below a prefix such as /usr or ~/.local.
files() {
  install -Dm755 "$bin" "$1/bin/rustglide"
  install -Dm644 packaging/linux/rustglide.desktop "$1/share/applications/rustglide.desktop"
  for s in 48 128 256 512; do
    install -Dm644 "packaging/icons/rustglide-$s.png" "$1/share/icons/hicolor/${s}x${s}/apps/rustglide.png"
  done
  install -Dm644 LICENSE "$1/share/doc/rustglide/copyright"
  install -Dm644 NOTICE "$1/share/doc/rustglide/NOTICE"
}

# --- .deb
stage=dist/stage-deb
rm -rf "$stage"
files "$stage/usr"
glibc=$(objdump -T "$bin" | grep -o 'GLIBC_[0-9.]*' | sort -uV | tail -n1 | cut -d_ -f2)
mkdir "$stage/DEBIAN"
cat > "$stage/DEBIAN/control" <<EOF
Package: rustglide
Version: $version
Section: utils
Priority: optional
Architecture: amd64
Maintainer: PowerNapps <noreply@github.com>
Homepage: https://github.com/nappsllc/rustglide
Depends: libc6 (>= $glibc), libgcc-s1, libx11-6
Recommends: xdg-desktop-portal, xwayland
Installed-Size: $(du -sk "$stage/usr" | cut -f1)
Description: one keyboard and mouse for several computers
 Move the pointer off the edge of one computer's screen and it carries on
 onto the next one's, over Ethernet or Wi-Fi, with the keyboard and the
 clipboard. Works between Linux (X11, and GNOME or KDE Plasma on Wayland),
 Windows and macOS.
EOF
dpkg-deb --build --root-owner-group "$stage" "$name-amd64.deb"

# --- .tar.gz
stage=dist/stage-tar
rm -rf "$stage"
files "$stage/rustglide-$version"
cat > "$stage/rustglide-$version/INSTALL.txt" <<EOF
Rustglide $version for Linux (x86_64)

Run bin/rustglide from here, or install it for your user, with its menu entry:

    cp -r bin share ~/.local/

It needs libX11 (every desktop has it). On Wayland it also needs
xdg-desktop-portal with GNOME 45+ or KDE Plasma 6.1+.
EOF
tar -C "$stage" --owner=0 --group=0 -czf "$name-x86_64.tar.gz" "rustglide-$version"

# --- .AppImage
stage=dist/AppDir
rm -rf "$stage"
files "$stage/usr"
cp packaging/linux/rustglide.desktop "$stage/"
cp packaging/icons/rustglide-256.png "$stage/rustglide.png"
ln -s rustglide.png "$stage/.DirIcon"
ln -s usr/bin/rustglide "$stage/AppRun"
tool=dist/.cache/appimagetool.AppImage
if [ ! -x "$tool" ]; then
  mkdir -p dist/.cache
  curl -fsSL --retry 3 -o "$tool.part" https://github.com/AppImage/appimagetool/releases/download/continuous/appimagetool-x86_64.AppImage
  chmod +x "$tool.part"
  mv "$tool.part" "$tool"
fi
# Extracting instead of mounting: no FUSE on CI.
ARCH=x86_64 APPIMAGE_EXTRACT_AND_RUN=1 "$tool" --no-appstream "$stage" "$name-x86_64.AppImage"
ls -l "$name"*
