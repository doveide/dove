#!/bin/sh
# Install dove on Linux (x86_64 or aarch64) from its latest GitHub release, or upgrade it:
#
#   curl -fsSL https://raw.githubusercontent.com/doveide/dove/main/install.sh | sh
#
# It downloads dove-<version>-linux-<arch>.tar.gz, checks it against the release's SHA256SUMS,
# and installs it under ~/.local without sudo: bin/dove, the desktop entry and the icons.
# Run it again to upgrade.
#
#   ... | DOVE_VERSION=0.1.2 sh     install that version instead of the latest
#   ... | DOVE_PREFIX=/opt/dove sh  install under that directory instead of ~/.local
#   ... | sh -s -- --uninstall      remove what it installed
#
# The whole script is one function called on the last line, so a download cut short runs nothing.

main() {
    set -eu
    repo=doveide/dove
    prefix=${DOVE_PREFIX:-$HOME/.local}

    case ${1:-} in
        '') action=install ;;
        --uninstall) action=uninstall ;;
        *) fail "unknown option $1; the only one is --uninstall" ;;
    esac

    if [ "$action" = uninstall ]; then
        uninstall
        return
    fi

    case $(uname -s) in
        Linux) ;;
        Darwin) fail "this script installs dove on Linux. On a Mac: brew install --cask doveide/tap/dove" ;;
        *) fail "this script installs dove on Linux. Other systems: https://github.com/doveide/dove#install" ;;
    esac
    case $(uname -m) in
        x86_64 | amd64) arch=x86_64 ;;
        aarch64 | arm64) arch=aarch64 ;;
        *) fail "dove is built for x86_64 and aarch64 Linux, not $(uname -m)" ;;
    esac

    if [ -n "${DOVE_VERSION:-}" ]; then
        version=${DOVE_VERSION#v}
    else
        version=$(fetch "https://api.github.com/repos/$repo/releases/latest" - |
            sed -n 's/^ *"tag_name": *"v\{0,1\}\([^"]*\)".*/\1/p' | head -n 1)
        [ -n "$version" ] || fail "couldn't read the latest release from GitHub"
    fi

    name=dove-$version-linux-$arch
    base=https://github.com/$repo/releases/download/v$version
    work=$(mktemp -d)
    trap 'rm -rf "$work"' EXIT INT TERM

    say "Downloading dove $version for $arch"
    fetch "$base/$name.tar.gz" "$work/$name.tar.gz" ||
        fail "no $name.tar.gz in release v$version: https://github.com/$repo/releases/tag/v$version"
    fetch "$base/SHA256SUMS" "$work/SHA256SUMS" || fail "no SHA256SUMS in release v$version"

    expected=$(awk -v file="$name.tar.gz" '$2 == file { print $1 }' "$work/SHA256SUMS")
    [ -n "$expected" ] || fail "SHA256SUMS of release v$version doesn't list $name.tar.gz"
    actual=$(sha256 "$work/$name.tar.gz")
    [ "$actual" = "$expected" ] || fail "$name.tar.gz doesn't match SHA256SUMS: the download is damaged or not dove's"

    tar -xzf "$work/$name.tar.gz" -C "$work"
    from=$work/$name

    mkdir -p "$prefix/bin" "$prefix/share"
    # A new file moved over the old one, so a running dove keeps its copy.
    cp "$from/bin/dove" "$prefix/bin/.dove.new"
    chmod 755 "$prefix/bin/.dove.new"
    mv -f "$prefix/bin/.dove.new" "$prefix/bin/dove"
    cp "$from/bin/dove.debug" "$prefix/bin/dove.debug"
    cp -R "$from/share/." "$prefix/share/"
    # The menu entry starts this dove by its path: ~/.local/bin isn't on every desktop's PATH.
    sed -e "s|^Exec=dove |Exec=$prefix/bin/dove |" -e "s|^TryExec=dove\$|TryExec=$prefix/bin/dove|" \
        "$from/share/applications/dove.desktop" >"$prefix/share/applications/dove.desktop"

    if command -v update-desktop-database >/dev/null 2>&1; then
        update-desktop-database -q "$prefix/share/applications" 2>/dev/null || true
    fi
    if command -v gtk-update-icon-cache >/dev/null 2>&1; then
        gtk-update-icon-cache -q -t "$prefix/share/icons/hicolor" 2>/dev/null || true
    fi

    say "Installed $("$prefix/bin/dove" --version 2>/dev/null || echo "dove $version") in $prefix/bin/dove"
    case :$PATH: in
        *:"$prefix/bin":*) say "Open a folder with: dove ." ;;
        *) say "$prefix/bin is not on your PATH. Add this line to your shell's profile, then open a new terminal:
    export PATH=\"$prefix/bin:\$PATH\"" ;;
    esac
}

uninstall() {
    rm -f "$prefix/bin/dove" "$prefix/bin/dove.debug" \
        "$prefix/share/applications/dove.desktop" \
        "$prefix/share/metainfo/io.github.doveide.dove.metainfo.xml"
    rm -f "$prefix"/share/icons/hicolor/*/apps/dove.png
    rm -rf "$prefix/share/licenses/dove"
    # A sign-in dove didn't see to its end leaves its link handler (dove-url-<scheme>.desktop)
    # and the default it made.
    apps=${XDG_DATA_HOME:-$HOME/.local/share}/applications
    rm -f "$apps"/dove-url-*.desktop
    for list in "${XDG_CONFIG_HOME:-$HOME/.config}/mimeapps.list" "$apps/mimeapps.list"; do
        [ -f "$list" ] || continue
        sed -e 's/dove-url-[^;=]*\.desktop;\{0,1\}//g' -e '/^x-scheme-handler\/[^=]*=$/d' "$list" >"$list.dove-new" &&
            cat "$list.dove-new" >"$list"
        rm -f "$list.dove-new"
    done
    if command -v update-desktop-database >/dev/null 2>&1; then
        update-desktop-database -q "$prefix/share/applications" 2>/dev/null || true
    fi
    say "Removed dove from $prefix. Its settings and data stay in ~/.config/dove and ~/.local/share/dove."
}

# fetch URL FILE: download URL to FILE ('-' for stdout) with curl or wget; fails on HTTP errors.
fetch() {
    if command -v curl >/dev/null 2>&1; then
        curl -fsSL --retry 3 -o "$2" "$1"
    elif command -v wget >/dev/null 2>&1; then
        wget -q -O "$2" "$1"
    else
        fail "this needs curl or wget"
    fi
}

sha256() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | cut -d ' ' -f 1
    else
        shasum -a 256 "$1" | cut -d ' ' -f 1
    fi
}

say() {
    printf 'dove: %s\n' "$1"
}

fail() {
    printf 'dove: %s\n' "$1" >&2
    exit 1
}

main "$@"
