# Architecture

How the repository is laid out. The [README](../README.md) has the overview.

```
crates/
  dove/            the app (binary)
    theme.rs       every colour, radius, spacing and font token for Dusk and Ivory; file-type
                   icon table; derives the gpui-component theme and the terminal palette
    motion.rs      the Pace setting, spring presets, staggering and FLIP helpers
    settings.rs    settings.json (theme, pace, material, navigation) and layout files
    chrome/        navigation chrome, fed plain data + actions:
      top_strip.rs     dove mark and its menu, breadcrumb path, layout buttons, bell, caption buttons
      path_popover.rs  folder browser under a path crumb
      flight_bar.rs    the floating bar: block chips, the agent stack and the flight sheet's input
      quick_fix.rs     the quick-fix popover under a squiggle: server fixes, explain with the agent
      dock_menu.rs     a chip's menu: the block's tabs, recent files, block actions
      nest.rs          the nest overview of every block as cards
      agent_stack.rs   the bar's stack of running agents (shared agent UI helpers)
      agents_popover.rs  the running-agents popover over the stack
      agents_manager.rs  the agents manager sheet: the session tree and the selected agent's details
    projects/      several projects per window: the window's shell keeping a workspace per open
                   project (mod.rs), the top strip's pills, peek and toasts (pills.rs), the
                   Projects sheet (sheet.rs), All projects (dashboard.rs), live statuses
                   (status.rs), `git clone` (clone.rs), and the open set, recents and sheet
                   ordering as plain data (model.rs)
    panes/         dockable blocks: explorer, file (editor + markdown + images), terminal, git, agent, watch
                   (an agent's changes, live), build, problems, tests (test explorer and result
                   pane), welcome, flow (the Flow board and
                   its card pane: git, TODO.md and gh sources, transitions), pull_requests (the
                   Pull requests block and a PR's threads and drafts in Changes), debug (the Debug
                   pane, debug console, toolbar, breakpoint gutter and inline values),
                   changes_view (the Changes pane) on diff_surface (the complete diff as rows:
                   the row model, the element that draws it, headers and fold rows);
                   skin.rs draws them as islands with dove's headers, tabs and dividers
    pr_flock/      Flock on pull requests: the Open pull request sheet (sheet.rs), the
                   description written from a run (describe.rs), and addressing a review
                   (jobs.rs: threads as jobs, the brief, commit, push then reply; run.rs: the
                   run following its Flock session); panes/agent/review.rs draws its card
    changes/       change sets: what is compared (an agent's edits, a held change, git) as one
                   model the diff surface reads
    views.rs       a project's views: Code and the full-window Git, Flow, Profiler and
                   Orchestration layouts, which view a pane belongs to, switching and closing
    workspace.rs   one project's views (a dock each), the chrome and overlays around them, pane
                   commands, layout persistence
    github/        pull requests through `gh api` (inbox, a PR's files and review threads,
                   reply, resolve, submit a review) with parsers tested on recorded answers, and
                   what dove keeps of them beside the repository (last seen, unsent comments)
    palette.rs     the flight sheet (command palette and file finder)
    settings_sheet.rs  the settings sheet (Appearance, Navigation, Desktop dock, Permissions,
                   Toolchains, Providers, Models & roles, Live Share, MCP)
    permissions/   macOS permissions: which dove lists and what each row shows (model.rs), the
                   checks and prompts (macos.rs), the shared row (view.rs),
                   Settings → Permissions (page.rs) and the toasts that point at one (notice.rs)
    first_run/     the first run: Flock's card and sign-in, MCP sharing, languages, theme,
                   pace, keymap presets, VS Code import, cloning; its step state machine
    desktop_dock/  the desktop dock: its window and drag (view.rs), snap geometry (snap.rs),
                   rows and toast events (model.rs), snap guides (overlay.rs), the Win32 side
                   (platform.rs) and Settings → Desktop dock (page.rs)
    browser_live/  the floating live view of agents' browser sessions (mod.rs) and what it shows,
                   from the session's events alone (model.rs)
    agents.rs      the agent store: Flock's readiness, running sessions and their transcripts, MCP servers
    toolchains.rs  detection of compilers, build tools, language servers and debuggers
    lsp.rs         language servers per language and project: document sync, editor providers,
                   diagnostics into the problems store, workspace edits
    win_icon.rs    taskbar icon that follows the Windows light/dark theme
    project.rs     opened folder: file index, git state polling, notices
    remote/        remote hosts in the UI: the host pill and switcher, daemon-backed terminals on
                   any host, SFTP file access for the explorer and file panes, the reconnect toast
    live_share/    Live Share, the app's side: the session service (one at a time, an app global:
                   events to the team and the bridge, approvals, handles), publishing this dove's
                   work (work.rs: dove-git's work state as the wire's), the health check
                   (health.rs), the join overlay (join.rs) and the Team block (panel.rs)
    actions.rs     actions, key bindings, palette command table
    app_menu.rs    the menus (File … Help), one list: the system's menu bar on macOS, elsewhere
                   submenus of the dove mark's menu, after the places visited most
    history.rs     Back and Forward through the files that were in front
  dove-terminal/   TerminalView: alacritty_terminal + PTY, rendered with GPUI
  dove-remote/     ssh_config and `wsl -l -v` parsing, host keys and latency probes, the SFTP
                   pool (russh / `ssh -s sftp`), and the persistence daemon (PTYs, scrollback,
                   attach/detach protocol)
  dove-share/      Live Share networking over iroh: identities, the host's link, admission,
                   peer-to-peer sessions (a star through the host) carrying JSON payloads,
                   reconnects; its own small Tokio runtime behind a synchronous API
  dove-git/        libgit2 status, stage/unstage, commit, buffer-vs-index diff; the commit
                   graph's lane layout, the log, line-level patches for `git apply`, stack
                   detection, restack and submit (git CLI and `gh`)
  dove-build/      build-system detection, build/check/test runs as child processes, diagnostic
                   parsers (cargo JSON, gcc/clang, MSVC/tsc, CMake, Go, eslint), ANSI colours
  dove-tests/      test runners behind one trait (cargo, go, CTest, pytest, vitest, jest,
                   node --test, dotnet, custom commands): detection, discovery, streamed runs,
                   output parsers (libtest, test2json, CTest, TAP, JUnit, TRX, jest/vitest JSON)
  dove-lsp/        language-server client: JSON-RPC over stdio, document sync, hover, definition,
                   completion, code actions, applyEdit; supervised with restart-on-crash backoff
  dove-dap/        Debug Adapter Protocol client: framing, request/response matching, sessions;
                   the adapter registry, detection and on-demand installs; launch configurations
                   from build targets and launch.json; the attach picker's process list
  dove-disasm/     binaries (PE/ELF/Mach-O), DWARF/PDB lines, llvm-objdump parsing, basic blocks
                   and loops, jump lanes, llvm-mca, LLVM IR and opt remarks, LLVM tool installs
  dove-agents/     Flock as the app runs it (sessions, credentials, MCP sign-in), MCP servers
                   found in other tools' configs; the `flock` CLI (src/bin/flock.rs)
  dove-agent-model/ Flock's session model (re-exported by dove-agents)
  dove-llm/        Flock's LLM access: providers, model catalog and role tiers, credentials
  dove-agent/      Flock's runtime: turn loop, tools, SQLite sessions, subagents and roles,
                   MCP client; team/ is Live Share's agent side: the wire payloads, the team
                   as this dove sees it (state.rs), the test merge predicting conflicts
                   (predict.rs) and teammates' agents on the Flock bus (bridge.rs)
  dove-flow/       Flock flows: the node graph a user designs for Flock (types and .dove-flow format,
                   ports and wires, validation, the built-in default flow, templates, the per-user store)
assets/            brand images and .ico, bundled Inter + JetBrains Mono, file-type SVGs, provider marks
```

Views read only `theme::tokens(cx)` and animate through `motion`; chrome is separate from
panes; all icons are SVG (Lucide via gpui-component, Simple Icons for file types). The window
uses `WindowBackgroundAppearance::Blurred` for the Glass and Clear materials (never on Windows 10:
`Material::on_this_system` makes it Solid there and Settings holds the row), and every overlay
(flight sheet, dock menu, path popover, agents popover, nest, settings, agents manager) is an
absolutely positioned layer in `Workspace::render`, because the dock has no floating panes.

Third-party assets: Inter and JetBrains Mono (SIL OFL 1.1, licences in `assets/fonts`),
Simple Icons (CC0), Lucide (ISC, via gpui-component).

