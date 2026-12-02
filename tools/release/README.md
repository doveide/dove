# release: dove for Apple Silicon

```sh
tools/release/bundle-mac.sh        # target/macos: dove.app, .dmg, .zip, .dSYM.zip, SHA256SUMS
```

`bundle-mac.sh` builds the release binary, wraps it in `dove.app` (`macos/Info.plist`,
`macos/dove.entitlements`, an icon made from `assets/brand/app-icon-macos-1024.png`), signs it and
packs the downloads. Without `MACOS_SIGNING_IDENTITY` the signature is ad-hoc; with it the app is
signed with the hardened runtime, notarized and stapled (see the script's header for the variables).

## Cutting a release

1. Set `version` in the workspace `Cargo.toml`, commit.
2. `git tag v0.2.0 && git push origin v0.2.0`.

`.github/workflows/release.yml` checks the tag against the version, runs `bundle-mac.sh` on a
`macos-15` runner, publishes a GitHub Release with the `.dmg`, `.zip`, dSYM and `SHA256SUMS`, and
writes `Casks/dove.rb` (from `homebrew-cask.sh`) to
[doveide/homebrew-tap](https://github.com/doveide/homebrew-tap). A tag with a `-` (`v0.2.0-beta.1`)
is a pre-release and leaves the cask alone.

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
