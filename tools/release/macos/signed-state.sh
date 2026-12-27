#!/usr/bin/env bash
# Print "signed" if the .dmg and the .zip's app that bundle-mac.sh left in target/macos (or the
# folder given) both have a Developer ID signature and Apple's notarization, else "unsigned": an
# ad-hoc or self-signed dove is unsigned to Gatekeeper. It asks codesign, not spctl, which accepts
# everything on a machine whose Gatekeeper is off.
set -euo pipefail

dir="${1:-"$(dirname "$0")/../../../target/macos"}"
# Issued by Apple to a Developer ID Application certificate, and notarized.
requirement='=anchor apple generic and certificate 1[field.1.2.840.113635.100.6.2.6] exists and certificate leaf[field.1.2.840.113635.100.6.1.13] exists and notarized'

dmg=("$dir"/dove-*-arm64.dmg)
zip=("$dir"/dove-*-arm64.zip)
for file in "${dmg[@]}" "${zip[@]}"; do
    if [[ ! -f "$file" ]]; then
        echo "No $file" >&2
        exit 1
    fi
done

unpacked="$(mktemp -d)"
trap 'rm -rf "$unpacked"' EXIT
ditto -x -k "${zip[0]}" "$unpacked"
if [[ ! -d "$unpacked/dove.app" ]]; then
    echo "No dove.app in ${zip[0]}" >&2
    exit 1
fi

state=signed
for item in "${dmg[0]}" "$unpacked/dove.app"; do
    if codesign --verify --strict -R "$requirement" "$item" >&2; then
        echo "$(basename "$item"): signed and notarized" >&2
    else
        echo "$(basename "$item"): not signed with a Developer ID and notarized" >&2
        state=unsigned
    fi
done
echo "$state"
