<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/brand/dove-logo-cream.png">
    <img src="assets/brand/dove-logo-ink.png" alt="dove" width="150">
  </picture>
</p>

<p align="center">
  <strong>The code editor with an agent team built in.</strong>
</p>

<p align="center">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-Apache--2.0-58A6FF?style=flat&colorA=222222" alt="License: Apache-2.0"></a>
  <a href="https://www.rust-lang.org"><img src="https://img.shields.io/badge/Rust-DEA584?style=flat&colorA=222222&logo=rust&logoColor=white" alt="Rust"></a>
  <a href="https://www.gpui.rs"><img src="https://img.shields.io/badge/UI-GPUI-D97757?style=flat&colorA=222222" alt="GPUI"></a>
  <img src="https://img.shields.io/badge/platform-Windows%20%7C%20macOS%20%7C%20Linux-0078D4?style=flat&colorA=222222" alt="Platforms: Windows, macOS, and Linux">
  <a href="https://discord.gg/doveai"><img src="https://img.shields.io/badge/Discord-5865F2?style=flat&colorA=222222&logo=discord&logoColor=white" alt="Discord"></a>
</p>

<p align="center">
  <img src="assets/readme/flow.webp" alt="A Flock run in dove: the lead hands a feature to three agents, they write the server, the page and the tests, check it in a real browser, the change is reviewed in Changes and committed.">
</p>

dove is a native desktop IDE written in Rust and drawn on the GPU. Its agent, **Flock**, takes a
task, splits it across a team when that helps, writes the code, runs your builds, tests and
browser, and hands you a change to review like a pull request. You watch every step and can step
in at any of them.

It uses the AI you already pay for. Sign in with Claude, ChatGPT, GitHub Copilot, Gemini or any of
90+ providers, or bring an API key or a local model. No dove account, nothing between you and your
provider. Free and open source.

**90+** providers · **15+** languages with language servers · **8** test runners · **6** debug adapters · **0** accounts

## Platform support

