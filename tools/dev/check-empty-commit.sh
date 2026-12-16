#!/usr/bin/env bash
# Exercise the real app build script without compiling the GUI or touching the checkout's Git history.
set -euo pipefail

root="$(cd "$(dirname "$0")/../.." && pwd)"
scratch="$(mktemp -d)"
trap 'rm -rf "$scratch"' EXIT
cd "$scratch"
export CARGO_TARGET_DIR="$scratch/target"
export GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null
unset RUSTC_WORKSPACE_WRAPPER CLIPPY_ARGS

mkdir -p .cargo assets/brand crates/dove/src crates/dove-llm/src/catalog vendor/zword
cp "$root/crates/dove/build.rs" crates/dove/
printf '2000-01-01\n' >crates/dove-llm/src/catalog/bundled.date
cp "$root/assets/brand/dove-dark.ico" assets/brand/
# The binary engine's version for Settings › Binary analysis.
cp "$root/vendor/zword/Cargo.toml" vendor/zword/
cp "$root/Cargo.lock" .
touch .cargo/config.toml
cat >Cargo.toml <<'EOF'
[workspace]
members = ["crates/dove"]
resolver = "3"
EOF
cat >crates/dove/Cargo.toml <<'EOF'
[package]
name = "dove"
version = "0.0.0"
edition = "2024"

[build-dependencies]
serde_json = "1"
winresource = "0.1"
EOF
printf 'include!(concat!(env!("OUT_DIR"), "/licenses.rs"));\n' >crates/dove/src/lib.rs
printf '/target/\n' >.gitignore
# Prune the workspace lockfile to the fixture without resolving yanked versions anew.
cargo metadata --offline --format-version 1 >/dev/null

git -c init.templateDir= init --quiet
git config user.name 'Dove test'
git config user.email 'dove-test@example.invalid'
git config core.logAllRefUpdates true
git add .
git commit --quiet -m 'Build fixture'

check_fresh() {
    local expected="$1" description="$2" artifacts
    artifacts="$(cargo check --offline --locked --message-format=json)"
    if ! jq -es --argjson fresh "$expected" \
        'any(.[]; .reason == "compiler-artifact" and .target.name == "dove" and .target.kind == ["lib"] and .fresh == $fresh)' \
        <<<"$artifacts" >/dev/null; then
        printf '%s: expected fresh=%s\n%s\n' "$description" "$expected" "$artifacts" >&2
        return 1
    fi
    printf '%s: fresh=%s\n' "$description" "$expected"
}

check_fresh false 'Initial build'
check_fresh true 'Unchanged workspace'
git commit --quiet --allow-empty -m 'History only'
check_fresh true 'Empty Git commit'

# The positive control changes a real build-script input, not Rust source.
printf '2000-01-02\n' >crates/dove-llm/src/catalog/bundled.date
check_fresh false 'Bundled price date changed'
