#!/usr/bin/env bash
# Build dove.app for Apple Silicon and pack it into target/macos:
#   dove-<version>-arm64.dmg        drag-to-Applications disk image
#   dove-<version>-arm64.zip        the bare app (ditto, keeps the signature)
#   dove-<version>-arm64.dSYM.zip   debug symbols, for symbolicating crash logs
#
# To pack an existing build without rebuilding, pass --binary path/to/dove; its dove.dSYM
# must be beside it (the release workflow signs main's build this way).
#
# Signing:
#   MACOS_SIGNING_IDENTITY set    Developer ID signature with the hardened runtime,
#                                 notarized and stapled; needs APPLE_NOTARY_KEY_PATH
#                                 (.p8), APPLE_NOTARY_KEY_ID and APPLE_NOTARY_ISSUER_ID,
#                                 and the identity's certificate in a keychain.
#   MACOS_SELF_SIGNED_IDENTITY    otherwise: signed with dove's self-signed certificate
#                                 (macos/self-signed-certificate.sh; its SHA-1 or name, in a
#                                 keychain). Not notarized, but every release has the same
#                                 designated requirement, so macOS keeps the permissions
#                                 users gave across updates and reinstalls.
#   neither                       ad-hoc signature; permissions are lost on every update.
# Gatekeeper asks users to approve anything that isn't notarized.
set -euo pipefail

binary=""
case "$#:${1:-}" in
    0:) ;;
    2:--binary) binary="$(realpath "$2")" ;;
    *) echo "usage: $0 [--binary PATH]" >&2; exit 2 ;;
esac

cd "$(dirname "$0")/../.."

if [[ "$(uname -sm)" != "Darwin arm64" ]]; then
    echo "bundle-mac.sh builds on an Apple Silicon Mac" >&2
    exit 1
fi

identity="${MACOS_SIGNING_IDENTITY:-}"
if [[ -n "$identity" ]]; then
    for var in APPLE_NOTARY_KEY_PATH APPLE_NOTARY_KEY_ID APPLE_NOTARY_ISSUER_ID; do
        if [[ -z "${!var:-}" ]]; then
            echo "MACOS_SIGNING_IDENTITY is set but $var is not: a signed dove must be notarized" >&2
            exit 1
        fi
    done
fi
self_signed="${MACOS_SELF_SIGNED_IDENTITY:-}"

pkgid="$(cargo pkgid -p dove)"
version="${pkgid##*[#@]}"
name="dove-$version-arm64"
out="target/macos"
app="$out/dove.app"

if [[ -z "$binary" ]]; then
    echo "Building dove $version"
    # whisper.cpp (CMake) and the Rust code target the same macOS as LSMinimumSystemVersion.
    export MACOSX_DEPLOYMENT_TARGET=11.0
    # Every package, dev-dependencies too: build.rs lists them for Settings > About
    # Dove > Licenses with cargo metadata --offline, and a release build fails without.
    cargo fetch --locked
    source tools/release/with-provenance.sh
    # Packed: rustc runs dsymutil before stripping, leaving target/release/dove.dSYM.
    CARGO_PROFILE_RELEASE_SPLIT_DEBUGINFO=packed with_provenance cargo build --release --locked -p dove
    binary="$PWD/target/release/dove"
fi
dsym="$binary.dSYM"
if [[ ! -d "$dsym" ]]; then
    echo "No dove.dSYM beside $binary; build with CARGO_PROFILE_RELEASE_SPLIT_DEBUGINFO=packed" >&2
    exit 1
fi

# Every library dove loads comes with macOS: one the build machine has from Homebrew or elsewhere
# (libgit2 could be, #342) isn't on users' Macs, and dove wouldn't start there.
foreign="$(otool -L "$binary" | tail -n +2 | awk '{print $1}' | grep -Ev '^(/usr/lib/|/System/Library/)' || true)"
if [[ -n "$foreign" ]]; then
    echo "dove links libraries macOS doesn't ship:" >&2
    echo "$foreign" >&2
    exit 1
fi

echo "Assembling $app"
rm -rf "$out"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$binary" "$app/Contents/MacOS/dove"
sed "s/@VERSION@/$version/g" tools/release/macos/Info.plist >"$app/Contents/Info.plist"
plutil -lint "$app/Contents/Info.plist" >/dev/null

# The app icon, drawn by tools/brand.
cp assets/brand/dove.icns "$app/Contents/Resources/dove.icns"

entitlements="tools/release/macos/dove.entitlements"
if [[ -n "$identity" ]]; then
    echo "Signing with $identity"
    codesign --force --timestamp --options runtime --entitlements "$entitlements" --sign "$identity" "$app"
elif [[ -n "$self_signed" ]]; then
    echo "Signing with the self-signed certificate $self_signed"
    codesign --force --entitlements "$entitlements" --sign "$self_signed" "$app"
    # What macOS keeps permissions against: the certificate, not this build's hash. A
    # self-signed certificate is its own root, which codesign names instead of the leaf.
    requirement="$(codesign -d -r- "$app" 2>&1 | sed -n 's/^designated => //p')"
    echo "Designated requirement: $requirement"
    if [[ ! "$requirement" =~ certificate\ (leaf|root)\ =\ H ]]; then
        echo "The signature's designated requirement doesn't name the certificate" >&2
        exit 1
    fi
else
    echo "Signing ad-hoc (no MACOS_SIGNING_IDENTITY)"
    codesign --force --entitlements "$entitlements" --sign - "$app"
fi
codesign --verify --strict --verbose=2 "$app"

echo "Creating $name.dmg"
staging="$out/dmg"
mkdir -p "$staging"
cp -R "$app" "$staging/"
ln -s /Applications "$staging/Applications"
hdiutil create -volname dove -srcfolder "$staging" -fs HFS+ -format UDZO -ov "$out/$name.dmg" >/dev/null
rm -rf "$staging"

if [[ -n "$identity" ]]; then
    codesign --force --timestamp --sign "$identity" "$out/$name.dmg"
    echo "Notarizing $name.dmg"
    xcrun notarytool submit "$out/$name.dmg" \
        --key "$APPLE_NOTARY_KEY_PATH" --key-id "$APPLE_NOTARY_KEY_ID" --issuer "$APPLE_NOTARY_ISSUER_ID" \
        --wait
    # The ticket covers the app inside the image too, so the zip's copy gets it as well.
    xcrun stapler staple "$out/$name.dmg"
    xcrun stapler staple "$app"
fi

ditto -c -k --keepParent "$app" "$out/$name.zip"
ditto -c -k --keepParent "$dsym" "$out/$name.dSYM.zip"

(cd "$out" && shasum -a 256 "$name.dmg" "$name.zip" "$name.dSYM.zip" >SHA256SUMS)
echo "Done:"
cat "$out/SHA256SUMS"