| OS | x86-64 (Intel/AMD) | ARM64 |
| --- | --- | --- |
| Windows 10 and 11 | [Release](#install-on-windows) | [Build from source](#build-on-windows) |
| macOS 11 or newer | [Build from source](#build-on-macos) | [Release](#install-on-macos) (Apple Silicon) |
| Linux | [Release](#install-on-linux) | [Release](#install-on-linux) |

The [latest release](https://github.com/doveide/dove/releases/latest) has packages for the
"Release" platforms. CI builds and tests all six from source on every change.

> [!NOTE]
> **dove v2**, a rebuild on our own GPU renderer with a new design, is in the works
> and will land in this repository when it's ready.

## Contents

- [Platform support](#platform-support)
- [Install on macOS](#install-on-macos)
- [Install on Windows](#install-on-windows)
- [Install on Linux](#install-on-linux)
- [Build and run](#build-and-run)
  - [Build on macOS](#build-on-macos)
  - [Build on Windows](#build-on-windows)
  - [Build on Linux](#build-on-linux)
- [First launch](#first-launch)
- [What it does](#what-it-does)
  - [01 · A team, not a chat box](#01--a-team-not-a-chat-box)
  - [02 · Design your own team as a graph](#02--design-your-own-team-as-a-graph)
  - [03 · Watch any agent work](#03--watch-any-agent-work)
  - [04 · It checks its work in a real browser](#04--it-checks-its-work-in-a-real-browser)
  - [05 · Review it like a pull request](#05--review-it-like-a-pull-request)
  - [06 · It drives a real debugger](#06--it-drives-a-real-debugger)
  - [07 · It can use your computer, in plain sight](#07--it-can-use-your-computer-in-plain-sight)
  - [08 · An editor first](#08--an-editor-first)
  - [09 · Git, all of it](#09--git-all-of-it)
  - [10 · Every test, one explorer](#10--every-test-one-explorer)
  - [11 · The models you already pay for](#11--the-models-you-already-pay-for)
  - [12 · Every project, live](#12--every-project-live)
  - [13 · Everything at Ctrl+K](#13--everything-at-ctrlk)
  - [Dusk and Ivory](#dusk-and-ivory)
- [Also in the box](#also-in-the-box)
- [Repository](#repository)
- [Community and contributing](#community-and-contributing)
- [License](#license)

## Install on macOS

Apple Silicon Macs, macOS 11 or newer:

```sh
brew install --cask doveide/tap/dove
```

Or download `dove-<version>-arm64.dmg` from [Releases](https://github.com/doveide/dove/releases),
drag dove to Applications, and choose **dove › Install "dove" Command…** once for the `dove`
command. If macOS says dove can't be opened, allow it under **System Settings › Privacy &
Security**.

Then open a folder from a terminal with `dove .`.

## Install on Windows

Windows 10 (1703 or newer) and 11, x64. Download `dove-<version>-x64-setup.exe` from
[Releases](https://github.com/doveide/dove/releases) and run it. It installs dove for all users,
puts `dove` on the PATH, and upgrades an older install in place. Uninstall it under **Settings ›
Apps › Installed apps**. On ARM64, [build from source](#build-on-windows).

- **Save your work first.** The setup and the uninstaller close a running dove without asking it
  to save.
- **"Windows protected your PC".** The setup isn't signed yet: choose **More info**, then **Run
  anyway**.
- **Silently**, from an administrator prompt:
  `dove-<version>-x64-setup.exe /VERYSILENT /SUPPRESSMSGBOXES /NORESTART`.

`dove-<version>-x64.zip` is `dove.exe` alone, to run without installing. Then open a folder from a
terminal with `dove .`.

## Install on Linux

x86-64 (Ubuntu 22.04 or newer) and ARM64 (Ubuntu 24.04 or newer):

```sh
curl -fsSL https://raw.githubusercontent.com/doveide/dove/main/install.sh | sh
```

It installs the latest release under `~/.local` without sudo: `~/.local/bin/dove`, a menu entry
and its icons, after checking the download against the release's `SHA256SUMS`. Run it again to
upgrade, or end it with `| sh -s -- --uninstall` to remove dove, or `| DOVE_VERSION=0.1.2 sh` to
install that version.

To run dove without installing it, download `dove-<version>-linux-<arch>.AppImage` from
[Releases](https://github.com/doveide/dove/releases), `chmod +x` it, and run it.

Then open a folder with `dove .`. dove uses the system's Vulkan driver and audio (ALSA).

## Build and run

Use the current stable Rust toolchain and clone the repository:

```sh
git clone https://github.com/doveide/dove
cd dove
```

### Build on macOS

Install the Xcode Command Line Tools (`xcode-select --install`) and CMake.

```sh
cargo run --release --locked -p dove -- .
```

The [macOS Cargo runner](tools/dev/macos-run.sh) launches `target/release/dove-dev.app`, a dev
app bundle that lets macOS grant notification and microphone permissions. It signs the bundle with
a self-signed certificate made for your Mac on the first run, so those permissions survive rebuilds.

### Build on Windows

Install Visual Studio's C++ workload (MSVC and the Windows SDK, for `fxc.exe` and `rc.exe`) and
CMake. On ARM64, also install LLVM and Ninja and follow the
[ARM64 setup](CONTRIBUTING.md#build) before running Cargo in the same shell.

```powershell
cargo run --release --locked -p dove -- .
```

On x64, `target\release\dove.exe` needs no extra runtime. Copy it (and `dove.pdb`, for readable
crash reports) anywhere, or [package it as an installer](tools/release/README.md#windows). Build
with `GGML_NATIVE=OFF` in the environment before you copy it to another machine: otherwise
whisper.cpp is compiled for your CPU and can crash on another one
([#59](https://github.com/doveide/dove/issues/59)).

### Build on Linux

Install the [Linux build dependencies](CONTRIBUTING.md#build) listed for Debian and Ubuntu.

```sh
cargo run --release --locked -p dove -- .
```

## First launch

On first launch dove shows what it found on your machine; pick a provider under
**Settings › Providers** (Ctrl+,) to give Flock a model. Environment variables such as
`ANTHROPIC_API_KEY` and `OPENAI_API_KEY` work too.

## What it does

### 01 · A team, not a chat box

Ask for a feature and the lead agent plans it. When parts can run in parallel it hands them to
workers, each with a role and its own model, and shows the team live: who's reading, editing,
messaging whom. A reviewer joins when the change is large or risky, or when you ask for one.
**Guards** step in while it runs: the same failing command again and again, edits going back and
forth, tests quietly weakened.

<p align="center"><img src="assets/readme/flock.webp" alt="The Flock card: two workers on a task, a message passing between them, the change landing."></p>

### 02 · Design your own team as a graph

**Flock flows** turn orchestration into something you draw. Drag agents, team leads and swarms onto
a canvas, give each its own model, effort, tools and budget, and wire them up: who hands work to
whom, what runs in parallel, what waits for all, where results go, who can talk to whom. Add
branches, loops, test gates and "ask me first" stops, and trigger a flow from a prompt, a PR
comment, a file save or a schedule. The editor checks the graph as you build it.

<p align="center"><img src="assets/readme/flows-build.webp" alt="The Flock flows editor: a Wait for all, a Synthesizer agent and a Report node dragged in and wired to two swarms, then the agent's model and purpose set in the inspector."></p>

Then run it and watch the graph come alive: each node goes from queued to running to done, swarms
fill their progress bars, messages travel along the wires, and the run's cost ticks against its
budget.

<p align="center"><img src="assets/readme/flows-run.webp" alt="A flow running live: a research swarm and a build swarm working in parallel, a message between them, results meeting at Wait for all, the Synthesizer running and the report done."></p>

### 03 · Watch any agent work

Double-click an agent to watch it: its assignment, every file it changed as a live diff, its
transcript and its messages. Follow it as it moves, or steer it with a message of your own:
comment on a line of its diff like in a pull request, or select lines and ask it about them.

<p align="center"><img src="assets/readme/watch.webp" alt="The watch view: an agent's diffs appearing as it writes them, beside its transcript."></p>

### 04 · Close it, and the dock keeps you posted

Minimize dove while agents run and a small glass dock floats on your desktop: a progress ring
for each agent, what needs you, and what the run has cost so far. Hover it to see every agent and
what it's doing, steer one, or answer its question. When they finish, a toast says so. Drag it to any
corner or edge; on the sides it turns vertical.

<p align="center"><img src="assets/readme/dock.webp" alt="The desktop dock while Flock works: progress rings for four agents, the open panel with each agent's step and cost and a Steer field, then the finished toasts and All done."></p>

### 05 · It checks its work in a real browser

Agents drive a real Chromium: they load your page, type, click and read it back. A live view floats
over your panes with the element each step acts on outlined, the pointer and every click, the
console and network. Pause it, take it over, hand it back.

<p align="center"><img src="assets/readme/browser.webp" alt="Flock's live browser view: typing a discount code into a checkout page, clicking Apply, the new total."></p>

### 06 · Review it like a pull request

Every change lands in **Changes**, the whole diff with word-level highlights. Keep or undo it by the
file, the hunk or the line, and leave a comment on any line: the agent that wrote it answers with a
fix. When it's right, commit it from the Git block or open a pull request.

<p align="center"><img src="assets/readme/review.webp" alt="Changes: the team's diff, a hunk kept, a review comment and the agent's fix."></p>

### 07 · It drives a real debugger

A program crashes: Flock starts it under the debugger, stops where it fails and reads the frame
and its variables, then tells you why. It's the Debug panel's own session, so you see its
breakpoints, stack and console, and can take over. lldb, CodeLLDB, Delve, debugpy, js-debug and
netcoredbg.

<p align="center"><img src="assets/readme/debugger.webp" alt="Flock runs a crashing C++ program under the debugger and explains the null pointer."></p>

### 08 · It can use your computer, in plain sight

For apps with no API, agents can drive a window. First they ask, with a countdown and the steps
they plan. Then the window is outlined in clay with Flock's cursor in it, a bar says what's being
driven, and Esc anywhere stops it. They act on that window only, and never take the focus.

<p align="center"><img src="assets/readme/computer.webp" alt="Flock asks to use a till app, then ticks two settings and saves, with its cursor, outline and step list on screen."></p>

### 09 · An editor first

Tree-sitter highlighting, language servers for Rust, C and C++, Go, TypeScript, Python and more
(missing ones install in a click), completion, hover, go to definition, quick fixes. Every tool is a block you
dock, tab, split and resize; each folder keeps its layout. Build, run and test with one key.

<p align="center"><img src="assets/readme/hero.webp" alt="The code view: files, a Rust file with a language-server hover, the Git block, a terminal with a report and the flight bar."></p>

### 10 · Git, all of it

Gutter marks, staging down to single lines, a commit graph across every branch, stacked branches
with restack and submit, pull requests and their review threads through `gh`.

<p align="center"><img src="assets/readme/git.webp" alt="The Git view: the commit graph with four lanes and merges, a diff with four lines selected to stage, and a stack of two branches."></p>

### 11 · Every test, one explorer

cargo, go, pytest, jest, vitest, node, CTest and dotnet in one tree. A failure shows expected and
actual, where it panicked and where the test is, with **Fix with agent** one click away.

<p align="center"><img src="assets/readme/tests.webp" alt="The test explorer after a run: 17 passed, one failed, with expected and actual values."></p>

### 12 · The models you already pay for

Sign in with a subscription or add a key: Claude, ChatGPT, GitHub Copilot, Gemini, Cursor,
OpenRouter, xAI, Bedrock, Vertex, LM Studio, Ollama and 80 more. Pick a model per role, see what
each one cost this week. Logins are encrypted on your machine.

<p align="center"><img src="assets/readme/providers.webp" alt="Settings, Providers: a searchable roster of 95 providers, three signed in."></p>

### 13 · Every project, live

Keep several projects open in one window. Each keeps its layout, terminals, builds and agents
running while you look at another, and its pill in the top strip lights up when an agent needs you.
Projects can live on this PC, an SSH host or WSL.

<p align="center"><img src="assets/readme/projects.webp" alt="The Projects sheet: five open projects with their branches and changes."></p>

### 14 · Everything at Ctrl+K

Commands, files and blocks in one fuzzy list. Type a question instead and it goes to Flock.

<p align="center"><img src="assets/readme/palette.webp" alt="The flight sheet with the query test: test commands, test files and blocks."></p>

### Dusk and Ivory

Two themes, glass window materials, and motion at the pace you pick.

<p align="center"><img src="assets/readme/ivory.webp" alt="The code view in the light Ivory theme."></p>

## Also in the box

- **Terminals** on ConPTY, with persistent sessions on SSH hosts and WSL.
- **Profiler**: samply, pprof, py-spy and dotnet-trace into one call tree and flame graph.
- **Disassembly** with source lines, loops, `llvm-mca` and the compiler's optimisation remarks.
- **MCP**: local and remote servers, OAuth sign-in, and the servers your other tools already have.
- **Voice**: dictate to Flock; speech-to-text runs locally with whisper.cpp.
- **`flock`**, the same agent from a terminal:
  `cargo run -p dove-agents --bin flock -- "add a --verbose flag" --cwd path/to/project`

The full tour is in [docs/features.md](docs/features.md), the shortcuts in
[docs/features.md#keybindings](docs/features.md#keybindings).

## Repository

```
crates/
  dove/              the app
  dove-agent/        Flock's runtime: turn loop, tools, sessions, subagents, MCP client
  dove-agents/       Flock as the app runs it, and the `flock` CLI
  dove-agent-model/  Flock's session model
  dove-llm/          model providers, the model catalog, sign-ins
  dove-flow/         Flock flows: the node graph and its format
  dove-terminal/     the terminal (alacritty_terminal on ConPTY)
  dove-git/          git: status, staging, graph, stacks
  dove-lsp/          language-server client
  dove-dap/          debug-adapter client
  dove-build/        build-system detection and diagnostics
  dove-tests/        test runners and their output parsers
  dove-disasm/       disassembly, debug info, loop analysis
  dove-profile/      profiles: recording, call trees, flame graphs
  dove-remote/       SSH and WSL hosts, SFTP, the session daemon
  dove-diff/         complete diffs with word-level changes
  dove-review/       inline review threads
  dove-voice/        voice input: microphone and local speech-to-text
  dove-home/         where dove keeps its data
  dove-ctl/          drives a running dove for scripted tests
vendor/              GPUI and gpui-component, patched for dove
tools/               the README's clips and stills, recorded from the real app
```

More in [docs/architecture.md](docs/architecture.md); scripted UI sessions in
[docs/automation.md](docs/automation.md).

## Community and contributing

Come say hi, ask questions and show what you've built on **[Discord](https://discord.gg/doveai)**.

Pull requests are welcome from everyone, small fixes and big features alike. For something large,
open an issue or ask on Discord first so we can talk it through. Bugs and ideas go in
[issues](https://github.com/doveide/dove/issues); security problems through
[a private report](https://github.com/doveide/dove/security/advisories/new).

[CONTRIBUTING.md](CONTRIBUTING.md) has how to build dove on each platform, the checks CI runs,
where code goes, and how pull requests are handled. Before sending a change, run:

```sh
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

## License

dove is licensed under the [Apache License 2.0](LICENSE).

It includes third-party work under its own licenses: Inter and JetBrains Mono (SIL OFL 1.1, in
`assets/fonts`), Simple Icons (CC0), Lucide (ISC), GPUI and gpui-component (Apache-2.0, in
`vendor/`), and provider integrations adapted from MIT-licensed code (notice in
[crates/dove-llm/THIRD_PARTY.md](crates/dove-llm/THIRD_PARTY.md)).
