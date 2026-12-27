# Release: dove for macOS, Linux and Windows

## macOS

```sh
tools/release/bundle-mac.sh        # target/macos: dove.app, .dmg, .zip, .dSYM.zip, SHA256SUMS
```

`bundle-mac.sh` builds the release binary, wraps it in `dove.app` (`macos/Info.plist`,
`macos/dove.entitlements`, the icon `assets/brand/dove.icns`), signs it and
packs the downloads. With `MACOS_SIGNING_IDENTITY` the app is signed with the hardened runtime,
notarized and stapled (see the script's header for the variables). Without it,
`MACOS_SELF_SIGNED_IDENTITY` signs it with dove's self-signed certificate: still unnotarized, but
every release then has the same designated requirement, so macOS keeps the permissions users gave
dove (Microphone, Full Disk Access, Accessibility, ...) across updates and reinstalls. An ad-hoc
signature, the fallback, is a new app to macOS on every release. Make the certificate once with
`macos/self-signed-certificate.sh` and keep it: a new one means everyone grants the permissions
again.
To pack an existing build without rebuilding, pass `--binary path/to/dove`; its `dove.dSYM` must be
beside it (`CARGO_PROFILE_RELEASE_SPLIT_DEBUGINFO=packed`).

## Linux

On x86-64 or ARM64 Linux, use the current stable Rust toolchain and install the dependencies
listed in the Linux job in [release.yml](../../.github/workflows/release.yml), then run:

```sh
tools/release/bundle-linux.sh
```

The native `dove-<version>-linux-<arch>.tar.gz` in `target/linux` contains `bin/dove`,
`bin/dove.debug`, and the files for desktop integration. To repackage an existing build
without rebuilding, pass `--binary /path/to/dove`; the ELF must still have its debug line tables
(`CARGO_PROFILE_RELEASE_STRIP=none`).

To make the single-file AppImage from that tarball without rebuilding dove:

```sh
tools/release/bundle-appimage.sh target/linux/dove-0.1.0-linux-x86_64.tar.gz  # use your tarball's filename
```

The script downloads and verifies the AppImage builder and runtime, then writes
`dove-<version>-linux-<arch>.AppImage` next to the tarball. The tarball remains the source of the
matching `dove.debug` symbols. Users install the tarball with `install.sh` at the repository root
(see [Install on Linux](../../README.md#install-on-linux)), which reads its name and layout:
`bin/dove`, `bin/dove.debug` and `share/`. A change to either needs a change to the script.

## Windows

On x64 Windows, with the MSVC toolchain the build needs anyway and
[Inno Setup](https://jrsoftware.org/isinfo.php) 6.3 or newer (`winget install JRSoftware.InnoSetup`):

```powershell
tools\release\bundle-windows.ps1   # target\windows: the setup, .zip, .pdb.zip, SHA256SUMS
```

`bundle-windows.ps1` builds the release binary and compiles `windows/dove.iss` into
`dove-<version>-x64-setup.exe`; `dove-<version>-x64.zip` is `dove.exe` alone and
`dove-<version>-x64.pdb.zip` its `dove.pdb`. To repackage an existing build without rebuilding,
pass `-Binary path\to\dove.exe`. What the setup does and why it installs for all users is at the
top of `dove.iss`; its `AppId` is what lets a newer setup upgrade an older install, so it never
changes.

`windows\smoke-test.ps1` checks those files for real: `dove.exe` imports no C or C++ runtime DLL,
the zipped `dove.exe` and `dove.pdb` give a crash log with source lines, the setup installs,
upgrades over a running dove, follows its PATH and desktop tasks and uninstalls with nothing left,
and `dove --version` typed in a terminal prints there. It installs into `C:\Program Files\dove`
and removes it again, so it wants an elevated prompt and refuses to run on a machine where dove
is installed. The release workflow runs it before it uploads anything.

Without `WINDOWS_SIGNING_DLIB` nothing is signed, and SmartScreen warns whoever runs the setup.
With it, `dove.exe`, the uninstaller and the setup are signed with
[Azure Trusted Signing](https://learn.microsoft.com/azure/artifact-signing/) (now called
Artifact Signing); the script's header has the variables. `windows\signing-client.ps1` fetches
what they point at: Microsoft's signing client, a pinned version checked against its SHA-256, and
the `metadata.json`. To set it up for releases:

1. In Azure, create an Artifact Signing account, validate the identity that will show as the
   publisher, and create a Public Trust certificate profile.
2. Register an app in Microsoft Entra ID, create a client secret for it, and give it the
   **Artifact Signing Certificate Profile Signer** role on the certificate profile.
3. Add the six `AZURE_*` secrets below. The next tag's Windows signing job then fetches the
   signing client, signs, and fails if signing fails. Only that job sees the secrets, and only
   its two steps that sign; it builds nothing.

## Cutting a release

1. Set `version` in the workspace `Cargo.toml` and run `cargo check`, so `Cargo.lock` carries the
   new version too (every build here uses `--locked`). Commit both and merge them into main.
2. Tag that commit of main: `git tag v0.2.0 <commit> && git push origin v0.2.0`.

Every push to main runs the [release workflow](../../.github/workflows/release.yml): it builds on
macOS (Apple Silicon), Ubuntu 22.04 (x86-64), Ubuntu 24.04 (ARM64) and Windows Server 2022 (x64),
smoke-tests the unsigned Windows setup, and keeps what a tag needs as artifacts for 90 days. A tag
builds nothing: it checks itself against the workspace version, waits for main's run of its commit
(which may still be going), signs the macOS app and the Windows exe, uninstaller and setup made
from that run's builds, smoke-tests the signed setup, and publishes all packages and their
checksums in one GitHub Release: the macOS `.dmg`, `.zip` and `.dSYM.zip`, the Linux tarballs and
AppImages as main built them, and the Windows setup, `.zip` and `.pdb.zip`.

Without the signing secrets a tag still publishes, unsigned. The run then ends with a warning and a
summary for each unsigned system, and the release's notes open with a line naming those systems and
give, below GitHub's list of changes, what each will say and the steps to open dove.
`macos/signed-state.sh` and `windows/signed-state.ps1` read this from the finished packages, so once
they are signed all of it goes away by itself. The text is in `release-notes.sh`;
`release-notes-test.sh` checks it, and this prints it:

```sh
echo 'The changes' | tools/release/release-notes.sh notes 0.2.0 unsigned signed   # macOS, then Windows
```

Homebrew follows on its own. [doveide/homebrew-tap](https://github.com/doveide/homebrew-tap) keeps
`Casks/dove.rb`: every ten minutes its `update-cask.yml` workflow writes the latest stable
release's version and the checksum of its `.dmg` there. A stable tag's run waits for that as its
last job, after the release is out, and fails when the tap has not caught up in an hour; the error
says how to start the tap's workflow, and re-running the failed job checks again. A tag with a `-`
(`v0.2.0-beta.1`) is a pre-release and leaves the cask alone.

Main builds one push at a time and only the newest push waits: a push replaced by a newer one
while waiting is cancelled, not built. Tag the newest commit of main; to release an older,
replaced commit, first build it with `gh run rerun <run-id>`, and the tag's run waits for that.

A tag on a commit main's workflow never built, or whose artifacts have expired, fails with that
error; tag a commit of main that has a Release run. When main's run of the commit failed, re-run
its failed jobs, then the tag's run.

**Nothing is published unless every job passes**, the Windows smoke test included: a release
without its Windows files is not wanted. That test starts the built dove and talks to it (its
`--version`, the automation pipe, the crash log), so a change to those can pass CI and still break
it. Main's run smoke-tests every commit, and a tag publishes only a commit whose run passed: such a
change fails on main, where the next commit fixes it, not at a tag.

Pull requests that change the packaging (`release.yml`, `tools/release`, `.cargo/config.toml`,
`crates/dove/build.rs`) build and smoke-test the x86-64 packages on Ubuntu 22.04 and the Windows
packages on Windows Server 2022. The packages are workflow artifacts only (`release-linux-x86_64`,
`release-windows`), there to download and try; pull requests do not publish releases and are
never signed.

## Checking a download

The tag's run makes a [GitHub artifact attestation](https://docs.github.com/en/actions/concepts/security/artifact-attestations)
for every file of the release, `SHA256SUMS` included. With the [GitHub CLI](https://cli.github.com)
2.68 or newer, signed in, anyone can check that a file came from that run:

```sh
gh attestation verify dove-0.2.0-arm64.dmg --repo doveide/dove \
  --signer-workflow doveide/dove/.github/workflows/release.yml --source-ref refs/tags/v0.2.0
```

It fails for a file that was changed, came from elsewhere, or belongs to another version. It says
where a file came from; macOS and Windows don't look at it, so it doesn't replace signing. Releases
up to 0.1.7 have no attestations.

## Secrets

| Secret | What |
|---|---|
| `MACOS_CERTIFICATE` | Base64 of the Developer ID Application certificate exported as `.p12`. Unset: self-signed, else ad-hoc signature. |
| `MACOS_CERTIFICATE_PASSWORD` | The `.p12`'s password. |
| `MACOS_SELF_SIGNED_CERTIFICATE` | Base64 of the `.p12` from `macos/self-signed-certificate.sh`, used when `MACOS_CERTIFICATE` is unset. Unset: ad-hoc signature. |
| `MACOS_SELF_SIGNED_CERTIFICATE_PASSWORD` | That `.p12`'s password. |
| `APPLE_NOTARY_KEY` | Base64 of an App Store Connect API key (`.p8`) for `notarytool`. |
| `APPLE_NOTARY_KEY_ID` | That key's ID. |
| `APPLE_NOTARY_ISSUER_ID` | The App Store Connect issuer ID. |
| `AZURE_TENANT_ID` | The Entra ID tenant of the app that signs the Windows release. Unset: unsigned `dove.exe` and setup. |
| `AZURE_CLIENT_ID` | That app's client ID. |
| `AZURE_CLIENT_SECRET` | A client secret of that app. |
| `AZURE_SIGNING_ENDPOINT` | The Artifact Signing account's regional endpoint, e.g. `https://eus.codesigning.azure.net`. |
| `AZURE_SIGNING_ACCOUNT` | The Artifact Signing account's name. |
| `AZURE_SIGNING_PROFILE` | The certificate profile's name. |

The four Apple secrets go together, and so do the six Azure ones. Ad-hoc releases open only after
the user approves them (Homebrew installs clear the quarantine flag in the cask's `postflight`);
notarized ones open normally, and that step can then be deleted from the cask in the tap.
