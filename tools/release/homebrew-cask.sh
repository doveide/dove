#!/usr/bin/env bash
# Print the Homebrew cask (Casks/dove.rb in doveide/homebrew-tap) for a release.
#   homebrew-cask.sh <version> <sha256 of dove-<version>-arm64.dmg> <notarized|self-signed|ad-hoc>
# A self-signed or ad-hoc signed dove has no notarization ticket, so the cask clears the
# quarantine flag Homebrew sets on download; otherwise Gatekeeper refuses to open it.
set -euo pipefail

if [[ $# -ne 3 || ! "$3" =~ ^(notarized|self-signed|ad-hoc)$ ]]; then
    echo "usage: $0 <version> <dmg sha256> <notarized|self-signed|ad-hoc>" >&2
    exit 2
fi
version="$1"
sha256="$2"
signing="$3"

cat <<EOF
cask "dove" do
  version "$version"
  sha256 "$sha256"

  url "https://github.com/doveide/dove/releases/download/v#{version}/dove-#{version}-arm64.dmg"
  name "dove"
  desc "Native Rust IDE with a team of coding agents"
  homepage "https://github.com/doveide/dove"

  livecheck do
    url :url
    strategy :github_latest
  end

  depends_on arch: :arm64
  depends_on :macos

  app "dove.app"
  # The dove command: the app's own binary, which hands the folder to the
  # running dove or starts it through LaunchServices.
  binary "#{appdir}/dove.app/Contents/MacOS/dove"
EOF

if [[ "$signing" != "notarized" ]]; then
    cat <<'EOF'

  postflight_steps do
    run "/usr/bin/xattr",
        args: ["-dr", "com.apple.quarantine", "{{appdir}}/dove.app"]
  end
EOF
fi

cat <<'EOF'

  zap trash: [
    "~/.dove",
    "~/Library/Application Support/dove",
  ]
end
EOF
