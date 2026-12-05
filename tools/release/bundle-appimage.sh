#!/usr/bin/env bash
# Turn a native dove release tarball into an AppImage without rebuilding dove.
set -euo pipefail

if [[ $# != 1 ]]; then
    echo "usage: $0 dove-<version>-linux-<arch>.tar.gz" >&2
    exit 2
fi
archive="$1"
filename="${archive##*/}"
arch="$(uname -m)"
if [[ "$(uname -s)" != Linux || "$filename" != dove-*-linux-"$arch".tar.gz ]]; then
    echo "Pass a dove release tarball for the current Linux architecture ($arch)" >&2
    exit 2
fi

# Pin the builder and embedded runtime independently; appimagetool otherwise
# fetches the current runtime automatically.
case "$arch" in
    x86_64)
        tool_sha=ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0
        runtime_sha=2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d
        ;;
    aarch64)
        tool_sha=f0837e7448a0c1e4e650a93bb3e85802546e60654ef287576f46c71c126a9158
        runtime_sha=00cbdfcf917cc6c0ff6d3347d59e0ca1f7f45a6df1a428a0d6d8a78664d87444
        ;;
    *) echo "Unsupported AppImage architecture: $arch" >&2; exit 2 ;;
esac

name="${filename%.tar.gz}"
out="$(dirname -- "$archive")"
staging="$(mktemp -d "$out/.appimage.XXXXXXXX")"
trap 'rm -rf -- "$staging"' EXIT
appdir="$staging/$name.AppDir"
mkdir -p "$appdir/usr"
# The matching tarball still carries dove.debug; don't ship it twice.
tar -xzf "$archive" -C "$appdir/usr" --strip-components=1 -- "$name/bin/dove" "$name/share"

entry="$appdir/usr/share/applications/dove.desktop"
# An AppImage does not put a plain 'dove' on PATH. Keep %u for desktop
# integrators that replace Exec with the installed AppImage path.
grep -v '^TryExec=' "$entry" >"$staging/dove.desktop"
mv -- "$staging/dove.desktop" "$entry"
ln -s usr/bin/dove "$appdir/AppRun"
ln -s usr/share/applications/dove.desktop "$appdir/dove.desktop"
ln -s usr/share/icons/hicolor/256x256/apps/dove.png "$appdir/dove.png"
ln -s dove.png "$appdir/.DirIcon"

fetch() {
    local url="$1" digest="$2" destination="$3"
    curl --fail --silent --show-error --location --retry 3 --output "$destination" "$url"
    printf '%s  %s\n' "$digest" "$destination" | sha256sum --check
}

builder="$staging/appimagetool.AppImage"
runtime="$staging/runtime"
fetch "https://github.com/AppImage/appimagetool/releases/download/1.9.1/appimagetool-$arch.AppImage" "$tool_sha" "$builder"
fetch "https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-$arch" "$runtime_sha" "$runtime"
chmod +x "$builder"
# bundle-linux.sh already validates the AppStream metadata. Extract-and-run
# avoids requiring FUSE on builders and GitHub Actions runners.
ARCH="$arch" APPIMAGE_EXTRACT_AND_RUN=1 "$builder" --no-appstream --comp zstd --runtime-file "$runtime" \
    "$appdir" "$staging/$name.AppImage"
mv -f -- "$staging/$name.AppImage" "$out/"
echo "Created $out/$name.AppImage"
