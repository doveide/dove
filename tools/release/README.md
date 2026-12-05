# Release: dove for macOS and Linux

## macOS

```sh
tools/release/bundle-mac.sh        # target/macos: dove.app, .dmg, .zip, .dSYM.zip, SHA256SUMS
```

`bundle-mac.sh` builds the release binary, wraps it in `dove.app` (`macos/Info.plist`,
`macos/dove.entitlements`, an icon made from `assets/brand/app-icon-macos-1024.png`), signs it and
packs the downloads. Without `MACOS_SIGNING_IDENTITY` the signature is ad-hoc; with it the app is
signed with the hardened runtime, notarized and stapled (see the script's header for the variables).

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
matching `dove.debug` symbols. See [Install on Linux](../../README.md#install-on-linux) for
launch and desktop integration instructions.

## Cutting a release

1. Set `version` in the workspace `Cargo.toml`, commit.
2. `git tag v0.2.0 && git push origin v0.2.0`.

The [release workflow](../../.github/workflows/release.yml) checks the tag against the workspace
version, builds on macOS (Apple Silicon), Ubuntu 22.04 (x86-64), and Ubuntu 24.04 (ARM64), then
publishes all packages and their checksums in one GitHub Release. For a stable tag, it also
writes `Casks/dove.rb` (from `homebrew-cask.sh`) to
[doveide/homebrew-tap](https://github.com/doveide/homebrew-tap). A tag with a `-` (`v0.2.0-beta.1`)
is a pre-release and leaves the cask alone.

Pull requests that change release tooling also build and smoke-test the x86-64 packages on
Ubuntu 22.04. The packages are workflow artifacts only; pull requests do not publish releases.

## Secrets

| Secret | What |
|---|---|
| `HOMEBREW_TAP_TOKEN` | Fine-grained token with Contents read/write on `doveide/homebrew-tap`. Unset: no cask update. |
| `MACOS_CERTIFICATE` | Base64 of the Developer ID Application certificate exported as `.p12`. Unset: ad-hoc signature. |
| `MACOS_CERTIFICATE_PASSWORD` | The `.p12`'s password. |
| `APPLE_NOTARY_KEY` | Base64 of an App Store Connect API key (`.p8`) for `notarytool`. |
| `APPLE_NOTARY_KEY_ID` | That key's ID. |
| `APPLE_NOTARY_ISSUER_ID` | The App Store Connect issuer ID. |

The four Apple secrets go together. Ad-hoc releases open only after the user approves them
(Homebrew installs clear the quarantine flag in the cask's `postflight`); notarized ones open
normally, and the cask drops that step on its own.
