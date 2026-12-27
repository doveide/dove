#!/usr/bin/env bash
# What a release says about its signatures, written to stdout. The release workflow runs it with
# the states macos/signed-state.sh and windows/signed-state.ps1 read from the finished packages:
#   release-notes.sh notes    0.2.0 unsigned signed   the release's notes, around the list of
#                                                     changes read from stdin
#   release-notes.sh summary  0.2.0 unsigned signed   the run's summary; nothing if all are signed
#   release-notes.sh warnings 0.2.0 unsigned signed   the run's warnings; nothing if all are signed
# The states are macOS, then Windows; the Linux packages are never signed, and Linux doesn't warn.
#
# The notes are a line naming what is unsigned, if anything is; the changes; how to open what is
# unsigned; how to check a download. The changes come early because dove shows the notes too
# (Updates, What's new), to people who have it installed. It knows headings, bullets, bold, `code` and
# links: a paragraph stays on one line, and a command is `code`, not a fenced block.
set -euo pipefail

usage() {
    echo "usage: $0 notes|summary|warnings VERSION signed|unsigned signed|unsigned" >&2
    exit 2
}

[[ $# == 4 && -n "$2" ]] || usage
what="$1" version="$2" macos="$3" windows="$4"
# A state nobody read must stop the release, not pass for a signature.
for state in "$macos" "$windows"; do
    [[ "$state" == signed || "$state" == unsigned ]] || usage
done
repository="${GITHUB_REPOSITORY:-doveide/dove}"

top_line() {
    local systems
    case "$macos $windows" in
        'unsigned unsigned') systems='macOS and Windows' ;;
        'unsigned signed') systems='macOS' ;;
        'signed unsigned') systems='Windows' ;;
        *) return 0 ;;
    esac
    printf 'The %s downloads are unsigned: the steps to open them are below the changes.\n\n' "$systems"
}

macos_notes() {
    cat <<'EOF'
## Opening dove on macOS

The macOS downloads are unsigned: they have no Apple Developer ID signature and Apple hasn't notarized them. The first time you open dove, macOS says it can't check it for malware and doesn't open it. To open it:

1. Drag **dove** to Applications and open it. Close the warning, but don't choose **Move to Trash**.
2. Open **System Settings › Privacy & Security**, scroll down to **Security** and click **Open Anyway** next to the message about dove. The button is there for about an hour after you tried to open dove. On macOS 11 and 12 it is in **System Preferences › Security & Privacy › General**.
3. Confirm that you want to open it. macOS may ask for your login password.

EOF
    # A pre-release has no cask (the workflow's homebrew job).
    if [[ "$version" != *-* ]]; then
        cat <<'EOF'
Installed with `brew install --cask doveide/tap/dove`, dove opens without these steps: the cask clears the mark that makes macOS ask.

EOF
    fi
}

windows_notes() {
    cat <<'EOF'
## Opening dove on Windows

The Windows downloads are unsigned. When you run the setup, Windows says **Windows protected your PC** and doesn't start it. To run it:

1. In that message, click **More info**, then **Run anyway**.
2. Windows then asks whether to allow an app from an unknown publisher to make changes. Click **Yes**.

If you use `dove.exe` from the zip instead, only the first step applies.

On Windows 11 with **Smart App Control** on, Windows can block dove without offering **Run anyway**. It has no way to allow just this app.

EOF
}

check_notes() {
    cat <<EOF
## Checking a download

To check that a file came from dove's own release run, use the [GitHub CLI](https://cli.github.com) 2.68 or newer, signed in with \`gh auth login\`. Put your file's name in place of the \`.dmg\`:

\`gh attestation verify dove-$version-arm64.dmg --repo $repository --signer-workflow $repository/.github/workflows/release.yml --source-ref refs/tags/v$version\`

It fails if the file was changed or came from anywhere else.

EOF
}

case "$what" in
    notes)
        changes="$(cat)"
        if [[ -z "${changes//[[:space:]]/}" ]]; then
            echo "No list of changes on stdin" >&2
            exit 1
        fi
        top_line
        printf '%s\n\n' "$changes"
        if [[ "$macos" == unsigned ]]; then macos_notes; fi
        if [[ "$windows" == unsigned ]]; then windows_notes; fi
        check_notes
        ;;
    summary)
        if [[ "$macos" == signed && "$windows" == signed ]]; then exit 0; fi
        echo "## dove $version was published with unsigned packages"
        echo
        if [[ "$macos" == unsigned ]]; then
            echo "- **macOS: unsigned.** The app and the disk image have no Developer ID signature with Apple's notarization, so macOS blocks dove until the user allows it. To sign them, set the \`MACOS_CERTIFICATE\` and \`APPLE_NOTARY_*\` secrets."
        fi
        if [[ "$windows" == unsigned ]]; then
            echo "- **Windows: unsigned.** The setup and \`dove.exe\` have no valid signature, so Windows warns whoever runs them, or blocks them where Smart App Control is on. To sign them, set the \`AZURE_*\` secrets."
        fi
        echo
        echo "The release notes say how to open them. The secrets are described in \`tools/release/README.md\`."
        ;;
    warnings)
        if [[ "$macos" == unsigned ]]; then
            echo "::warning title=macOS packages are unsigned::dove $version was published without a Developer ID signature and notarization: macOS blocks it until the user allows it. See Secrets in tools/release/README.md."
        fi
        if [[ "$windows" == unsigned ]]; then
            echo "::warning title=Windows packages are unsigned::dove $version was published without a valid Windows signature: Windows warns whoever runs it, or blocks it where Smart App Control is on. See Secrets in tools/release/README.md."
        fi
        ;;
    *) usage ;;
esac
