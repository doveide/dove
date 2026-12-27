<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/brand/dove-mark-on-dark.svg">
    <img src="assets/brand/dove-mark-on-light.svg" alt="dove" width="136">
  </picture>
</p>

<h1 align="center">dove</h1>

<p align="center">
  <strong>The native GPU code editor with an agent team built in.</strong>
</p>

<p align="center">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-Apache--2.0-58A6FF?style=flat&colorA=222222" alt="License: Apache-2.0"></a>
  <a href="https://www.rust-lang.org"><img src="https://img.shields.io/badge/Rust-DEA584?style=flat&colorA=222222&logo=rust&logoColor=white" alt="Rust"></a>
  <a href="https://www.gpui.rs"><img src="https://img.shields.io/badge/UI-GPUI-D97757?style=flat&colorA=222222" alt="GPUI"></a>
  <img src="https://img.shields.io/badge/platform-Windows%20%7C%20macOS%20%7C%20Linux-0078D4?style=flat&colorA=222222" alt="Platforms: Windows, macOS, and Linux">
  <a href="https://discord.gg/doveai"><img src="https://img.shields.io/badge/Discord-5865F2?style=flat&colorA=222222&logo=discord&logoColor=white" alt="Discord"></a>
</p>

<p align="center">
  <a href="#install">Install</a> &nbsp;·&nbsp;
  <a href="#features">Features</a> &nbsp;·&nbsp;
  <a href="#build-from-source">Build</a> &nbsp;·&nbsp;
  <a href="#repository">Repository</a> &nbsp;·&nbsp;
  <a href="#community-and-contributing">Contributing</a> &nbsp;·&nbsp;
  <a href="https://discord.gg/doveai">Discord</a>
</p>

<br>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/readme/hero-dark.webp">
    <img src="assets/readme/hero-light.webp" alt="dove Code view showing syntax-highlighted Rust, an integrated terminal, and a finished multi-agent Flock run." width="100%">
  </picture>
</p>

<p align="center">
  <strong>95+</strong> AI providers &nbsp;·&nbsp;
  <strong>15+</strong> language servers &nbsp;·&nbsp;
  <strong>8</strong> test runners &nbsp;·&nbsp;
  <strong>6</strong> debug adapters &nbsp;·&nbsp;
  <strong>0</strong> accounts
</p>

<br>

**dove** is a native desktop IDE written in Rust and rendered on the GPU. Four focused views — **Code**, **Agents**, **Changes**, and **Run** — keep editing, multi-agent orchestration, PR-style diff review, builds, tests, and debugging in one fast window.

Its built-in agent system, **Flock**, plans a task, splits parallel work across specialist workers, runs your builds, tests, debugger, and browser, and hands you every edit to inspect hunk by hunk. Bring the AI you already pay for — sign in with Claude, ChatGPT, GitHub Copilot, Gemini, or any of 95+ providers, plug in an API key, or point at a local server. No dove account, no middleman, free and open source.

---

## Install

