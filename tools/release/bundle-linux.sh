#!/usr/bin/env bash
# Build a native Linux release tarball, or package an existing unstripped ELF.
set -euo pipefail

arch="$(uname -m)"
if [[ "$(uname -s)" != Linux || ( "$arch" != x86_64 && "$arch" != aarch64 ) ]]; then
    echo "bundle-linux.sh builds on x86_64 or aarch64 Linux" >&2
    exit 1
fi

binary=""
case "$#:${1:-}" in
    0:) ;;
    2:--binary) binary="$(realpath -e -- "$2")" ;;
    *) echo "usage: $0 [--binary PATH]" >&2; exit 2 ;;
esac

cd "$(dirname "$0")/../.."
pkgid="$(cargo pkgid --locked -p dove)"
version="${pkgid##*[#@]}"
name="dove-$version-linux-$arch"

if [[ -z "$binary" ]]; then
    target="${CARGO_TARGET_DIR:-target}"
    triple="$arch-unknown-linux-gnu"
    # Keep the line tables in the ELF until objcopy extracts them.
    GGML_NATIVE=OFF CARGO_PROFILE_RELEASE_STRIP=none CARGO_PROFILE_RELEASE_SPLIT_DEBUGINFO=off \
        cargo build --release --locked -p dove --target-dir "$target" --target "$triple"
    binary="$target/$triple/release/dove"
fi
if ! readelf -SW "$binary" | grep -F ' .debug_line ' >/dev/null; then
    echo "No .debug_line section in $binary; build with CARGO_PROFILE_RELEASE_STRIP=none" >&2
    exit 1
fi

out="target/linux"
mkdir -p "$out"
staging="$(mktemp -d "$out/.bundle.XXXXXXXX")"
trap 'rm -rf -- "$staging"' EXIT
bundle="$staging/$name"
install -Dm755 "$binary" "$bundle/bin/dove"
(
    cd "$bundle/bin"
    objcopy --only-keep-debug dove dove.debug
    objcopy --strip-unneeded --add-gnu-debuglink=dove.debug dove
)

metadata="tools/release/linux"
install -Dm644 "$metadata/dove.desktop" "$bundle/share/applications/dove.desktop"
install -Dm644 "$metadata/io.github.doveide.dove.metainfo.xml" "$bundle/share/metainfo/io.github.doveide.dove.metainfo.xml"
install -Dm644 LICENSE "$bundle/share/licenses/dove/LICENSE"
desktop-file-validate "$bundle/share/applications/dove.desktop"
appstreamcli validate --no-net "$bundle/share/metainfo/io.github.doveide.dove.metainfo.xml"

# Match the reference: the cream Dove mark on a flat graphite background.
icon="assets/brand/dove-mark-cream.png"
for size in 16 32 48 64 128 256; do
    dir="$bundle/share/icons/hicolor/${size}x${size}/apps"
    mkdir -p "$dir"
    mark_size=$((size * 4 / 5))
    convert "$icon" -channel RGB -fill '#f5efe5' -colorize 100 +channel \
        -filter Triangle -resize "${mark_size}x${mark_size}" -background '#15181d' -gravity center \
        -extent "${size}x${size}" -alpha remove -alpha off "$dir/dove.png"
done

tar -czf "$staging/$name.tar.gz" -C "$staging" "$name"
mv -f -- "$staging/$name.tar.gz" "$out/"
echo "Created $out/$name.tar.gz"
