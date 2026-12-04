#!/usr/bin/env bash
# Renders the AUR packages for a published release.
#
#   packaging/aur/render.sh VERSION [OUT_DIR]     (default: target/aur)
#
# Writes OUT_DIR/weft and OUT_DIR/weft-bin, each with a PKGBUILD and .SRCINFO
# ready to commit to its AUR repository. The checksums come from the release's
# GitHub assets, so the release must be published first. Needs curl and
# makepkg, which refuses to run as root.
set -euo pipefail

version="${1:?usage: render.sh VERSION [OUT_DIR]}"
version="${version#v}"
cd "$(dirname "$0")/../.."
out="${2:-target/aur}"

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

sha256_of() {
    curl -fsSL --retry 3 -o "$tmp/download" "$1"
    sha256sum "$tmp/download" | cut -d' ' -f1
}

base="https://github.com/lukad/weft"
declare -A sources=(
    [weft]="$base/archive/refs/tags/v$version.tar.gz"
    [weft-bin]="$base/releases/download/v$version/weft-$version-linux-x86_64.tar.gz"
)

for pkg in weft weft-bin; do
    echo "==> Rendering $pkg $version"
    sha="$(sha256_of "${sources[$pkg]}")"
    mkdir -p "$out/$pkg"
    sed -e "s/@VERSION@/$version/g" -e "s/@SHA256@/$sha/g" "packaging/aur/$pkg/PKGBUILD.in" |
        grep -v '^#:' > "$out/$pkg/PKGBUILD"
    (cd "$out/$pkg" && makepkg --printsrcinfo > .SRCINFO)
done

echo "==> Done"
ls -l "$out"/*/PKGBUILD "$out"/*/.SRCINFO
