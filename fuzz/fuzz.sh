#!/usr/bin/env bash
# Runs fuzz targets for a while each: every target, or the ones named.
#
#   fuzz/fuzz.sh 60                   # each target for 60 seconds
#   fuzz/fuzz.sh 600 share_frame      # one target for ten minutes
#
# New inputs go to fuzz/corpus/<target>/ (not in git), crashes to
# fuzz/artifacts/<target>/. fuzz/seeds/<target>/ is read, never written.
# Exits non-zero when any target found a crash, a hang or a leak.
set -uo pipefail

cd "$(dirname "$0")"
seconds=${1:-60}
shift || true

# target, sanitizer, dictionary in dicts/ (- for none).
#
# AddressSanitizer for anything that reaches C code (dove-agent builds SQLite
# and tree-sitter); none for the rest, about twice as fast: their code has no
# `unsafe` of its own. Grouped by sanitizer, so each one is built once.
targets=(
    "share_frame          none     share_frame"
    "share_link           none     -"
    "remote_daemon_frame  none     remote_daemon_frame"
    "dap_message          none     framing"
    "lsp_message          none     framing"
    "diff_round_trip      none     -"
    "agent_team_payload   address  agent_team_payload"
    "agent_team_predict   address  -"
)

# cargo-fuzz builds for the triple it was itself built for; a prebuilt one
# (CI's is static musl) would ask for a target the toolchain doesn't have.
host=$(rustc -vV | sed -n 's/^host: //p')

status=0
for entry in "${targets[@]}"; do
    read -r target sanitizer dict <<<"$entry"
    if [[ $# -gt 0 && ! " $* " =~ " $target " ]]; then
        continue
    fi
    mkdir -p "corpus/$target"
    args=(-max_total_time="$seconds" -timeout=10 -rss_limit_mb=2048)
    if [[ $dict != - ]]; then
        args+=(-dict="dicts/$dict.dict")
    fi
    seeds=()
    if [[ -d seeds/$target ]]; then
        seeds=("seeds/$target")
    fi
    echo "::group::$target ($sanitizer, ${seconds}s)"
    if ! cargo fuzz run --target "$host" --sanitizer "$sanitizer" "$target" "corpus/$target" ${seeds[@]+"${seeds[@]}"} -- "${args[@]}"; then
        echo "::error::fuzz target $target failed; a crash's input is in fuzz/artifacts/$target/"
        status=1
    fi
    echo "::endgroup::"
done
exit $status
