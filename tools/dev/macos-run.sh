#!/usr/bin/env bash
# Cargo's runner on macOS (see .cargo/config.toml). `cargo run -p dove`
# starts dove from a dev app bundle, target/<profile>/dove-dev.app, because
# macOS only gives an app in a bundle system notifications and the
# microphone. The bundle is "dove dev" (io.github.doveide.dove.dev), so its
# notification permission is separate from an installed dove.app's.
# It is signed with a certificate of this Mac's own, made on the first run in
# ~/Library/Keychains/dove-dev-signing.keychain-db, so the permissions given
# to it (microphone, Full Disk Access, ...) survive rebuilds; an ad-hoc
# signature is a new app to macOS on every build.
# Every other binary (tests, other crates' tools) runs as it is.
set -euo pipefail

exe="$1"
shift
if [[ "$(basename "$exe")" != dove ]]; then
    exec "$exe" "$@"
fi

root="$(cd "$(dirname "$0")/../.." && pwd)"
app="$(cd "$(dirname "$exe")" && pwd)/dove-dev.app"
plist="$app/Contents/Info.plist"

mkdir -p "$app/Contents/MacOS"
if [[ ! -f "$plist" || "$root/tools/release/macos/Info.plist" -nt "$plist" ]]; then
    sed 's/@VERSION@/0.0.0/g' "$root/tools/release/macos/Info.plist" >"$plist"
    plutil -replace CFBundleIdentifier -string io.github.doveide.dove.dev "$plist"
    plutil -replace CFBundleName -string "dove dev" "$plist"
    plutil -replace CFBundleDisplayName -string "dove dev" "$plist"
fi
# A copy-on-write clone: instant, and the build's own file stays untouched.
cp -c "$exe" "$app/Contents/MacOS/dove" 2>/dev/null || cp "$exe" "$app/Contents/MacOS/dove"
# The dev signing identity: a self-signed certificate in a keychain of its
# own (not in the search list, so nothing else sees it). Its password only
# guards this throwaway key.
keychain="$HOME/Library/Keychains/dove-dev-signing.keychain-db"
keychain_password=dove-dev
dev_identity() {
    security find-identity -p codesigning "$keychain" 2>/dev/null | awk '/"dove dev self-signed"/ { print $2; exit }'
}
make_dev_identity() {
    local work
    work="$(mktemp -d)"
    printf '%s\n' '[req]' 'distinguished_name = dn' 'x509_extensions = ext' 'prompt = no' \
        '[dn]' 'CN = dove dev self-signed' \
        '[ext]' 'basicConstraints = critical,CA:false' 'keyUsage = critical,digitalSignature' \
        'extendedKeyUsage = critical,codeSigning' >"$work/cert.cnf"
    # The system's LibreSSL writes a .p12 that `security import` reads.
    /usr/bin/openssl req -x509 -newkey rsa:2048 -nodes -days 7300 -config "$work/cert.cnf" \
        -keyout "$work/key.pem" -out "$work/cert.pem" 2>/dev/null &&
        /usr/bin/openssl pkcs12 -export -name "dove dev self-signed" -inkey "$work/key.pem" \
            -in "$work/cert.pem" -passout pass:dove-dev -out "$work/id.p12" &&
        { [[ -f "$keychain" ]] || security create-keychain -p "$keychain_password" "$keychain"; } &&
        security unlock-keychain -p "$keychain_password" "$keychain" &&
        security import "$work/id.p12" -k "$keychain" -P dove-dev -T /usr/bin/codesign >/dev/null &&
        security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "$keychain_password" "$keychain" >/dev/null
    local status=$?
    rm -rf "$work"
    return "$status"
}
identity="$(dev_identity)"
if [[ -z "$identity" ]]; then
    echo "macos-run.sh: making dove dev's signing certificate (once) in $keychain" >&2
    make_dev_identity || echo "macos-run.sh: couldn't make it; signing ad-hoc" >&2
    identity="$(dev_identity)"
fi
# Sealing the Info.plist in: unsigned, the system refuses the bundle
# notifications (UNErrorDomain error 1).
if [[ -z "$identity" ]] ||
    ! { security unlock-keychain -p "$keychain_password" "$keychain" &&
        codesign --force --keychain "$keychain" --sign "$identity" "$app"; } 2>/dev/null; then
    codesign --force --sign - "$app" 2>/dev/null
fi
exec "$app/Contents/MacOS/dove" "$@"
