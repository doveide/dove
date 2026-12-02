#!/usr/bin/env bash
# Cargo's runner on macOS (see .cargo/config.toml). `cargo run -p dove`
# starts dove from a dev app bundle, target/<profile>/dove-dev.app, because
# macOS only gives an app in a bundle system notifications and the
# microphone. The bundle is "dove dev" (io.github.doveide.dove.dev), so its
# notification permission is separate from an installed dove.app's.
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
# Ad-hoc, sealing the Info.plist in: unsigned, the system refuses the
# bundle notifications (UNErrorDomain error 1).
codesign --force --sign - "$app" 2>/dev/null
exec "$app/Contents/MacOS/dove" "$@"