| OS | x86-64 (Intel/AMD) | ARM64 |
| --- | --- | --- |
| **Windows 10 and 11** | [Installer & portable zip](#windows) | [Build from source](#build-from-source) |
| **macOS 11 or newer** | [Build from source](#build-from-source) | [Homebrew & DMG](#macos) (Apple Silicon) |
| **Linux** | [Install script & AppImage](#linux) | [Install script & AppImage](#linux) |

Pre-built packages are published on the [latest release](https://github.com/doveide/dove/releases/latest). CI builds and tests all six targets from source on every change.

### macOS

Apple Silicon Macs, macOS 11 or newer:

```sh
brew install --cask doveide/tap/dove
```

Or download `dove-<version>-arm64.dmg` from [Releases](https://github.com/doveide/dove/releases), drag **dove** to Applications, and choose **dove › Install "dove" Command…** once for the `dove` CLI. If macOS says dove can't be opened, allow it under **System Settings › Privacy & Security**. Then open any folder with `dove .`.

### Windows

Windows 10 (1703 or newer) and 11, x64. Download `dove-<version>-x64-setup.exe` from [Releases](https://github.com/doveide/dove/releases) and run it. It installs dove for all users, puts `dove` on `PATH`, and upgrades older installs in place. Uninstall under **Settings › Apps › Installed apps**. On ARM64, [build from source](#build-from-source).

- **Save your work first:** the installer and uninstaller close a running dove without prompting to save.
- **"Windows protected your PC":** the installer isn't signed yet — choose **More info**, then **Run anyway**.
- **Silent install** (administrator prompt): `dove-<version>-x64-setup.exe /VERYSILENT /SUPPRESSMSGBOXES /NORESTART`
- **Portable:** `dove-<version>-x64.zip` contains standalone `dove.exe`. Open any folder with `dove .`.

### Linux

x86-64 (Ubuntu 22.04 or newer) and ARM64 (Ubuntu 24.04 or newer):

```sh
curl -fsSL https://raw.githubusercontent.com/doveide/dove/main/install.sh | sh
```

Installs to `~/.local` without `sudo` (`~/.local/bin/dove`, desktop entry, and icons) after verifying against the release's `SHA256SUMS`. Re-run to upgrade, append `| sh -s -- --uninstall` to remove, or set `DOVE_VERSION=0.1.2` for a specific release. For a standalone binary, download `dove-<version>-linux-<arch>.AppImage`, `chmod +x` it, and run it. dove uses the system's Vulkan driver and audio (ALSA).

> [!TIP]
> **First launch:** dove detects installed toolchains and environment keys on startup. Open **Settings › AI and models** (`Ctrl+,`) to connect a provider — environment variables like `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `GEMINI_API_KEY`, and `OPENROUTER_API_KEY` work automatically. To update later from any terminal, run `dove update` (or `--check` to check without installing), or use **Check for Updates…** in the Help/App menu, `Ctrl+K`, or the top-bar **Update** pill.

---

## Features

### 01 · Flock — An Agent Team, Not a Chat Box

Ask for a feature and the lead plans it, splits parallel work across specialist workers (each with its own role and model), and tracks every task on the **Agents** board across **Needs you**, **Working**, **Ready to review**, and **Done today**. Open any card to inspect its live transcript, tool steps, and spend — or step in to steer an agent mid-run.

Built-in **Guards** watch every run for stuck commands, oscillating edits, or weakened tests. Minimize dove while a team works and the floating desktop dock keeps each agent's progress ring, status, and cost at a glance.

<p align="center">
  <img src="assets/readme/agents.webp" alt="dove Agents view showing tasks across Working and Done today with the live multi-agent transcript drawer open on the right." width="100%">
</p>

### 02 · Flock Flows — Design Your Team as a Graph

Switch the Agents view to **Flows** to visually compose custom multi-agent teams. Drop triggers (**On task**, **On PR comment**, **On file save**, **On schedule**), **Agent** and **Team** nodes, decision gates (**Check**, **Ask me**), build/test/command steps (**Command**, **Run tests**, **Build**), and outputs (**Report to you**, **Open a pull request**) onto the canvas.

Assign a model, effort level, and tool set per node, draw `can ask` wires to control who can talk to whom, see an estimated cost per run in real time, or describe a workflow in plain English with **Build with AI**. Start from built-in templates and commit flows under `.dove/flows` to share them with your repo.

<p align="center">
  <img src="assets/readme/flows.webp" alt="Flock Flows visual editor displaying the Web app team graph with Lead, Server, Web, Tests, Reviewer, and Report nodes, model costs, and who-talks-to-whom wiring." width="100%">
</p>

### 03 · Changes — Review Every Edit Like a Pull Request

Every edit — yours and Flock's — lands in the three-column **Changes** view. Your working-tree files sit beside agent changes grouped by task, with full unified or split diffs and word-level highlights. Keep, undo, stage, or unstage by file, hunk, or line, leave inline review comments for an agent to answer with a fix, generate a commit message with **Write it**, and browse commit history, branches, and GitHub pull requests via `gh` right in the sidebar.

<p align="center">
  <img src="assets/readme/changes.webp" alt="dove Changes view showing modified files, unified diff with hunk staging, AI commit message button, and branch commit history." width="100%">
</p>

### 04 · Run, Test & Debug in One View

The **Run** view unifies detected build tasks (`cargo`, CMake, Ninja, Make, Go, npm), test execution, debugging, and background processes. Eight test runners (**cargo**, **go**, **pytest**, **jest**, **vitest**, **node**, **CTest**, and **dotnet**) report into one tree — click any failure to see **Expected** vs **Got**, jump straight to the failing line, or hand it off in one click with **Fix with AI**, **Give to Tester**, or **Debug this test**.

Need to inspect a crash? Both you and Flock share the same integrated DAP debugger (**lldb**, **CodeLLDB**, **Delve**, **debugpy**, **js-debug**, and **netcoredbg**) with breakpoints, call stacks, watches, and variables.

<p align="center">
  <img src="assets/readme/run.webp" alt="dove Run view showing cargo build/test/clippy tasks, 17 passed and 1 failed test in the tree, Expected vs Got assertion diff, and Fix with AI, Give to Tester, and Debug this test actions." width="100%">
</p>

### 05 · 95+ AI Providers, Zero Lock-In

Open **Settings › AI and models** (`Ctrl+,`) to connect any of **95+ providers** — Claude, ChatGPT, GitHub Copilot, Gemini, Cursor, OpenRouter, xAI, AWS Bedrock, Google Vertex, Ollama, LM Studio, llama.cpp, or any OpenAI-compatible endpoint. Star your go-to models, assign different models to Chat, Agents, inline Suggestions, and Titles, tune reasoning effort, set monthly spending budgets, and block sensitive files (`.env`, `*.pem`, `secrets/`) under **Never send these files**. Credentials stay encrypted locally on your machine.

<p align="center">
  <img src="assets/readme/providers.webp" alt="Settings › AI and models showing connected providers, 95-provider catalog note, starred models, per-role model pickers, and effort selector." width="100%">
</p>

### 06 · Native GPU Editor, Instant Navigation & Dark / Light Themes

Under the hood, dove is an editor first: Tree-sitter syntax highlighting, language servers for Rust, C/C++, Go, TypeScript, Python, and more (missing servers install in one click), completion, hover, go-to-definition, quick fixes, integrated terminals, and `Ctrl+K` to jump across files, tasks, and commands — or press `Tab` to send your query straight to AI. Switch between **Dark**, **Light**, or your OS theme anytime.

<table align="center" width="100%">
  <tr>
    <td width="50%" align="center">
      <img src="assets/readme/palette.webp" alt="Command Palette (Ctrl+K) searching files, tasks, commands, and Ask AI over the Code view." width="100%">
      <br>
      <sub><strong>Command Palette (<code>Ctrl+K</code>)</strong> — files, tasks, commands, and Ask AI in one place</sub>
    </td>
    <td width="50%" align="center">
      <img src="assets/readme/hero-light.webp" alt="dove Code view in the Light theme." width="100%">
      <br>
      <sub><strong>Light &amp; Dark themes</strong> — or match your system automatically</sub>
    </td>
  </tr>
</table>

---

## Also in the Box

| | |
| --- | --- |
| **Live Share** | Work with a teammate, each in your own dove with your own agents: see each other's changes, let the agents message one another, and spot predicted merge conflicts early. Start it from **Work with a teammate** on the Agents page and send the `dove://join/` link; peer to peer over QUIC (`iroh`), with no central account. |
| **Live Browser & Computer Use** | Agents drive a real Chromium with a live preview overlay (outlined targets, console, network) or drive native desktop apps with an explicit heads-up, visual outline, and instant `Esc` stop. |
| **Remote Projects (SSH & WSL)** | Keep multiple local, SSH, and WSL projects open in one window, each with its own layout, persistent daemon terminals, builds, and running agents. |
| **Profiler & Disassembly** | Record CPU profiles with `samply`, `pprof`, `py-spy`, and `dotnet-trace` into call trees and flame graphs; inspect source-mapped disassembly, loops, `llvm-mca`, and optimization remarks. |
| **MCP Servers & Local Voice** | Connect local or remote MCP servers (with OAuth sign-in) and dictate prompts to Flock using on-device speech-to-text powered by `transcribe.cpp`. |
| **`flock` CLI** | Run the exact same Flock agent runtime and flows straight from your terminal: `cargo run -p dove-agents --bin flock -- "add a --verbose flag" --cwd path/to/project`. |

Explore the full reference in [docs/features.md](docs/features.md) and shortcuts in [docs/features.md#keybindings](docs/features.md#keybindings).

---

## Build from Source

Requires the current stable Rust toolchain:

```sh
git clone https://github.com/doveide/dove
cd dove
make install          # macOS / Linux (or: cargo xtask install on any OS, including Windows)
```

To pull the latest commits and reinstall in one step later:

```sh
dove update           # works from any directory (or: make update / cargo xtask update)
```

`cargo xtask install` (which `make install` calls) builds a release binary and installs it natively for your OS:

- **macOS:** wraps `dove.app` in `/Applications` (or `~/Applications`), signs it with a persistent local self-signed certificate so permissions survive rebuilds, and links `dove` onto your `PATH`.
- **Linux:** atomically installs `dove`, `dove.desktop`, icons, and metainfo under `~/.local` (or `--prefix`).
- **Windows:** installs `dove.exe` (and `dove.pdb`) under `%LOCALAPPDATA%\Programs\dove`, adds it to user `PATH`, and creates a Start Menu shortcut.

When an older Dove install would shadow the new one on `PATH` (for example, a Windows installer copy in `C:\Program Files\dove`, a macOS Homebrew cask or duplicate `dove.app`, a Linux `install.sh` / AppImage symlink, or an older `cargo install` binary), `make install` removes it automatically (pass `--keep-existing` / `KEEP_EXISTING=1` to skip cleanup) and warns if anything else still shadows `PATH`.

Pass `--native` (`make install NATIVE=1`) to tune `transcribe.cpp` for your CPU, `--with-cli` (`WITH_CLI=1`) to also install `dove-ctl` and `flock`, or run `make uninstall` (`cargo xtask uninstall`) to remove it while keeping your settings and sessions.

<details>
<summary><strong>macOS</strong> — Xcode Command Line Tools + CMake</summary>

<br>

Install the Xcode Command Line Tools (`xcode-select --install`) and CMake, then run:

```sh
cargo run --release --locked -p dove -- .
```

The [macOS Cargo runner](tools/dev/macos-run.sh) launches `target/release/dove-dev.app`, a dev app bundle that lets macOS grant notification and microphone permissions. It signs the bundle with a self-signed certificate made for your Mac on the first run, so those permissions survive rebuilds.

</details>

<details>
<summary><strong>Windows</strong> — Visual Studio C++ workload + CMake</summary>

<br>

Install Visual Studio's C++ workload (MSVC and the Windows SDK, for `fxc.exe` and `rc.exe`) and CMake. On ARM64, also install LLVM and Ninja and follow the [ARM64 setup](CONTRIBUTING.md#build) before running Cargo in the same shell.

```powershell
cargo run --release --locked -p dove -- .
```

On x64, `target\release\dove.exe` needs no extra runtime. Copy it (and `dove.pdb`, for readable crash reports) anywhere, or [package it as an installer](tools/release/README.md#windows). Keep `TRANSCRIBE_CMAKE_ARGS="-DGGML_NATIVE=OFF"` (the `.cargo/config.toml` default) before building a binary to copy to another machine: otherwise `transcribe.cpp` is compiled for your CPU and can crash on another one ([#59](https://github.com/doveide/dove/issues/59)).

</details>

<details>
<summary><strong>Linux</strong> — Vulkan, ALSA & system build dependencies</summary>

<br>

Install the [Linux build dependencies](CONTRIBUTING.md#build) listed for Debian and Ubuntu, then run:

```sh
cargo run --release --locked -p dove -- .
```

</details>

---

## Repository

```text
crates/
  dove/              the desktop application (GPUI views, editor, shell, settings)
  dove-agent/        Flock runtime: turn loop, tools, sessions, subagents, guards, MCP client
  dove-agents/       Flock app integration and the `flock` CLI
  dove-agent-model/  Flock session and event model
  dove-llm/          95+ model providers, catalog, encrypted credential store
  dove-flow/         Flock flows: visual node graph, validation, templates, storage
  dove-terminal/     GPU terminal (alacritty_terminal + ConPTY / PTY)
  dove-git/          git status, staging, history, branches, sync
  dove-diff/         word-level unified and split diffs
  dove-review/       inline review threads
  dove-share/        peer-to-peer Live Share networking over iroh (QUIC)
  dove-lsp/          language-server client and one-click server installs
  dove-dap/          debug-adapter protocol client
  dove-build/        build-system detection and diagnostics
  dove-tests/        test runners and output parsers
  dove-disasm/       disassembly, debug info, loop analysis
  dove-profile/      CPU profiling: recording, call trees, flame graphs
  dove-remote/       SSH and WSL hosts, SFTP, persistent session daemon
  dove-voice/        microphone capture and local transcribe.cpp speech-to-text
  dove-home/         platform config and data paths
  dove-os/           unified OS abstractions for Windows, macOS, and Linux
  dove-ctl/          automation client for driving a running dove
vendor/              GPUI and gpui-component, patched for dove
tools/               release packaging, dev runners, and scripted UI captures
```

Read [docs/architecture.md](docs/architecture.md) for the internals and [docs/automation.md](docs/automation.md) for scripted UI testing.

---

## Community and Contributing

Say hi, ask questions, and share what you're building on **[Discord](https://discord.gg/doveai)**.

Pull requests are welcome from everyone — small fixes and big features alike. For large changes, open an issue or chat on Discord first. Report bugs and ideas in [GitHub Issues](https://github.com/doveide/dove/issues), and send security vulnerabilities via [a private security advisory](https://github.com/doveide/dove/security/advisories/new).

See [CONTRIBUTING.md](CONTRIBUTING.md) for platform build setups, CI checks, and PR guidelines. Before opening a pull request, run:

```sh
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

---

## License

dove is licensed under the [Apache License 2.0](LICENSE).

Third-party components retain their respective licenses: Inter and JetBrains Mono (SIL OFL 1.1, in `assets/fonts`), Simple Icons (CC0), Lucide (ISC), GPUI and gpui-component (Apache-2.0, in `vendor/`), and provider integrations adapted from MIT-licensed code (see [crates/dove-llm/THIRD_PARTY.md](crates/dove-llm/THIRD_PARTY.md)).
