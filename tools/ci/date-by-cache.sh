#!/usr/bin/env bash
# Run from the repository root after rust-cache restored a cache saved with
# `cache-directories: ~/.dove-ci-cache`, before cargo builds (release.yml).
#
# Cargo rebuilds a path crate when a source file is newer than its last build, and the
# checkout dates every file now. The cache holds the commit it was built from: every file
# gets an old date except those that differ from that commit, which get now. Without the
# commit (first run, or it can't be fetched) the checkout's dates stay and everything builds.
set -euo pipefail

marker=~/.dove-ci-cache/source-commit
if [[ -f $marker ]] && base=$(cat "$marker") && git fetch --quiet --depth=1 origin "$base"; then
    find . -path ./target -prune -o -path ./.git -prune -o -print0 | xargs -0 touch -h -d 2000-01-01T00:00:00
    git diff --name-only -z --diff-filter=d "$base" HEAD | xargs -0 -r touch -h
    echo "Cache built from $base; $(git diff --name-only --diff-filter=d "$base" HEAD | wc -l) files changed since"
fi
mkdir -p ~/.dove-ci-cache
git rev-parse HEAD >"$marker"
