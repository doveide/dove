# Sourced by the Linux and macOS bundlers; run the build with metadata from one HEAD.
with_provenance() {
    local commit details
    commit="$(git --no-replace-objects log -1 --no-show-signature --no-notes --encoding=UTF-8 --format='%H%n%s%n%cs' HEAD --)" || return
    details="${commit#*$'\n'}"
    DOVE_COMMIT="${commit%%$'\n'*}" \
        DOVE_COMMIT_SUBJECT="${details%%$'\n'*}" \
        DOVE_COMMIT_DATE="${details#*$'\n'}" "$@"
}
