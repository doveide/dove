# Architecture

How the repository is laid out. The [README](../README.md) has the overview.

```
crates/
  dove/            the app (binary)
    theme.rs       every colour, radius, spacing and font token for Dark and Light; file-type
                   icon table; derives the gpui-component theme and the terminal palette
    motion.rs      the Pace setting, spring presets, staggering and FLIP helpers
    settings.rs    sparse user preferences (settings.json) and layout files
    settings/      every setting the Settings page shows (registry.rs), their layered values from
                   settings.json and .dove/settings.json with background writes (store.rs), and
                   ephemeral UI/session state in <data>/dove/state.json (state.rs)
    shell/         the window's frame: the top bar above every view (top_bar.rs), the status
                   bar below it (status_bar.rs) and the popups their items open (popups/)
    pages/         the Agents, Changes, Run and Settings views, each one page that fills its
                   view's dock; flows/ is the Flows page; binary/ is the Binary view, below
    binary/        the Binary view's model: one session per project (session.rs: the open
                   binaries and their engine clients, the place, Back/Forward stops, member
                   images of packages), the whole-file analysis (analysis.rs), files that
                   changed on disk (changed.rs), what Dove learns of a binary (learn/: names,
                   types, comments and bookmarks agents add waiting for you, Keep and Undo,
                   the notes file in the project's .dove/binary, and the tasks' debugger
                   calls, whose session the view follows: the engine keeps one connection
                   per binary for the view and the agents) and the agents' binary_show tool
                   (agent.rs)
    pages/binary/  the Binary view on its own dock (workspace/binary_layout.rs): the sidebar
                   (sidebar/), documents as editor tabs (document.rs: functions in C,
                   Assembly or Graph, Overview, types, classes, IR, diagnostics, library
                   functions, comparisons, package pages), the bottom panel's tabs (bottom.rs)
                   and each surface (code/, assembly/, graph/, references/, flow.rs,
                   emulate/, debug/, patch/, types/, class/, compare/, libraries/, package/,
                   states/ for files it can't read, packed or stopped)
    kit/           the redesign's shared pieces: buttons, badges, keys, segmented controls,
                   rings, step bars, role marks and surfaces
    chrome/        navigation chrome, fed plain data + actions:
      top_strip.rs     window dragging and caption buttons, which the top bar uses
      flight_bar.rs    All projects' floating bar: block chips, the agent stack and Ctrl K's input
      quick_fix.rs     the quick-fix popover under a squiggle: server fixes, explain with the agent
      nest.rs          the nest overview of every block as cards
      agent_stack.rs   a stack of running agents' logos (shared agent UI helpers)
      agents_manager.rs  the agents manager sheet: the session tree and the selected agent's details
    projects/      several projects per window: the window's shell keeping a workspace per open
                   project (mod.rs), the project picker under the top bar's project chip
                   (picker.rs), toasts (toasts.rs), All projects (dashboard.rs), live statuses
                   (status.rs), `git clone` (clone.rs), and the open set, recents and picker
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
                   run following its Flock session); pages/changes/pull.rs shows its run
    changes/       change sets: what is compared (an agent's edits, a held change, git) as one
                   model the diff surface reads
    views.rs       a project's views: Code, Agents, Changes and Run, and the full-window Flow,
                   Profiler and Orchestration layouts, which view a pane belongs to, switching
                   and closing
    workspace.rs   one project's views (a dock each), the chrome and overlays around them, pane
                   commands, layout persistence
    github/        pull requests through `gh api` (inbox, a PR's files and review threads,
                   reply, resolve, submit a review) with parsers tested on recorded answers, and
                   what dove keeps of them beside the repository (last seen, unsent comments)
    palette.rs     Ctrl K: the command field's dropdown (files, symbols, tasks, settings,
                   commands, asking AI)
    first_run/     the first run: Flock's card and sign-in, MCP sharing, languages, theme,
                   pace, keymap presets, VS Code import, cloning; its step state machine
    system_permissions/  the macOS permissions Dove uses: their live statuses (checked as a
                   window becomes active), each row's chip and button, Settings › Permissions'
                   and the first launch's rows, and the toasts that point at one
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
    project.rs     opened folder: file index, git state polling, notices; the index follows files
                   that come and go on disk (project/disk.rs: the watcher and what it reports)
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
  dove-config/     GPUI-free configuration engine: JSONC parsing and tree-sitter surgical editing,
                   per-field validation diagnostics, in-memory versioned migrations, layered merge
                   (User, OS, Project, Language), Draft 2019-09 JSON Schema generation, and global
                   OS file watching (`notify`) with fine-grained key diffs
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
  dove-binary/     binary analysis: the vendored Zword engine run inside dove, one server per
                   project (its import roots) sharing one store, on its own Tokio runtime; MCP
                   clients over in-memory streams (the Binary view's, every tool; the agents',
                   Zword's compact set); the inbox for files opened from outside a project;
                   recognising executables; analysis workers are dove itself started with
                   `--binary-worker` (worker.rs, the first thing `main` checks); wire/ turns
                   each engine tool's reply into typed rows (tested on recorded and
                   hand-written replies); patched copies written where the user picks, and
                   library signature sets built from the installed MSVC and SDK .libs
                   (libsets.rs)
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
  dove-os/         every operating-system primitive dove uses (processes, windows, the desktop,
                   notifications, tray, badge, trash, open, shells, IPC, privacy permissions): one API, with a
                   Windows, a macOS and a Linux implementation of each
assets/            brand images and .ico, bundled Inter + JetBrains Mono, file-type SVGs, provider marks
vendor/            patched copies of dependencies (see vendor/README.md): gpui-pre, gpui-component,
                   and zword, whose MCP server is compiled into its library for dove-binary
```

Views read only `theme::tokens(cx)` and animate through `motion`; chrome is separate from
panes; all icons are SVG (Lucide via gpui-component, Simple Icons for file types). The window
is opaque and nothing in it blurs what is behind it, and every overlay
(Ctrl K, the top bar's and the status bar's popups, nest, agents manager) is an
absolutely positioned layer in `Workspace::render`, because the dock has no floating panes.

Third-party assets: Inter and JetBrains Mono (SIL OFL 1.1, licences in `assets/fonts`),
Simple Icons (CC0), Lucide (ISC, via gpui-component).

