# Contributing to dove

Pull requests are welcome from everyone, small fixes and big features alike. This page is what
you need to build dove, check a change the way CI does, and get it merged.

- Questions and ideas: [Discord](https://discord.gg/doveai) or an
  [issue](https://github.com/doveide/dove/issues).
- Security problems: [a private report](https://github.com/doveide/dove/security/advisories/new),
  never a public issue.
- Where the work is going: the [roadmap](https://github.com/doveide/dove/issues/120) and the
  [milestones](https://github.com/doveide/dove/milestones).

## Build

Use the current stable Rust toolchain (`rustup update stable`). Voice input builds transcribe.cpp, so
every platform also needs CMake and a C/C++ compiler.

| Platform | What to install |
| --- | --- |
| Windows x64 | Visual Studio's C++ workload (MSVC and the Windows SDK, for `fxc.exe` and `rc.exe`), CMake |
| Windows arm64 | The same, plus LLVM and Ninja: transcribe.cpp (ggml) does not build with MSVC on ARM (see below) |
| macOS | Xcode's command line tools (`xcode-select --install`), CMake |
| Linux | The packages below |

Linux (Debian and Ubuntu names; the list CI installs):

```sh
sudo apt-get install -y --no-install-recommends \
  pkg-config cmake clang libclang-dev \
  libasound2-dev libfontconfig-dev libfreetype-dev \
  libwayland-dev libxkbcommon-dev libxkbcommon-x11-dev libx11-xcb-dev libxcb1-dev libvulkan-dev \
  keyutils
```

Windows arm64, in the shell you build from:

```sh
export CMAKE_GENERATOR=Ninja CC=clang-cl CXX=clang-cl CXXFLAGS_aarch64_pc_windows_msvc=-EHsc
```

Then:

```sh
git clone https://github.com/doveide/dove
cd dove
cargo run -p dove -- path/to/a/project
```

For a development build without dictation or transcribe.cpp, use
`cargo run -p dove --no-default-features -- path/to/a/project`. Keep `-p dove`:
a workspace-wide build can still select `dove-voice` directly.

For profiling, `cargo build -p dove --profile profiling` keeps symbols and line
tables under `target/profiling/` (PDB beside the executable on MSVC). On Linux,
set `CARGO_PROFILE_PROFILING_SPLIT_DEBUGINFO=unpacked` to split debug info, or
`CARGO_PROFILE_DEV_SPLIT_DEBUGINFO=unpacked` for dev builds. Do not use these
overrides on MSVC.

To build a release copy and install (or update) it locally on macOS, Linux, or Windows:

```sh
make install          # macOS / Linux; on any OS (including Windows): cargo xtask install
make update           # git pull --ff-only && install (or: cargo xtask update)
make uninstall        # remove the local install, keeping user data (or: cargo xtask uninstall)
```

Release installs from a Git checkout record the revision and checkout path so Dove can show what's new when `make update` installs a different commit of the same version. `make install` also removes older shadowing installs (such as a previous Windows installer copy in `C:\Program Files\dove`, unless `--keep-existing` / `KEEP_EXISTING=1` is passed) and warns if another `dove` still comes earlier on `PATH`. Debug installs and ordinary Cargo builds don't read Git history.

transcribe.cpp (ggml) is built for any CPU of your architecture, not tuned to yours, so a build you
hand to someone else runs on their machine too (`TRANSCRIBE_CMAKE_ARGS` pins `-DGGML_NATIVE=OFF` in
`.cargo/config.toml`; pass `-DGGML_NATIVE=ON` in `TRANSCRIBE_CMAKE_ARGS` to tune it to your CPU).
Packaging is in [tools/release/README.md](tools/release/README.md).

## Check a change before you send it

CI checks formatting on Linux x64 and runs Clippy and tests on Windows, macOS and Linux,
x64 and arm64. A pull request that changes only documentation or release tooling runs the
clean-room test instead. A pull request is merged when its `CI` check passes. Run these first:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

- Run `cargo fmt --all` to apply the repository's formatting.
- Warnings are errors. Fix the cause; an `#[allow]` needs a comment saying why.
- `--locked` fails when `Cargo.lock` is out of date: commit the lock file with a dependency change.
- While you work, `-p <crate>` instead of `--workspace` checks only the crates you touched.
- Code behind `cfg(windows)` or `cfg(target_os = …)` compiles only on that platform. If you can't
  build there, say so in the pull request and let CI tell you.
- CI runs doc tests only for the crates in the Doc tests step of
  [.github/workflows/ci.yml](.github/workflows/ci.yml): a crate's first doc test adds it there.

## Where code goes

[docs/architecture.md](docs/architecture.md) lists every crate and module. The rules:

- **Logic goes in a leaf crate** (`dove-git`, `dove-lsp`, `dove-diff`, `dove-agent`, …), with tests,
  and without a dependency on the UI.
- **Core domain crates stay 100% GPUI-free.** Shared primitive value types live in `dove-types` and
  UI-agnostic background scheduling/timers live in `dove-scheduler`. No new core crate
  (`dove-config`, `dove-theme`, `dove-editor`, `dove-vim`, `dove-terminal-core`, `dove-app`,
  `dove-layout`, …) may depend on `gpui`, `gpui-kit`, `gpui-base`, or `gpui-component`; renderer
  adapters live strictly in `crates/dove` (`src/types_compat.rs`).
- **Views go in `crates/dove`**: panes, chrome, settings. Keep what can be decided without a window
  in a plain function or model beside the view, so it has a test.
- **Platform code sits behind `cfg`**, with every platform answering the same function. A feature
  that one platform can't do yet says so in words a user understands; it never fails silently.
  One crate for all of it is planned in [#62](https://github.com/doveide/dove/issues/62).
- **User-visible changes update the docs** in the same pull request:
  [docs/features.md](docs/features.md), and the README when it shows the feature.

### `vendor/`

`vendor/` holds GPUI and gpui-component with dove's patches. Change it only when the fix cannot
live in dove's own crates, and then:

1. Mark each change with a `dove patch` comment.
2. Describe it in [vendor/README.md](vendor/README.md) under a heading of its own.
3. When the change is to the drop-shadow clip in `gpui-pre-windows/src/shaders.hlsl`,
   regenerate `vendor/shadow-clip.patch` (the instructions are at the top of that file).

## Tests

- A bug fix comes with a test that fails without it. A crash becomes a test with the input that
  caused it, next to the code that crashed.
- Tests must pass on a clean machine and in any order: no network, no signed-in accounts, files
  only under a temp folder of their own.
- **A test must not read your real dove data.** Set `DOVE_HOME` to a scratch folder; dove's
  settings, sessions and credentials then live under it.
- **UI changes are checked in the running app.** `DOVE_AUTOMATION=1` makes dove serve a socket
  that `dove-ctl` drives with real key and mouse input, and it can take screenshots.
  [docs/automation.md](docs/automation.md) has the commands.

  ```sh
  cargo build -p dove -p dove-ctl
  DOVE_AUTOMATION=1 DOVE_HOME=/tmp/dove-home target/debug/dove --new-instance --foreground path/to/a/project &
  target/debug/dove-ctl auto '{"cmd":"action","name":"dove::OpenSettings"}' '{"cmd":"screenshot","path":"/tmp/dove.png"}'
  ```

### Fuzzing

`fuzz/` fuzzes the code that reads bytes dove didn't write: Live Share frames and invite links,
teammates' payloads, the terminal daemon's protocol, debug adapters' and language servers' message
framing, and diffs. It is a [cargo-fuzz](https://appsec.guide/docs/fuzzing/rust/cargo-fuzz/)
workspace of its own, on the nightly pinned in `fuzz/rust-toolchain.toml`. CI runs every target
for a minute on each pull request and for twenty minutes each night (`.github/workflows/fuzz.yml`,
Linux x64).

```sh
cargo install cargo-fuzz
fuzz/fuzz.sh 60                    # every target for a minute
fuzz/fuzz.sh 600 share_frame       # one target for ten minutes
cd fuzz && cargo fuzz run share_frame artifacts/share_frame/crash-…   # run a crash again
```

New inputs collect in `fuzz/corpus/<target>/` and crashes in `fuzz/artifacts/<target>/`, neither
in git. `fuzz/seeds/<target>/` holds the inputs each run starts from.

To add a target:

1. Write `fuzz/fuzz_targets/<crate>_<what>.rs` and add a `[[bin]]` for it to `fuzz/Cargo.toml`.
   Call the crate's public API. For code the crate doesn't export, add a `#[cfg(fuzzing)] pub mod
   fuzz` next to it (`cargo fuzz` builds with `--cfg fuzzing`) and export that.
2. Check answers, not only crashes: what is read writes back the same, a round trip gives back the
   input. `Err` or `None` for bad input is correct; a panic, a hang, or an allocation out of
   proportion to the input is a finding.
3. Put a few real inputs in `fuzz/seeds/<target>/` (the crate's tests have them) and the format's
   keywords in `fuzz/dicts/`.
4. Add a line to the table in `fuzz/fuzz.sh`: AddressSanitizer (`address`) when the code reaches C
   or `unsafe`, `none` otherwise.

`fuzz/Cargo.lock` started as a copy of the root one, so the targets build against the versions dove
ships. After a dependency change, copy the root lock file over it again.

A crash the fuzzer finds becomes a fix and a regression test in the crate it was found in.

## Pull requests

`main` is protected: every change lands through a pull request, rebase-merged once its `CI`
check passes. [AGENTS.md](AGENTS.md) has the branch, commit and pull request workflow step by step;
AI agents follow it, and so can you.

- **One issue per pull request.** Open an issue first for anything large, so the approach is
  agreed before the code is written. Write `Fixes #123` in the description.
- **Say what you tested and on which OS**, and what you did not test. Add a screenshot or a short
  clip for anything that changes what the user sees.
- **Draft until it is ready for review**: CI passes and the description is complete. Mark it
  ready then; a draft is not reviewed.
- **Commit subjects say what changes for the user**, as a sentence: `macOS: dove stays in the Dock
  when its last window closes`. Not `fix bug` or `update workspace.rs`.
- **Changes that build on each other go in a stack** made with
  [`gh stack`](https://gh.io/stacks), never in a pull request whose base is another branch: that
  one merges into the other branch instead of `main`. [AGENTS.md](AGENTS.md) has the commands.
- **One pull request per change, whoever rebases it.** When `main` moves and your branch
  conflicts, rebase it, or ask a maintainer to: maintainers push to your branch (leave "Allow
  edits by maintainers" on) instead of opening a second pull request with the same change.

## Issues, labels and milestones

A bug report says what happens, what you expected, and where: the platform, dove's version
(`dove --version`), and the file or screen if you know it. A feature request says what you are
trying to do before it says how. What the labels mean:

| Label | Meaning |
| --- | --- |
| `bug`, `enhancement`, `documentation`, `design` | What kind of work it is |
| `priority: high`, `priority: medium`, `priority: low` | Do first, do after high, do when time allows |
| `windows`, `macos`, `linux`, `cross-platform` | Where it applies |
| `feedback` | Raised by someone using dove |
| `tracking` | Lists other issues; not worked on directly |
| `good first issue`, `help wanted` | Good places to start |

Milestones are numbered in the order they are worked on; the
[roadmap](https://github.com/doveide/dove/issues/120) explains the order. Comment on an issue
before starting it, so two people don't do the same work.

## License

dove is licensed under [Apache-2.0](LICENSE). By sending a pull request you agree that your
contribution is licensed the same way.
