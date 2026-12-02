#!/usr/bin/env bash
# Builds Weft.app and a DMG for Apple silicon.
#
#   packaging/macos/package.sh [OUT_DIR]     (default: target/dist)
#
# Signing, in order of preference:
#   MACOS_CERT_P12 + MACOS_CERT_PASSWORD   base64 .p12 with a Developer ID
#       Application certificate, imported into a throwaway keychain (CI).
#   MACOS_SIGNING_IDENTITY                 an identity already in your keychain.
#   neither                                ad-hoc signature, for local tests.
#
# Notarization runs when APPLE_API_KEY_ID and APPLE_API_ISSUER are set, plus
# the App Store Connect key as APPLE_API_KEY (base64 .p8) or APPLE_API_KEY_PATH.
# It needs a Developer ID signature.
set -euo pipefail

cd "$(dirname "$0")/../.."
out="${1:-target/dist}"
export MACOSX_DEPLOYMENT_TARGET="${MACOSX_DEPLOYMENT_TARGET:-11.0}"

pkgid="$(cargo pkgid -p weft)"
version="${pkgid##*[#@]}"
# Bundle versions must be plain numbers, so 0.2.0-rc.1 becomes 0.2.0 there.
bundle_version="${version%%[-+]*}"
app="$out/Weft.app"
dmg="$out/Weft-$version-macos-arm64.dmg"

tmp="$(mktemp -d)"
keychain=""
cleanup() {
    if [[ -n "$keychain" ]]; then
        security delete-keychain "$keychain" || true
    fi
    rm -rf "$tmp"
}
trap cleanup EXIT

echo "==> Building Weft $version"
cargo build --release --locked -p weft
cargo xtask icons "$tmp/icon"

echo "==> Assembling $app"
rm -rf "$app" "$dmg"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp target/release/weft "$app/Contents/MacOS/weft"
cp "$tmp/icon/weft.icns" "$app/Contents/Resources/weft.icns"
sed "s/@VERSION@/$bundle_version/g" packaging/macos/Info.plist > "$app/Contents/Info.plist"
plutil -lint "$app/Contents/Info.plist" > /dev/null

identity="${MACOS_SIGNING_IDENTITY:-}"
if [[ -n "${MACOS_CERT_P12:-}" ]]; then
    echo "==> Importing the signing certificate"
    keychain="$tmp/signing.keychain-db"
    keychain_password="$(uuidgen)"
    security create-keychain -p "$keychain_password" "$keychain"
    security set-keychain-settings -lut 3600 "$keychain"
    security unlock-keychain -p "$keychain_password" "$keychain"
    echo "$MACOS_CERT_P12" | base64 --decode > "$tmp/cert.p12"
    security import "$tmp/cert.p12" -k "$keychain" -P "${MACOS_CERT_PASSWORD:-}" -T /usr/bin/codesign
    # Developer ID certificates chain to the G2 intermediate, which a fresh
    # macOS lacks until Xcode adds it. Without it codesign cannot build the chain.
    security import packaging/macos/DeveloperIDG2CA.cer -k "$keychain"
    security set-key-partition-list -S apple-tool:,apple: -s -k "$keychain_password" "$keychain" > /dev/null
    # codesign only looks in keychains on the search list.
    security list-keychains -d user -s "$keychain" $(security list-keychains -d user | tr -d '"')
    identity="$(security find-identity -v -p codesigning "$keychain" |
        awk -F'"' '/Developer ID Application/ { print $2; exit }')"
    if [[ -z "$identity" ]]; then
        echo "no Developer ID Application identity in MACOS_CERT_P12" >&2
        exit 1
    fi
fi

if [[ -n "$identity" ]]; then
    echo "==> Signing with $identity"
    codesign --force --timestamp --options runtime --sign "$identity" "$app"
else
    echo "==> Signing ad-hoc (no identity given)"
    codesign --force --options runtime --sign - "$app"
fi
codesign --verify --strict --verbose=2 "$app"

echo "==> Building $dmg"
stage="$tmp/dmg"
mkdir -p "$stage"
cp -R "$app" "$stage/"
ln -s /Applications "$stage/Applications"
hdiutil create -volname "Weft" -srcfolder "$stage" -fs HFS+ -format ULFO -ov "$dmg" > /dev/null
if [[ -n "$identity" ]]; then
    codesign --force --timestamp --sign "$identity" "$dmg"
fi

if [[ -n "${APPLE_API_KEY_ID:-}" && -n "${APPLE_API_ISSUER:-}" ]]; then
    if [[ -z "$identity" ]]; then
        echo "notarization needs a Developer ID signature" >&2
        exit 1
    fi
    key="${APPLE_API_KEY_PATH:-}"
    if [[ -z "$key" ]]; then
        key="$tmp/AuthKey_$APPLE_API_KEY_ID.p8"
        echo "${APPLE_API_KEY:?set APPLE_API_KEY or APPLE_API_KEY_PATH}" | base64 --decode > "$key"
    fi
    echo "==> Notarizing (this takes a few minutes)"
    result="$(xcrun notarytool submit "$dmg" --key "$key" --key-id "$APPLE_API_KEY_ID" \
        --issuer "$APPLE_API_ISSUER" --wait --timeout 30m --output-format json)"
    echo "$result"
    status="$(plutil -extract status raw -o - - <<< "$result")"
    if [[ "$status" != "Accepted" ]]; then
        submission="$(plutil -extract id raw -o - - <<< "$result")"
        xcrun notarytool log "$submission" --key "$key" --key-id "$APPLE_API_KEY_ID" \
            --issuer "$APPLE_API_ISSUER" || true
        echo "notarization ended with status $status" >&2
        exit 1
    fi
    xcrun stapler staple "$dmg"
    xcrun stapler validate "$dmg"
    spctl --assess --type open --context context:primary-signature --verbose=2 "$dmg"
else
    echo "==> Skipping notarization (no App Store Connect key)"
fi

echo "==> Done: $dmg"
