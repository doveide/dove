#!/usr/bin/env bash
# Check what release-notes.sh writes for every signed and unsigned combination.
set -euo pipefail

cd "$(dirname "$0")"
unset GITHUB_REPOSITORY

fail() {
    echo "FAILED: $1" >&2
    exit 1
}

# expect yes|no TEXT PATTERN WHAT: whether TEXT has PATTERN, a fixed string.
expect() {
    local found=no
    if [[ "$2" == *"$3"* ]]; then found=yes; fi
    [[ "$found" == "$1" ]] || fail "$4: expected '$3': $1, found: $found"
}

# order TEXT WHAT PATTERN...: whether TEXT has the patterns, each after the one before.
order() {
    local rest="$1" what="$2" pattern
    shift 2
    for pattern in "$@"; do
        [[ "$rest" == *"$pattern"* ]] || fail "$what: '$pattern' is missing or out of order"
        rest="${rest#*"$pattern"}"
    done
}

# What GitHub generates holds other people's titles: nothing in it may be expanded.
changes="## What's Changed
* A title with \$(id), \`id\` and %s by @someone

**Full Changelog**: https://github.com/doveide/dove/compare/v1.2.2...v1.2.3"

verify='gh attestation verify dove-1.2.3-arm64.dmg --repo doveide/dove --signer-workflow doveide/dove/.github/workflows/release.yml --source-ref refs/tags/v1.2.3'

for macos in signed unsigned; do
    for windows in signed unsigned; do
        on="macOS $macos, Windows $windows"
        mac=no win=no
        if [[ "$macos" == unsigned ]]; then mac=yes; fi
        if [[ "$windows" == unsigned ]]; then win=yes; fi

        # The top line, then the changes, then the sections.
        parts=()
        case "$mac$win" in
            yesyes) parts+=('The macOS and Windows downloads are unsigned:') ;;
            yesno) parts+=('The macOS downloads are unsigned:') ;;
            noyes) parts+=('The Windows downloads are unsigned:') ;;
        esac
        parts+=("$changes")
        if [[ "$mac" == yes ]]; then parts+=('## Opening dove on macOS'); fi
        if [[ "$win" == yes ]]; then parts+=('## Opening dove on Windows'); fi
        parts+=('## Checking a download')

        notes="$(./release-notes.sh notes 1.2.3 "$macos" "$windows" <<<"$changes")"
        order "$notes" "$on, notes" "${parts[@]}"
        [[ "$notes" == "${parts[0]}"* ]] || fail "$on: the notes don't start with '${parts[0]}'"
        expect "$win" "$notes" '**Smart App Control**' "$on, notes"
        expect "$mac" "$notes" '## Opening dove on macOS' "$on, notes"
        expect "$mac" "$notes" '**Open Anyway**' "$on, notes"
        expect "$mac" "$notes" 'brew install --cask doveide/tap/dove' "$on, notes"
        expect "$win" "$notes" '## Opening dove on Windows' "$on, notes"
        expect "$win" "$notes" '**Run anyway**' "$on, notes"
        expect yes "$notes" "$verify" "$on, notes"
        if [[ "$mac$win" == nono ]]; then expect no "$notes" unsigned "$on, notes"; fi

        summary="$(./release-notes.sh summary 1.2.3 "$macos" "$windows")"
        expect "$mac" "$summary" '**macOS: unsigned.**' "$on, summary"
        expect "$win" "$summary" '**Windows: unsigned.**' "$on, summary"

        warnings="$(./release-notes.sh warnings 1.2.3 "$macos" "$windows")"
        expect "$mac" "$warnings" '::warning title=macOS packages are unsigned::' "$on, warnings"
        expect "$win" "$warnings" '::warning title=Windows packages are unsigned::' "$on, warnings"
        if [[ "$mac$win" == nono && -n "$summary$warnings" ]]; then
            fail "$on: a signed release has nothing to warn about"
        fi
        echo "ok: $on"
    done
done

notes="$(./release-notes.sh notes 1.2.3-beta.1 unsigned unsigned <<<"$changes")"
expect yes "$notes" '## Opening dove on macOS' 'pre-release'
expect no "$notes" 'brew install' 'pre-release'
echo 'ok: a pre-release does not send anyone to brew'

for states in "'' signed" "signed ''" 'signed true'; do
    eval "set -- $states"
    if ./release-notes.sh notes 1.2.3 "$@" <<<"$changes" >/dev/null 2>&1; then
        fail "accepted the states $states"
    fi
done
echo 'ok: an unknown state fails'

for nothing in '' $' \n\n'; do
    if ./release-notes.sh notes 1.2.3 signed signed <<<"$nothing" >/dev/null 2>&1; then
        fail 'accepted an empty list of changes'
    fi
done
echo 'ok: an empty list of changes fails'
