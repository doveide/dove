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
  <img src="https://img.shields.io/badge/platform-Windows-0078D4?style=flat&colorA=222222" alt="Platform: Windows">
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

> [!NOTE]
> dove runs on Windows 10 and 11, Apple Silicon Macs, and Linux (x86-64 and ARM64).
> **dove v2**, a rebuild on our own GPU renderer with a new design, is in the works
> and will land in this repository when it's ready.

## Contents

- [Install on macOS](#install-on-macos)
- [Install on Windows](#install-on-windows)
- [Install on Linux](#install-on-linux)
- [Build and run](#build-and-run)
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

Or download `dove-<version>-arm64.dmg` from [Releases](https://github.com/doveide/dove/releases)
and drag dove to Applications. If macOS says dove can't be opened, allow it under **System
Settings › Privacy & Security**, or run `xattr -dr com.apple.quarantine /Applications/dove.app`.

Then open a folder from a terminal with `dove .` (`dove --help` for more). Homebrew puts the
`dove` command on your PATH; with the `.dmg`, choose **dove › Install "dove" Command…** once. It
hands the folder to the running dove, or starts dove and gives the terminal back.

## Install on Windows

Windows 10 (1703 or newer) and Windows 11, on 64-bit Intel and AMD processors. Download
`dove-<version>-x64-setup.exe` from [Releases](https://github.com/doveide/dove/releases) and run
it. It installs dove for all users in `C:\Program Files\dove` with a Start menu entry, and offers
two extras: `dove` on the PATH (on unless you untick it) and a desktop icon. A newer setup
upgrades the install in place and closes dove first if it is running. To remove dove, uninstall it
under **Settings › Apps › Installed apps**; it too closes a running dove first.

- **Save your work before you upgrade or uninstall.** The setup and the uninstaller close a
  running dove without it asking to save: unsaved changes in open files are lost. Both say so
  before they close it, except when run silently, which closes it without asking.
- **What uninstalling leaves.** Your settings and dove's data stay in `%APPDATA%\dove` and
  `%LOCALAPPDATA%\dove`, for a later install to pick up; delete both folders to remove them too.
- **"Windows protected your PC".** The setup is not signed yet, so SmartScreen stops it the first
  time: choose **More info**, then **Run anyway**. To check the download first, compare
  `Get-FileHash dove-<version>-x64-setup.exe` with `SHA256SUMS` on the release page.
- **Why it asks for administrator rights.** dove itself runs as administrator, which its profiler
  needs to record. A program like that has to sit where only an administrator can replace it, so
  the setup installs for all users and has no per-user mode.
- **Without a window.** From an administrator prompt,
  `dove-<version>-x64-setup.exe /VERYSILENT /SUPPRESSMSGBOXES /NORESTART` installs or upgrades
  silently, with the same choices as last time. `/MERGETASKS="desktopicon"` adds the desktop icon
  and `/MERGETASKS="!addtopath"` keeps dove off the PATH.
  `"C:\Program Files\dove\unins000.exe" /VERYSILENT` uninstalls; if dove is open and does not
  close, it ends with exit code 1 and removes nothing.

`dove-<version>-x64.zip` is `dove.exe` alone, for running it without installing: it needs no
runtime and no other file. `dove-<version>-x64.pdb.zip` holds its debug symbols; with `dove.pdb`
beside `dove.exe`, crash logs name source lines. There is no build for Windows on Arm yet.

Then open a folder from a terminal with `dove .` (`dove --help` for more). It hands the folder to
the running dove, or starts dove and gives the terminal back. dove is a windowed program, so
the prompt does not wait for it: what `dove --version` and `dove --help` print appears just
after the prompt has come back.

## Install on Linux

Linux downloads are available on [Releases](https://github.com/doveide/dove/releases). The x86-64
build targets Ubuntu 22.04 or newer; ARM64 targets Ubuntu 24.04 or newer. Both formats use the
host's system libraries (ALSA, FreeType, Fontconfig, XCB, xkbcommon) and Vulkan driver.

### Run without installing

Download `dove-<version>-linux-<arch>.AppImage` (`x86_64` or `aarch64`), mark it executable,
and run it:

```sh
image=dove-0.1.0-linux-x86_64.AppImage  # use the filename you downloaded
chmod +x "$image"
./"$image" /path/to/project
```

If FUSE is unavailable, run `./"$image" --appimage-extract-and-run /path/to/project`.
Running the AppImage alone does not install a menu entry or register browser callbacks.

### Install the tarball for desktop integration

Download `dove-<version>-linux-<arch>.tar.gz` for your architecture:

```sh
archive=dove-0.1.0-linux-x86_64.tar.gz  # use the filename you downloaded
tar xzf "$archive"
cd "${archive%.tar.gz}"
sudo install -Dm755 bin/dove /usr/local/bin/dove
sudo cp -r share/. /usr/local/share/
```

Open **dove** from your application menu or run `dove /path/to/project`. You can also run
`bin/dove` directly from the extracted archive without installing it. For readable debugger
backtraces, keep `bin/dove.debug` next to the executable (or install it as `/usr/local/bin/dove.debug`).

To use dove for Z.AI browser callbacks, select dove when prompted by the browser. If your
desktop already routes `zcode://` to another app, you can keep it and paste the redirect URL
into dove, or explicitly switch the default with `xdg-mime default dove.desktop x-scheme-handler/zcode`.

## Build and run

Use the current stable Rust toolchain. On Windows, use MSVC and install the Windows SDK (for
`fxc.exe` and `rc.exe`; it comes with Visual Studio's C++ workload). For Linux build dependencies,
see [the release instructions](tools/release/README.md#linux).

```sh
git clone https://github.com/doveide/dove
cd dove
cargo build --release
target/release/dove.exe C:/path/to/project
```

`dove.exe` needs no runtime: copy it (and `dove.pdb`, for readable crash reports) anywhere, or
pack it into the installer with [`tools/release/bundle-windows.ps1`](tools/release/README.md#windows).
On first launch dove shows what it found on your machine; pick a provider under
**Settings › Providers** (Ctrl+,) to give Flock a model. Environment variables such as
`ANTHROPIC_API_KEY` and `OPENAI_API_KEY` work too.

On macOS, `cargo run -p dove -- path/to/project` starts dove from a dev app bundle
(`target/<profile>/dove-dev.app`, named "dove dev"), because macOS only gives system notifications
and the microphone to a bundled app. Allow "dove dev" to send notifications the first time it asks.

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
