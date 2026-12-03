#!/usr/bin/env bash
# Builds the Linux x86-64 AppImage and tarball.
#
#   packaging/linux/package.sh [OUT_DIR]     (default: target/dist)
#
# Needs the build dependencies from the README, curl, and file. The AppImage
# comes from a pinned linuxdeploy, which bundles the libraries Weft links
# except the ones every system provides (glibc, graphics drivers, fontconfig).
set -euo pipefail

linuxdeploy_version="1-alpha-20251107-1"
linuxdeploy_sha256="c20cd71e3a4e3b80c3483cef793cda3f4e990aca14014d23c544ca3ce1270b4d"

cd "$(dirname "$0")/../.."
out="${1:-target/dist}"
mkdir -p "$out"
out="$(cd "$out" && pwd)"

pkgid="$(cargo pkgid -p weft)"
version="${pkgid##*[#@]}"
arch="x86_64"

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

echo "==> Building Weft $version"
cargo build --release --locked -p weft
cargo xtask icons "$tmp/icon"

echo "==> Laying out the install tree"
usr="$tmp/AppDir/usr"
install -Dm755 target/release/weft "$usr/bin/weft"
install -Dm644 packaging/linux/tech.fnord.weft.desktop "$usr/share/applications/tech.fnord.weft.desktop"
install -Dm644 packaging/linux/tech.fnord.weft.metainfo.xml "$usr/share/metainfo/tech.fnord.weft.metainfo.xml"
for size in 16 24 32 48 64 128 256 512; do
    install -Dm644 "$tmp/icon/weft-$size.png" "$usr/share/icons/hicolor/${size}x${size}/apps/tech.fnord.weft.png"
done
install -Dm644 assets/icon/weft.svg "$usr/share/icons/hicolor/scalable/apps/tech.fnord.weft.svg"

echo "==> Building the tarball"
name="weft-$version-linux-$arch"
mkdir -p "$tmp/$name"
cp -R "$usr/." "$tmp/$name/"
cp LICENSE-MIT LICENSE-APACHE README.md "$tmp/$name/"
tar -C "$tmp" -czf "$out/$name.tar.gz" "$name"

echo "==> Building the AppImage"
linuxdeploy="$tmp/linuxdeploy-$arch.AppImage"
curl -fsSL -o "$linuxdeploy" \
    "https://github.com/linuxdeploy/linuxdeploy/releases/download/$linuxdeploy_version/linuxdeploy-$arch.AppImage"
echo "$linuxdeploy_sha256  $linuxdeploy" | sha256sum -c -
chmod +x "$linuxdeploy"
appimage="$out/Weft-$version-linux-$arch.AppImage"
rm -f "$appimage"
# Containers have no FUSE, so the tools run extracted.
(
    cd "$tmp"
    APPIMAGE_EXTRACT_AND_RUN=1 LDAI_OUTPUT="$appimage" "$linuxdeploy" \
        --appdir "$tmp/AppDir" \
        --desktop-file "$usr/share/applications/tech.fnord.weft.desktop" \
        --icon-file "$usr/share/icons/hicolor/256x256/apps/tech.fnord.weft.png" \
        --output appimage
)
test -f "$appimage"

echo "==> Done"
ls -l "$out/$name.tar.gz" "$appimage"
