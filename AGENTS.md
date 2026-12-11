# Rules for agents working on dove

Every AI agent (Claude Code, Codex, Cursor, Copilot, …) and every person sending a change
follows this file. [CONTRIBUTING.md](CONTRIBUTING.md) also applies in full: how to build, where
code goes, what a test must do. This file covers branches, commits, pushes and pull requests.

Agent-specific files such as `CLAUDE.md` only point here. Put a new rule in this file, so every
agent reads the same one.

## Never

- **Never commit on `main` or push to it.** `main` is protected: a change lands only through a
  pull request whose `CI` check passed. A rejected push to `main` means the rules worked.
  Move the commits to a branch; don't try to get around it.
- **Never merge with `gh pr merge --admin`**, never tick "bypass rules" in the browser, and never
  change the ruleset or the repository's settings. Bypassing is a maintainer's call, made by a
  person.
- **Never force-push `main`, delete it, or rewrite someone else's branch.** On your own branch,
  after a rebase, use `git push --force-with-lease`, never plain `--force`.
- **Never get a check to pass by switching it off**: no `--no-verify`, no `#[ignore]` on a failing
  test, no `#[allow]` without a comment saying why.
- **Never touch work you didn't start.** The main checkout and the other worktrees hold other
  people's and agents' uncommitted changes. Don't stash, reset, check out or commit them. Stage
  your own files by path, never with `git add -A` or `git add .`.
- **Never commit secrets, tokens, `.env` files, `target/`, or paths from your own machine.**

## Start a change

1. **One issue per change.** Find the issue or open one, and comment on it so nobody else does the
   same work. Write the number down: the branch and the pull request both use it.
2. **Start a new branch from the latest `origin/main`, in a worktree of its own.** Never work in
   the main checkout:

   ```sh
   git fetch origin
   git worktree add .worktrees/<issue>-<slug> -b fix/<issue>-<slug> origin/main
   ```

   Branch names are lower case with hyphens: `fix/<issue>-<slug>` for a bug,
   `feat/<issue>-<slug>` for something new, `docs/<slug>` for docs only. `.worktrees/` is ignored
   by git.

## Commit

- **The subject says what changes for the user, as a sentence**: `macOS: dove stays in the Dock
  when its last window closes`. Start with a platform name and a colon when the change is for one
  platform only. No `fix:`/`feat:` prefixes, no trailing period, no `update foo.rs`.
- **Every commit builds and passes its tests on its own.** Pull requests are rebase-merged, so each
  commit lands on `main` as it is. Squash fixups with `git rebase -i origin/main` before you
  ask for review.
- Commit `Cargo.lock` with any dependency change; CI's `--locked` fails without it.

## Before you push

Run what CI runs. While you work, `-p <crate>` checks only the crates you touched. Before marking
the pull request ready, run the whole workspace:

```sh
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

You can't build code behind `cfg(windows)` or `cfg(target_os = …)` for other platforms. Say which
platforms you didn't check in the pull request, and let CI check them.

## Open the pull request

```sh
git push -u origin <branch>
gh pr create --draft --base main --title "<the user-facing sentence>" --body-file <file>
```

- **The title follows the commit subject rule.** With one commit, the title is its subject.
- **The body is [the template](.github/pull_request_template.md), filled in completely**:
  `Fixes #<issue>`, What, Checked (the commands you ran and the OS you ran them on, plus a
  screenshot or a short clip for anything visible), and Not checked.
- **Leave it a draft until CI passes and the body is complete**, then run `gh pr ready`.
- **One pull request per change.** When `main` moves and your branch conflicts, run
  `git rebase origin/main`, run the checks again and push with `--force-with-lease`. Don't open a
  second pull request with the same change.
- **Never point a pull request at another branch.** `gh pr create --base <branch>` with anything
  but `main` lands the change on that branch when it merges, not on `main`. A change that needs
  another unmerged change goes in a stack (next section).

## Stack changes that build on each other

When a change needs another change that hasn't merged yet, send them as a stack with
[`gh stack`](https://gh.io/stacks) (`gh extension install github/gh-stack`). Each branch is still
one issue, one commit and one pull request; the stack links each pull request to the ones below it
and merges them into `main` together.

```sh
gh stack init feat/<issue>-<slug>     # the bottom branch, on main
gh stack add feat/<issue>-<slug>      # a branch on top of the current one; commit on it
gh stack submit --auto                # push every branch, open the pull requests as drafts, link them
```

- **One worktree holds the whole stack.** `gh stack` checks its branches out in turn, and git can't
  check out a branch another worktree holds. Start it in the bottom change's worktree.
- **`--auto` writes its own titles.** Give every pull request its title and body as above:
  `gh pr edit <number> --title "<the user-facing sentence>" --body-file <file>`.
- **Branches that already exist:** `gh stack init <bottom> … <top>` adopts them, and
  `gh stack link <bottom> … <top>` (branches or pull request numbers) links their pull requests.
- **When `main` moves or a lower branch changes,** run `gh stack rebase`, the checks again, then
  `gh stack push` (it pushes with `--force-with-lease`). `gh stack rebase` rebases onto the latest
  `origin/main`; it fast-forwards the main checkout's `main` only when that checkout has no changes.

## Merge

An agent merges only when the person it works for tells it to, and only once every required check
is green:

```sh
gh pr checks <number> --required --watch --fail-fast
gh pr merge <number> --rebase
```

Rebase is the only merge method; squash and merge commits are turned off. A pull request in a
stack merges with `gh stack merge <number> --rebase --yes`, which merges it and every pull request
below it into `main` at once. Never run `gh pr merge` on a pull request in a stack: it merges into
the branch below. When the pull request has merged, remove its worktree and branches:

```sh
git worktree remove .worktrees/<issue>-<slug>
git branch -D <branch>
git push origin --delete <branch>
```

## What `main`'s ruleset enforces

| Rule | Effect |
| --- | --- |
| Pull request required | No one can push to `main` directly, including admins |
| Required checks | `CI` from GitHub Actions must pass. It passes when every job of the CI workflow passed or was skipped: the targets' builds and tests (on a pull request five of them: macOS x64 runs on `main` only), or for a pull request that changes no code, only the clean-room test. The branch doesn't need to be up to date with `main` |
| Rebase merge only, linear history | Every commit in the pull request lands on `main` as it is |
| No force-push, no deletion | `main`'s history is never rewritten |
| Approvals | None required. Code owners are asked to review automatically |
| Bypass | Admins can merge a pull request that hasn't met the rules, never push directly. Agents never use the bypass |
