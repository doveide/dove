# Features

A reference of what dove does, block by block. The [README](../README.md) has the overview.

- **Guards** — rules that step in while agents work: pattern guards (regex or ast-grep over
  what the agent writes, streamed), behaviour guards (the same call bringing the same result
  back, the same failure with nothing changed between, edits going back and forth, no
  progress, spend spikes, weakened tests, edits out of scope; DeepSeek's pack adds a nudge, at
  most every 30 steps, when the work left a plan item still `doing`) and judge guards (a light
  model checks a candidate call). Each climbs a ladder for the same thing seen again: nudge,
  rewind before the call runs, pause and ask. **When a guard would pause** (Settings › Agents ›
  Guards, `agents.guards.pauseMode` / `pauseTimeoutSecs`): **Continue after 30 s** (default —
  shows a live countdown and continues on its own if nobody answers, recording auto-continues
  separately from user answers), **Wait** (holds until you answer), or **Never pause**
  (downgrades `pause` rungs to `nudge` so the agent keeps running with the guard's reminder).
  Guard pause cards (in the chat and Needs you panel) and `Guard` steps in the work log expand
  with a **Details** dropdown showing what triggered the guard (the repeated command or tool
  arguments, matched pattern excerpt and file path, or judge verdict, plus the rule description,
  any correction sent, and co-fired guards).
  Sources: built-in packs, `.dove/guards/*.md` and your
  personal folder; a guard saved meanwhile applies from the next
  prompt. Settings › Agents › Guards (packs, files, editor with live test, stats,
  latest firings with "This was wrong"), flow-node Guards sections. **Backtest**: the guard
  editor's "Backtest on my chats" (and `flock guards backtest GUARD [--sessions N] [--days N]
  [--project] [--json]`) replays a guard over your saved chats and their Flock workers without
  calling a model: where it would have fired, what it would have done ("would have fired 7×
  in 30 chats · ~$4 saved": a pause saves the rest of the loop it stops, a nudge the retries
  that repeated the failure, a rewind the call and its undoing), each hit open to its context
  and markable helpful / false alarm (counted in the guard's stats). **Learned guards**: when
  you deny a call and say why (type while it waits), throw an agent's edit away (Changes ›
  Discard, `git restore`) before your next message, write "don't / stop / never / instead of"
  about something it did, or say the same thing twice, `@smol` (`guards.learnModel`) drafts
  a guard; it must parse, fire on the step you corrected and not fire across your recent
  chats before it shows under Settings › Agents › Guards › Suggested with Save to project / Save
  personal / Edit / Dismiss. Its cost counts in the chat's spend;
  nothing is saved without your click; a dismissed suggestion never comes back for the same
  correction. Off: Settings › Agents › Guards › Learn from my corrections (`guards.learn: false`).
- **Docking shell** — gpui-component `DockArea` drawn as rounded islands with a gap between
  them: centre tabs plus left/right/bottom docks, drag tabs to split or re-tab, resize,
  maximize a pane (Shift+Esc), per-folder layout persistence (a layout an older dove saved is
  kept beside the new one as `<name>.v1.json`, and the files it had open open again on the
  default layout). Pane headers show the pane's
  details: cursor position, diff count, terminal size, branch and change count. **Every pane
  closes**, however alone (a dock's last pane, the centre's last): the tab's ✕, the header's
  ✕ and ⋯ Close, the bottom bar's block menu, Ctrl+W and the palette's Close file /
  Close pane all close through one path, after the pane's own question (unsaved changes, a
  working agent). A dock left without panes goes; with nothing left the window is empty (one
  muted line: "Empty. Add a block from the dock or Ctrl+K."), nothing is put back, and an
  empty layout is restored empty. A block opened or a tab dropped there takes the centre.
  The agents panel sits on the right, on the left or in the editor area, where it is a tab
  like a file's and can be split and dragged: the Move button in its header and Layout › pick
  the place, and so does dragging its header (or its tab) to the left or right side or into the
  editor area, which shows where it will land; Esc, or letting go anywhere else, leaves it where
  it was. The header doesn't drag while the panel is maximized or slides over the editor from its
  rail. It stays there when it is hidden and shown, in a narrow window, and after a restart.
  The docks follow the window: in a window smaller than the design's 1440 × 900 the sidebar,
  the agents panel and the bottom panel take their share of it (down to 200, 280 and 160 px)
  instead of their design sizes; a dock you drag keeps its share of the window as it resizes
  and after a restart, and a sidebar or agents panel you hide comes back as wide as it was.
  Narrower still, the sidebar and the agents panel become rails (see Narrow windows).
  Maximize in the agents panel's header (or a key of your own for "Maximize the Agents panel")
  gives the chat the whole code view, until you press it again or open a file, the sidebar or
  the bottom panel; hidden and shown, or after a restart, it is still maximized.
- **Views** — each project has a code view (the layout above, saved per folder) and
  full-window views: the top bar's **Agents**, **Changes** (one page, below) and **Run**
  (Ctrl+2…4; Ctrl+1 is Code), and, from Ctrl K, **Flow** (the board and its card pane),
  **Profiler** (Profile, Top functions and Source) and **Orchestration** (the latest run's
  lead, Workers and Needs you). Each view keeps its own live dock, so switching never reloads
  a pane, and the switch cross-fades at the Pace setting. A tool view opens in its frame's
  arrangement with no side docks; Esc (in a pane with no use for it), the view's shortcut
  again or the palette's "Show code view" go back to Code.
  Opening a file, a terminal or an agent's chat from a tool view does it in the code
  view; closing a view's last pane closes the view. Tool views aren't saved: they are built
  again the next time they open.
- **Top bar** — the dove mark, the project chip, the four views (Code, Agents, Changes, Run)
  with what waits in them, the command field ("Search files, run a command, or ask AI",
  Ctrl+K), the branch chip, the notification bell, the settings gear and the window's buttons;
  its empty space drags the window. Clicking the mark opens dove's menu: the places visited
  most, then (on Windows and Linux, where there's no menu bar) File … Help as submenus; an
  item shows its shortcut and is greyed where it doesn't apply.
- **Status bar** — the branch and what isn't pushed, the problems, the agents working, paused
  and waiting on you, what needs you and the agents working in other projects ("3 working in
  other projects", which opens the projects list), then the active file's line and column,
  indentation, encoding and language. Each item opens a popup upward from it.
- **Projects** — several projects open in one window, each a live workspace of its own: its
  dock layout, terminals, builds and agent blocks keep running while another project is shown,
  and switching is instant. The top bar's **project chip** opens the **project picker**
  (Ctrl+Shift+Space) under it: a search field, the open projects (this window's marked) and
  the recent ones, each with what its agents need, then Open folder…, Clone a repository…
  and New window (Alt+1…9 inside it show the Nth open project). An open project's row has an X
  that closes it, in whichever window it is open; its agents keep running. When they don't all
  fit in the window, the projects scroll and the rest stays in view. A toast with Switch says when
  an agent in another project finishes or needs you. **All projects** shows every project
  live: approvals, agents' rings and progress, a finished agent's changes to review, recent
  agent activity, builds, tests and spend, as Live / Grid / List. It uses the same top bar
  as the project views. Choose a view tab to open it in the current project, or use
  **Back to project** (Esc) to return to the last view. **Running agents** and **Project notices**
  are in the dashboard header; the top-bar bell still opens the global inbox. The open projects
  and the shown one are restored on launch, every window's (settings from before projects open their
  last folder); each keeps its own layout file. Ctrl+O opens a folder as a new project.
- **Ctrl K** — the command field's dropdown under the top bar. Just opened, it lists what
  needs you (an agent's request, with Allow), where you were and what you run often. Typing
  a name lists what matches, grouped: files, the project's symbols, tasks, settings and
  commands, under a first row that asks AI about it (Tab); a sentence offers to start a task
  with it or to ask in the chat you're in, and lists the commands that say it. A first
  character narrows it down: `?` lists them, `>` the commands, `@` the symbols of this file or
  the whole project, `:` goes to a line, `#` lists tasks, flows and runs. Files an agent, the
  terminal or git makes or removes are found (or no longer listed) a moment later, without
  opening the project again.
- **Agents** (`crates/dove-agents`) — dove runs one agent, **Flock**, its own. Each session is
  an agent block (transcript, tool cards with the first rows of each edit's change and Show
  full, plan, inline approvals, a composer to prompt, steer or stop). The status bar's
  **Agents** item shows the agents working, paused and waiting on you, and its popup lists
  them (or the requests waiting, when there are any); the **agents manager** shows every
  session as a tree with its workers, the selected agent's task, model, usage and lineage.
  **Pause all** (the popup's footer, a task's Plan card, ⋯ on its board card, the tray) holds
  every agent of the tasks at work before its next step, until Resume; the popup's footer
  pauses the project it lists and says so ("Pause all in dove"), the tray's every project.
  The status bar then says "1 paused" rather than "1 agent working", the popup marks each
  paused agent and its footer becomes **Resume all in dove**, the task's board card stays in
  Working reading "Paused by you" with Resume (its agents "paused · by you"), and its chat's
  log stops its clock ("Paused after 13m 21s") over a "Paused by you" card with Resume.
- **Flock** (`crates/dove-agent`, `crates/dove-llm`) — the lead agent works alone by default and
  starts agents with `task` only for independent parts worth running in parallel or a broad
  search: `worker` (implements, with the core tools: read, edit, shell, build, web; its listed
  `task` is refused when called), `runner`
  (read-only lookups) and `reviewer` (judges a change), plus your own definitions in
  `.flock/agents/*.md` or `%APPDATA%\dove\agent\agents`. In the built-in flow `task` declines a
  review agent (a `reviewer`, or one named to review, probe or audit) unless the user asked for a
  review or the change is large or risky (8+ changed existing files, 400+ changed lines, or a
  security-sensitive path); the lead checks its own work instead. Every agent's request starts
  with the lead's static and project prompt blocks, byte for byte, so a new agent's first
  request reads the lead's prompt cache. Settings live in
  `%APPDATA%\dove\agent\config.json`: `roles` (`lead`/`worker`/`runner`/`reviewer` → a model
  such as `anthropic/claude-haiku-5-5`), `routing` (`inherit`, the default: every agent runs on
  its parent's model unless its role is assigned; `mixed`: unassigned roles take the newest
  strong/mid/light model of the family you're signed in to, e.g. Opus/Sonnet/Haiku, and the lead
  picks roles by difficulty), `thinking`, `approvals` (`mode`: `yolo`/`write`/`ask`, `tools`),
  `compaction` and `tools.editMode` (`anchored`, the default: the `edit` tool leads with
  line-numbered patches; `replace`: it leads with exact-text replacement, which smaller models
  handle better; both are accepted either way; it applies to agents started afterwards). Running agents
  pick changes up on their next turn (approvals from the next
  tool call, thinking from the next request unless the session set its own, roles and routing for
  agents spawned afterwards); the prompt prefix never changes. Without a model choice the lead runs on the newest Opus (or the strongest
  model of your provider).
  Remote MCP servers that need OAuth (they answer 401) show "needs sign-in"; signing in runs the
  MCP authorization flow (protected-resource and server metadata discovery, a server without
  S256 PKCE is refused, dynamic client registration, PKCE in the browser), stores the login
  encrypted in `auth.db` and refreshes it. Servers are read from `mcp.json` (dove's agent dir,
  then the project's `mcp.json`/`.mcp.json`; the first definition of a name wins). dove's files
  take `${VAR}` / `${VAR:-default}` placeholders. `"type": "sse"` (or a URL that refuses streamable HTTP)
  uses the older HTTP+SSE transport. A local (stdio) server defined by a project file runs only
  after you allow its command line for that project in Settings › Tools and MCP servers or on the
  chat's card, both of which show the whole line; if the line changed since it was shown, nothing is
  allowed and the new line shows to look at again (remembered in
  `mcp-trust.json` in dove's agent dir). Local servers run in a Job Object on Windows (their own
  process group elsewhere), so their child processes end with them. A server that drops is
  reconnected when a call needs it or Settings › Tools and MCP servers opens (no background timer; a random wait of
  up to 250 ms doubling to 30 s between failed attempts). A local server that exits within 3 s of
  starting three times in a row is shown as failing, with its last error line, until you press
  Retry or change its config.
  MCP tools are frozen when a session's first request is built (servers get up to 3 s), so the
  prompt prefix stays cacheable. When their schemas exceed 3 % of the model's context window
  (estimated in tokens; at least 2k, at most 15k, 6k when the window is unknown) they are
  *deferred*: the prompt carries a compact routing table and agents use `mcp_search`,
  `mcp_describe` and `mcp_call`. A server that connects later is announced in the conversation.
  Agent definitions can opt out with `mcp: false` (the bundled `runner` and `reviewer` do).
  A call of a tool that may change things reads the text files in the project that its arguments
  name (`path`, `paths`, `source`, `destination`, …) before it runs and after: each one it
  changed is the call's edit, counted in the turn's changed files, marked in Files and known to
  Review, Undo and Retry's put back, like the `edit` tool's.
  Tool names are `mcp__<server>_<tool>`; a name over 64 characters keeps its first 55 and ends in
  `_` plus 8 base-36 digits of the full name's XXH64 (this suffix changed in this release:
  approval rules naming such a long tool must be saved again).
  - **Core and on-demand tools** — every request lists an agent's core tools only: `read`,
    `edit`, `write`, `search`, `files`, `bash`, `plan`, `task` (`ask` for the lead, `yield` for
    subagents), plus `tools` (lists the others with their purpose, finds them by `query`, shows
    their parameters by `names`) and `tool` (runs one: `{"name": "browser", "args": {…}}`). The
    system prompt names each on-demand tool in one line. The split is made when an agent's tools
    are built, from its flow and role only, so its list never changes during a session; Flock's
    coordination tools are listed when a user's flow wires agents together, on demand otherwise.
    A `tool` call is approved, guarded, scheduled and shown as the tool it runs; calling an
    on-demand tool by its own name works too, and a call that misses a required argument gets
    that tool's parameters back. The first time an agent runs an on-demand tool through `tool`
    without having read it with `tools`, the result brings the tool's description and argument
    names along, once (`browser`'s `steps`, say). `tool` runs any tool the agent has: a listed one (`read`),
    `tools` itself (`{"name": "tools", "args": {"names": [...]}}`), and a `tool` call wrapped in
    another, so a call by the wrong route does what it asks instead of failing in a loop.
  - **Tool friction** — `write` replaces a file the session created (itself or with one of its
    commands), read or edited without a `version` (one never seen, or changed by someone else
    since, still needs it, and the refusal says which);
    an `edit` whose `old` equals `new` changes nothing and says so instead of failing; `service`
    infers its `op` from its fields and names a started service after its program when `name` is
    left out; `bash` with a `cwd` that doesn't exist names the nearest folder that does; `plan`
    takes common status words (`in_progress`, `pending`, `completed`, `cancelled`, …); `read`
    of an `artifact://` id copied with a trailing `;`, `.log` or `:10-20` still reads it. Each
    session has its own temp folder (`TMPDIR`, `TMP`, `TEMP`, and `/tmp` in Git Bash and in tool
    paths, where `$TMPDIR/…` works too), deleted when it ends; the prompt sends scratch scripts and
    test data there, and writing in it is never out of scope nor asks for approval. On Windows a
    command that started 200 processes or more, using 50 ms of CPU or less each (a shell loop
    starting `date` per item), gets a note, on a timeout too, to do per-item work inside one
    program. A test or
    build command (`cargo test`, `pytest`, `npm test`, `go test`, `ctest`, …) that is the whole
    command line and passes with 25 lines or more comes back as its summary lines (counts,
    timing) with the full log saved; a failing one is shown as before. One inside a longer line
    (a pipe, `&&`, `;`) gets a `[check: …]` line with its own exit status, and a check run again
    on files unchanged since its last run says so. Writes and edits of different files in one
    step run at once. A failed command that printed `No module named <x>` while it ran outside
    the project (another folder, or a `cd` in the line), where `<x>` is the project's package
    (`<x>/` or `src/<x>/`), says to run it from the project or install it (`pip install -e .`).
    Tool-call arguments that aren't valid JSON are repaired before anything runs when a
    conservative fix makes them parse and fit the tool's schema (a `"` left unescaped inside a
    string, a raw line break or tab in one, a trailing comma, a last string or brackets left open,
    arguments sent as a JSON string); the call is kept repaired and the session records a
    `dove_args_repaired` entry with what was fixed. Otherwise a multi-file `write` writes every
    entry that parsed (each broken one repaired on its own if it can be) and says which broke and
    where; any other call's error gives the character where the JSON breaks and the text around it.
  - **Fewer steps** — `write` takes several files in one call (`files: [{path, content}, …]`):
    each is checked as a single write is, one approval covers the call, and the result says per
    file what was written or why not. A session's first message opens with a digest of the
    project as it was then (git branch, manifests with their names, scripts and test commands,
    the toolchains they need found on `PATH` or not, files two levels down without hidden, ignored,
    build and dependency folders), kept under 1.5k tokens by taking the most telling items
    first; an empty folder is one line (and its toolchains, below). It is in the message, not the system prompt, so the
    cached system block stays the same for every project; agents handed an assignment don't
    get one. On OpenAI-style chat providers the project's and the agent's own system blocks
    lead that first message too (then the digest, then the user's text), so the system message
    and the tools after it are the same bytes for every project; Anthropic caches the shared
    system block on its own. When a step that writes one file follows a step that only wrote others, its result
    notes once a turn that independent files can go in one step. An empty folder's digest also
    lists the toolchains installed for the common stacks with their versions (cargo, Python with
    or without pytest, node, npm, cmake, ninja, g++, clang++, the Visual Studio with C++ that cmake
    picks, go, dotnet, java) and the ones not found: looked up side by side once per process (3 s
    a program at most), started when a new session opens in an empty folder.
  - **Attachments and images** — a message can carry files: images go to the model as image
    blocks (Anthropic, OpenAI Responses and Chat, Gemini; a text-only model gets a placeholder),
    other files as a path mention it can `read`. `read` of a PNG, JPEG, GIF
    or WebP returns the image to the model; `show_image(path, caption?)` shows an image file in
    the chat (an image card) without sending it to the model. The IDE gives the lead a
    `screenshot` tool (`target`: `window`, `pane:<title>` or `region`) that captures dove's own
    window to `%APPDATA%\dove\agent\screenshots\<target>-<HHMMSS>.png`, shows it in the chat and lets the
    model see it (on Windows, macOS and Linux under X11; under Wayland, which lets no app
    capture a window, the lead has no `screenshot` tool). Shown images and attachments come
    back when a session is resumed. A picture you send shows whole in your message and grows
    and shrinks with the chat's width (at most 640 × 420 px); several show as a grid.
    An image goes to the model at most 1568 px on its long side and about 1.15 megapixels
    (what providers scale it to anyway; the file and the chat
    keep it whole, and the result says the size the model sees). When a provider still refuses
    an image as too large (a request with many images allows smaller ones), Flock makes the
    conversation's images smaller, says so in one notice and sends the request again; refused
    again, it replaces the older images with a note and tries once more, and only then fails
    the turn, saying why and keeping the work.
  - **Code you send** — hover › Ask Flock, a problem's Explain and Ask about the selection
    send the question with its code (the language server's declaration, the lines around
    it) as markdown fences, unchanged for the model; the prompt card shows the question as
    selectable markdown (drag and Cmd/Ctrl+C, like the agent's answers) with `path:line` as
    file chips that open there, a Copy on hover that copies what you wrote (without the code
    sent along), and the code folded into chips under it. The chips come from the message's
    text, so a resumed or restored chat shows them too; other fenced blocks in a message draw
    as code blocks.
  - **A real browser** — `browser` drives Chrome or Edge (else `DOVE_BROWSER`) over the DevTools
    protocol with a throwaway profile in the temp folder (never the user's; removed when the
    browser quits, or by the next start after dove exited without closing it; the browser's
    processes die with dove's), headless unless `open` asks for `headed` (headless draws on the
    CPU, WebGL too, so a GPU that is slow to start never holds the browser up). One tool with an `op`: `open`
    (a URL or a local file), `navigate`, `back`, `reload`, `snapshot` (the accessibility tree with
    `[ref=eN]` refs that stay valid while the document lives), `screenshot` (viewport, full page
    or one element, shown in the chat and seen by the model), `click`/`type`/`press`/`select`
    (real mouse, key and text input) and `scroll` by ref, CSS selector or role+name, `wait` (a
    visible selector, text, or network idle), `eval`, `text` (the page's visible text, or an
    element's), `console` and `network` (messages, page errors, failed and slow requests since the
    last look), `tabs` and `close`. `steps` runs several ops in one call, in order, and returns one
    result (each step's output under its number, screenshots as they came); it stops at the first
    failure and adds the page as it was then, so a UI check (open, wait, click, read) is one model
    step. `click`, `type`, `press` and `select` end with what they changed on the page once the
    requests they started settle (1.5 s at most): the snapshot lines that appeared, with their refs,
    and went (a list drawn again under new refs counts as unchanged; 30 lines at most), the address
    it had before when it changed, and the console errors it logged, or that nothing changed; so a
    `snapshot` after each action isn't needed. Each agent has its own browser, kept across turns until its last tab closes or the
    agent ends; dialogs are accepted and logged, pages a tab opens become tabs. Clicking,
    typing, keys, `select` and `eval` are `exec` (they ask under `approvals.mode: write`; `steps`
    asks when any of its ops would); loading and reading are `read`.
    In the IDE a running browser session shows in a floating live view over the panes (one per
    session, stacked; `Flock’s browser`, or a worker's as `Scout’s browser`): the page as the
    browser's screencast (redrawn only when the page changes), the element each op acts on
    outlined in clay with its ref (`e5 · button “Bump”`, above or below the outline, where it
    covers less of the page), the pointer and a ripple where it clicks (held 600 ms after the
    op), and a caption of what it does, `step n of m` for calls the model made together, the last
    value `eval` read, progress dots and the session's console errors and requests (all, and
    failed). Pause holds the agent's next browser op; Take over relaunches the browser headed on
    the same profile and pages for the user to drive while the agent's next op waits, until Hand
    back (headless again); Stop fails the op in flight and closes the browser; ⟳ reloads the
    page. The view drags by its header, resizes from its corner (remembered in `browser_view`),
    maximizes over the panes, collapses to a chip (its LIVE pill), hides with × (the browser
    keeps running; Ctrl K "Show the agents' browser" brings it back) and closes with the
    session. A test instance (`DOVE_AUTOMATION=1`) opens a taken-over window at
    `DOVE_BROWSER_WINDOW_POSITION` (`x,y`).
  - **Web** — every agent has `web`. `fetch` GETs an http(s) URL (redirects followed, 30 s, 5 MB)
    and returns HTML as compact Markdown (the main content with headings, links, lists, tables and
    code blocks; scripts, navigation and chrome dropped), JSON pretty-printed, text as is and
    images as images; past 24k characters the page is cut and saved whole as `artifact://web-…`.
    Every hop is checked: localhost, private, link-local and other local-network addresses are
    refused unless the call says `local: true`, which always asks the user. `search` uses a
    search API when a key for one is stored in Settings › AI and models or set in its environment
    variable: Parallel (`PARALLEL_API_KEY`), else Exa (`EXA_API_KEY`), Kagi (`KAGI_API_KEY`),
    Tavily (`TAVILY_API_KEY`), in that order; it returns the API's answer, where it writes one,
    and the ranked results with their excerpts. Without such a key `search` exists when
    the provider searches on its own servers: Anthropic's `web_search` tool, OpenAI's and
    Codex's `web_search`, Gemini's Google Search grounding (free-tier keys included). It runs one
    request on the session's light model of the same provider (`@runner`, else the agent's own
    model) and returns the cited answer with numbered sources and the passages they back; its
    cost (tokens and the provider's per-search fee) is in the session's total. Chat Completions
    providers have no such search, and `web` there only fetches.
  - **Services and builds** — `service` runs a long-lived command (dev server, the app, a
    watcher) as a named service in the bash tool's shell: `start` waits until `ready_port`
    answers on localhost or a line matches `ready_log` (timeout, default 60 s), `logs` reads
    the tail, what came `since_last` read, or the lines matching `grep`, `send` writes a line to
    its stdin, plus `restart`, `stop` and `list`; its whole output goes to a log under the
    session's artifacts, and the session's services (shared by its agents) stop when it ends,
    or when dove or `flock` exits (also a headless `flock` run whose turn was stopped).
    In the IDE each service opens a terminal tab showing its output (a line typed there goes
    to its stdin; closing the tab leaves it running). `build` runs the project's build, check
    or test (Cargo, CMake, ninja, make, go, package.json scripts; tests through the test
    explorer's runners: libtest, CTest, vitest, jest, `node --test`, pytest, go test, dotnet,
    so a Python project with pytest configuration, pytest among its `pyproject.toml`
    dependencies or a `tests` folder of `test_*.py` files runs `python -m pytest` with its
    `.venv` Python when it has one, the project's own in a flow's or an agent's copy of it,
    even without a build system)
    and returns errors and warnings as `file:line:col` (deduplicated, capped), failing tests
    with their assertion messages and locations, or the output's tail when nothing parsed;
    `filter` runs matching tests only and `command` runs a command of the model's. In the IDE
    it builds the configuration selected in the run configuration menu and shows the run in
    the Build pane and its diagnostics in Problems (Stop stops the agent's run).
  - **Programs that stop for a person** — `service` `start` and `wait`, and `bash`, end when
    the program they wait on is waiting for someone, and the result says for what, so the agent
    acts on it like on any failure instead of sitting out a timeout. Other waits don't look yet:
    `build` (its builds, checks and test runs go through dove's own runners), `debug`, `browser`
    and `computer`. A program's dialogs and a web app that is up and broken are the
    two entries after this one.
    - *A question.* A program that printed a question (`Continue? [y/N]`, `Password:`, `Press
      any key`, a last line ending in `?`, `:` or `>`) and is blocked reading the answer is a
      prompt after a second without output or work. The result quotes the question and says to
      answer it with `service send`, or to run the program again so that it doesn't ask; the
      service's card reads `waiting for input`, the question its last line, until the answer is
      sent. The read is seen on Windows as a read waiting on the pipe dove holds to the
      program's stdin, on Linux in `/proc/<pid>/task/<tid>/syscall`, on macOS in the pipe's
      state; on Linux and macOS a process stopped for the terminal counts too. Where it can't
      be seen (a shell's `read` under Git Bash, Node everywhere) the same is said as a guess,
      after five seconds without output or work, and only of a line that asks by its words: a
      choice, a key to press, a password, or a line left unfinished on a question mark. A label
      or a REPL's prompt (`Uploading: `, `sqlite> `) is no question there. Once an answer was
      sent, only what the program prints after it is read for a question: the answered one
      stays on screen, and what it prints next lands on its line (`Continue? [y/N]
      Deploying...`, a pipe echoes no line end), without asking again. A choice with words
      after it on its line is no question either.
    - *A silence.* A program with no output and no work for a minute is reported as stalled
      (`stalled` on its card), once per silence. Work is CPU time and new processes in the
      program's own tree (on Linux and macOS its process group: a process that left the group
      is not counted; where a process can't be asked, nothing is concluded). A program that
      waits on another machine, a database or a lock does none, and looks the same as one that
      is stuck. So a stall is news, not an error: the program is left running, `wait` again
      keeps waiting, a wait that was given a `timeout` lasts that long whatever the silence,
      and a service that passed its readiness check is never stalled (idle is what a server
      is).
    - *`bash`*, which has no stdin to answer on: a program that asks there reads the end of
      its input, and when it fails for that the result names the question it asked. For an
      agent that has `service`, a command found waiting on the terminal (Linux, macOS) is
      stopped, its question quoted, and a command that looks like it asks, or that looks
      stalled on a call that set no `timeout`, isn't held until the default one kills it: the
      call ends saying so and the command keeps running as a service named after its program,
      to `service wait` for, read or stop. Without `service` (a flow's Run command node, an
      agent given `bash` alone) nobody could do that, and the command runs to its end or its
      timeout as before. A test or build run kept as a service has passed nothing yet: it
      comes back whole, not as its summary lines, and doesn't count as a passed check.
    - An agent that can't get past a question asks the user with `ask`, quoting it: the
      session shows as needing you, and the dock's toast and the system notification say the
      question (for every `ask`: the question itself, where they used to show what its first
      choice implies).
  - **Dialogs of a program an agent runs** (Windows, macOS, Linux on X11) — the same waits list the top-level
    windows of the program's processes four times a second, whatever the program prints
    meanwhile, and a dialog ends the wait: a message box, the C runtime's assertion or `abort`
    box, a task dialog, a "save changes?" box, an installer's wizard page. A window is one when
    it is a dialog box (window class `#32770`), a page of a Windows Installer package, or a
    window with a title bar that keeps the window it belongs to disabled; it ends the wait once
    it has stood for a second, has a button that can be pressed and shows no progress bar,
    whether or not the rest of the program still works or prints (a message box over a render
    loop, or over a server that keeps logging). A window only framed like a dialog (a title bar
    with neither a minimize nor a maximize box, which is all a toolkit's own dialog says of
    itself) counts on the same terms once the program has also been quiet and done no work for
    a second. The program's own main window is not a dialog, whatever its frame: the window
    that belongs to no other and was the program's only titled window when it came up (a
    program whose main window is a dialog box with its own buttons and fields, a small fixed
    window). Such a window ends a wait only when it is a dialog box that holds nothing but
    labels and the standard answers (OK, Cancel, Yes, No, Retry, …: a program that is nothing
    but its message box) or that shows a text to read and not to edit (an installer's licence
    page). A splash screen, a tooltip, a console, a tool palette and anything hidden or
    minimized never do. The result names the window by the id the `computer` tool takes and has
    its title, its text (labels, group titles, text boxes such as a licence; never a password
    box) and its buttons by name with the default one marked: read from the window's controls,
    and through UI Automation where the window draws them itself (a task dialog, a toolkit).
    With it comes a picture of that window alone, printed by the window itself, so it is right
    where the window is covered or off-screen too; the model gets it and the chat shows it
    under the call. The service's card reads `waiting for a click` and ends on a line with the
    dialog's title, text and buttons. The result says to get the button that fits pressed, with
    the `computer` tool where the agent has it (`{"op": "click", "window": …, "element": "<the
    button's name>"}`, which presses it without the pointer or the focus; which button is the
    agent's to decide, the default is only marked) and by the user where it hasn't, or to stop
    the program, then to fix what the dialog reports and run again, and to `ask` the user when
    only they can decide. A dialog is reported once for what it says: `service list`, `logs`
    and a later `wait` say it is still up without ending on it again, and a dialog that came up
    while nobody waited ends the next wait. A window already reported is reported again when
    its buttons change (a wizard's next page), or when its text changed and still says the same
    two seconds later, and five times at most while it is up: a text that keeps changing (a
    countdown, a live value) ends no wait. A box shown again is news again. A read of a window
    that didn't answer is never compared with one of a window that did. A report of a question
    or a silence is kept apart, still once per silence. For an agent that has `service`, a
    `bash` command that puts up a dialog keeps running as a service, whatever its `timeout`, so
    the dialog can still be answered; without `service` (a flow's Run command node, an agent
    given `bash` alone) it is stopped once the dialog has stood for ten seconds over a program
    that printed nothing and did no work all the while, and the result has what the dialog
    said. A dialog the program closes itself sooner (a UI test's own, a message box that times
    out) lets it run on. Reading a window holds a wait for half a second at most, and
    never past the wait's own end. A window that doesn't answer (its program is hung, or busy
    for seconds at a time) is asked once, for a fifth of a second: its labels and buttons are
    read all the same (Windows keeps them), the result says the window did not answer and to
    stop the program, and no picture is taken. What can't be seen, and what is said instead:
    - Windows' administrator prompt (User Account Control) is drawn by the system on a desktop
      of its own, for whichever program asked: dove can't read it, answer it or tell whose it
      is. A program waiting for it is reported as stalled, a minute in.
    - A dialog of a program that runs as administrator when dove doesn't is read (title, text,
      buttons), but Windows lets dove neither take its picture nor press its buttons; the result
      says so, and to stop the program or `ask` the user.
    - The "System Error" box Windows itself shows for a program that can't load a DLL is not a
      window of the program, and is not looked at.
    - A program whose only window is a dialog box with fields or buttons of its own that also
      asks a question (an installer whose first page is neither a licence nor a plain question)
      is taken for the program's main window: it is reported as stalled, a minute in.
    - A window only framed like a dialog, of a program that keeps printing: the frame alone is
      not enough, so it is not read.
    - macOS reads a window's kind and its elements through Accessibility (dove needs that
      permission, else no window reads as a dialog); Linux on X11 lists windows by their EWMH
      type and reads them through AT-SPI (an app without accessibility reads as nothing). On
      Wayland no window is looked at: a program stopped at a dialog is reported as stalled, a
      minute in.
    - The `debug` tool's waits look for neither dialogs nor questions yet.
  - **Web apps that are up and broken** — a port that answers and a page that loaded are not
    yet an app that works, and the agent is told when it isn't. `service` `start` with
    `ready_port` asks the server for `/` (one `GET`, on localhost) once the port answers and
    says the first response in the line that says it is ready (`GET http://localhost:5173/ → 200
    OK`; a redirect with where it goes, followed once when it stays on the same server), and so
    does `restart`. A start readied by `ready_log`, or with no check, sends nothing, and
    `ready_http: false` keeps a `ready_port` start from asking (a database, a custom TCP
    server); `restart` takes it too, and keeps the start's otherwise. A 5xx fails the start,
    though the service keeps running: the result has the status
    and the readable part of the error page (the message out of the scripts of Vite's and
    Next.js's error pages, the text of Express's, Django's and Flask's, a JSON error's message;
    eight lines at most), and its card reads `serves 500`; its port answered, so like a ready
    service it is never reported stalled. A 502, 503 or 504 is asked for again until the start's
    timeout (a proxy whose upstream is still coming up, a server that answers 503 while it
    starts), and fails the start only if it is still the answer then; a 500 fails it at once. A
    4xx is said with what its body says and is no failure (an API with no page at `/`). Only an error's
    body is read: a page that works is known by its status, though its body never ends (a
    stream). A port that speaks something else is ready as before, decided from the bytes it
    sends back: one that speaks TLS or only HTTP/2 is named as such; one that answers something
    that isn't HTTP, or closes the connection, is ready with a note that names the request dove
    made and `ready_http: false`; one that sends nothing is given up on a second after the
    service last worked (a dev server compiling its first page is waited for, 20 s at most),
    and is ready with a note that says how long the request went unanswered and names
    `ready_http: false`. A
    server that closes the connection without an answer and exits within half a second was
    killed by its first request: the start says it exited right after that request, with its
    last output.
    Every result of a `browser` op on a page ends with what went wrong on it since the last
    result, said once: uncaught exceptions with their place (one thrown again and again is said
    once, with how often), the page itself or a script of it that failed to load or answered an
    error status, a dev server's error overlay (Vite's, Next.js's, webpack-dev-server's: the
    message, the file and the line it points at; waited for up to 0.8 s after a failure, told
    once per page load) and a page left blank by a failure (no text and nothing that takes up
    room, in the page or in its components' shadow trees). What went wrong before the tab moved
    on is listed as the page before's. A failed op (a `wait` that timed out, a `click` on
    nothing) carries them too. The same lines name each dialog the tool answered so the page
    could go on (`alert`, `confirm`, `prompt`, `beforeunload`): its kind, its text and the
    answer given, in order. `console` and `network` still list everything. Only a page of this
    machine (a file, a blank tab dove opened, or served from localhost or a loopback address) is
    asked what it shows and comes with the line that tells the agent to fix it: of any other
    site the same lines are marked as the page's own words, with no instruction, after the
    local page's. Whether a line is of a local page is decided when it happens, so what another
    site did stays marked after the tab went on to localhost; a blank page that another page
    opened is that page's.
  - **Native apps** (Windows, macOS, Linux on X11) — every Flock agent, in the IDE and the
    `flock` CLI, has one `computer` tool: `windows` lists the top-level windows (id, title,
    process, bounds), `screenshot` captures a window or a monitor (scaled to at most 1568 px and
    1.15 MP, the scale reported), `tree` reads a window's elements (UI Automation on Windows,
    Accessibility on macOS, AT-SPI on Linux: role, name, value, bounds in the screenshot's pixels,
    ids like `e12`), and `focus`, `click`, `move`, `drag`, `scroll`, `type`, `key` (`ctrl+s`,
    `alt+f enter`, `tab*3`; on macOS `cmd+s` too, sent as the keys the keyboard layout in use
    types them with) act on one named window, on an element
    (invoked, toggled or selected through its pattern or action where it has one) or a point of
    the screenshot; `clipboard_get`/`clipboard_set` only by op. On macOS dove needs the
    Accessibility permission to drive and read elements and the Screen Recording one for titles
    and screenshots (an op without them says which to grant in System Settings, and macOS asks
    once). On Linux it works in an X11 session (XTest input, the CLIPBOARD selection); on
    Wayland, which lets no app see or drive another's windows, the tool isn't offered. Every op
    that acts is `exec` (asks
    under `approvals.mode: write`) and fails rather than touch another window: a point must land
    on that window or its popup, keys go only while it has the focus, element ids are checked
    against it. dove's own windows are reachable only by id, password fields never, the Windows
    (Super) key not at all. Acting ops take an optional `plan` (the next steps in a few words each).
    Before an agent first acts on a window, and again when it moves to another one, dove shows a
    heads-up in the bottom-right corner of the primary screen: who wants the computer and for
    what, the window (its icon, title and exe; Show flashes its dashed outline), what it will do
    (the plan, else the op), and a 3-second countdown with Start now (or Enter while dove's window
    has the focus) and Not now (the op fails and the agent is told). It shows under every
    approvals mode, on top of an approval; Settings › AI and models ›
    "Heads-up before using the computer" (`computer.headsUp` in `config.json`) turns it
    off. While an agent drives input, the driven window has a clay outline (glowing on Windows) that follows
    it, labelled with what the agent does ("Flock is typing · Worker"), and Flock's cursor with
    its name glides to each point it acts on and ripples on a click; a bar at the top of the
    primary screen says what it drives in which window, with Stop, and while an op drives input
    ("Esc to stop" shows) Esc pressed anywhere stops it too (a global hotkey held only while an
    op runs, not in the seconds the bar stays after it: an Esc pressed then, in dove or any
    other app, goes where it was pressed; the agent's own Esc still reaches its window); a step
    list in the corner shows the steps done, now and next, with Open in chat.
    These windows never take the focus (the outline takes no input at all), stay a few seconds
    after the last op and close. Stop and Esc fail the op and stop the turn of the agent that
    drove: the lead's, or a worker's alone, whose result then tells its lead that the user stopped
    it (not to restart that computer work unless asked; it can be resumed later).
  - **Debugger** — the lead's `debug` tool drives a real debugger (any adapter dove-dap runs:
    lldb-dap, CodeLLDB, Delve, debugpy, js-debug, netcoredbg) with one `op`: `start` (a
    `program` with `args`, a launch.json `config`, an attach to a `pid`, or in dove what Run runs),
    `break`/`clear`/`breakpoints` (conditions, hit counts, logpoints), `exceptions`,
    `continue`/`pause`/`step_over`/`step_in`/`step_out` (an instruction in disassembly) and `wait`,
    which return at the next stop with why (the breakpoint, the exception and its message), the top
    frames, the source around the line, the frame's locals and new program output (or say what the
    program is doing at `timeout`), then `threads`, `stack`, `vars` (`ref` expands a value, `depth`
    levels) and `eval`, `output` and `stop`. In dove it is the Debug panel's own debugger: the user
    sees the agent's breakpoints, execution line, stack, variables and console, and can take over;
    `flock` runs a session of its own. Inspecting is a read, breakpoints a write, running and
    evaluating an exec for approvals.
  - **Tool cards** — `debug`, `service`, `build`, `lsp` (rename, references, diagnostics) and
    `web` calls show in the chat as cards (`design/agent-tools/tool-cards.png`): a header with
    the call's state, what it found (a stop's reason, source line, stack and locals; a service's
    last log lines; failing tests with expected and actual values, and diagnostics; a rename's
    files; references with their line, a click opens it; a search's answer and sources; a fetched
    page's opening), and a footer one click from where it lives: Open in Debug panel; Open (its
    port in the browser), Logs (its terminal tab) and Stop; Rerun failed (the test explorer) and
    Problems; Review changes (the Changes view); the sources in the browser. A card updates in
    place while its call runs (a service starting, tests running); an older one (a later card of
    the same tool or service, or an earlier turn) folds to its header and opens on a click. The
    model reads the tool's text, never the card; cards are saved with the chat, so a reopened
    chat shows them.
  - **Queue and steer** — a prompt sent while a turn runs never interrupts it: it waits and
    runs as a turn of its own once the turn ends (after a stop or a failure it stays in the
    conversation without running). Ctrl+Enter steers
    instead: the message is delivered at the next step boundary, calls of the current batch
    that haven't started are skipped, a pending approval is declined, and a guard's pause is
    answered by it (the held step never runs; the message comes next). While a turn runs
    the composer says which is which: its hint names the two keys as the keymap binds them
    ("Enter queues", "Ctrl+Enter steers"; ⌘⏎ on macOS), and the send button sits beside Stop
    as Queue, which is what Enter does then, with the key that steers in its tooltip. Esc asks
    to stop the turn whether or not the box holds a draft, and the draft stays. Queued
    prompts wait above the chat box, each with "Queued", "sends when this answer ends", **Send
    now** (it steers the running turn instead), **Edit** (back into the box) and **Remove**. A
    steered message shows in the chat as your own message. During a Flock flow's run a steer
    goes to the run's agents; with none of them running it is Queued and starts the next run.
  - **One composer** — everywhere you write to an agent is the chat's composer: the
    agents panel's chat (the task's, or an agent's own), the orchestration view's steer input
    (`@worker` offered as you type) and its
    answers to a worker's question, the desktop dock's "Steer …" field and the field under a
    review thread. Each takes files by the paperclip, a drop (from the OS file manager or the
    Files tree) or a paste (the agents panel takes a drop anywhere on its panel—whether a task
    is open or on the new-task view—outlined "Drop to attach" while files are dragged over it),
    pasted images (as
    thumbnails), and, in builds with the default `voice` feature, dictation (the mic, or
    Ctrl+Space held), with the chat's keys. Building `dove` with `--no-default-features`
    leaves out dictation and its microphone controls. The approval mode, model pill, queue and
    Stop stay in the chat. There a send goes at once (a
    steer while the agent works, Enter or Ctrl+Enter) and carries its attachments as a prompt
    does: the lead takes them with the steer, and a
    Flock worker reached over the bus gets them as path mentions it `read`s (the bus carries
    text). In the dock attachments show as chips over the field, which grows to three lines.
    Enter sends the whole text, wherever the caret is; Shift+Enter breaks the line at the
    caret; Enter does nothing in an empty box or while an IME is composing.
  - **Effort per agent** — each `task` item can set `effort` (`low` … `max`): how hard that
    agent thinks. Thinking is most of what an agent costs and most of the time it takes, and the
    lead is told to choose it per task instead of handing its own level down (an item without
    one uses its definition's level, else the effort the lead handed the work out with). The
    lead is also told to hand out the problem rather than a solution it worked out first, and to
    use the task board only for work that isn't handed out one-to-one.
  - **Leading a flock with less thought** — once work is handed out, the agents do the thinking
    and the lead coordinates and checks. At a high effort it does that slowly: on three small
    fixes a lead at `max` took 32 to 52 minutes ($15 to $22) and one at `medium` 8 minutes
    ($4.57), with the same tests passing. So a lead whose session thinks harder than
    `flockThinking` (`medium` unless `config.json` says otherwise; `"off"`, or
    `flock --flock-thinking off`, keeps the session's effort) works like this:
    - It takes its first steps at a new job at that effort: it looks around (reads, searches,
      runs commands), and if the work splits it hands it out. The look is not shown while it
      runs; what stands of it appears in the transcript like any other step.
    - Anything else the look would do (an answer, a change to a file, any other tool) is
      dropped unseen and decided again at the session's effort. What the lead does alone is
      always at the session's effort.
    - After a hand-out it stays at that effort for the job: the waiting, the agents' questions,
      the review and the report.
    - A request at another effort makes the provider write the conversation into its cache
      again, so the look is only taken while the conversation is short (about 20k tokens) or
      when the lead last led a flock, and a lead that hands work out at its session's effort
      changes over only in a conversation under about 120k tokens.
  - **Auto effort** — `"thinking": "auto"` in `config.json` (Settings › AI and models › Effort ›
    Auto, or `flock --effort auto`; a model selector's `:effort` suffix wins) starts the
    session at its model's lowest useful effort (`low`, else the nearest level up) and moves it
    to `high` once, for good, when the task proves hard: the same check fails again after two
    edits meant to fix it, a loop guard (same call, same failure, no progress) fires again on a
    later step after its nudge (one repeat the model gets past, such as a mistyped tool name
    tried twice, doesn't count), the plan reaches 8 items, a reply or a helper's result says
    it is stuck, or the user asks for deep thinking or says the task is hard. The switch
    happens at a step boundary, so the next request goes at `high`. Helpers start at the
    lead's level when they start and run their own Auto (their own one switch, on the same
    signals; the lead's assignment text doesn't count as the user asking). An `effort` the
    lead puts on a `task` item (or a suffix on a model it picks) can lower a helper's level
    but not raise it above the lead's; an effort the user pinned (a configured role's
    `:effort`, an agent definition's or flow node's `thinking`) holds, without Auto. A request
    at another effort makes the provider write the conversation into its cache again (DeepSeek
    reads none of it), so the effort changes at most once, and an Auto lead doesn't change to
    `flockThinking` either.
    The model pill shows `auto · low` / `auto · high`, a notice says why it switched, and the
    session keeps a `dove_auto_effort` custom entry: `{"state": "on", "level"}` when it starts,
    `{"state": "escalated", "from", "to", "reason", "detail", "step"}` when it switches
    (`reason`: `check-failing`, `loop-guard`, `big-plan`, `stuck`, `user-asked`). The
    default stays `high`.
  - **One loaded prompt for a batch** — the system prompt goes from most to least shared: a
    static block, the `<project>` block (the project's rules files, which every agent follows,
    not only the lead, and MCP notes; no working directory, paths inside the project relative,
    so isolated copies get the same text), a batch's role block, and last an `<agent>` block
    with what is one agent's own (working directory, name, peers). The rules files are your own
    `%APPDATA%\dove\agent\AGENTS.md`, then, folder by folder from the repository root down to
    the working directory, each one's `AGENTS.md`, `CLAUDE.md`, `.github/copilot-instructions.md`
    and `.dove/rules/*.md`, each labelled with its path; a file with the same bytes as an earlier
    one is read once, and they are capped at 24 KiB each and 64 KiB in all, the nearest first. The
    Anthropic prompt-cache breakpoints sit on the last two shared blocks, and agents started
    together don't all send at once: the first loads the prompt into the provider's cache, the
    others wait for its answer to begin (about a second) and read it. A 15-agent batch then
    pays for one 18k-token prompt instead of fifteen.
  - **Waiting without losing the cache** — a provider keeps a cached prompt five minutes after
    it last read it. While a turn waits longer than that (a slow answer, a long command, agents
    at work) Flock sends the turn's last request again every 4½ minutes and drops the reply as
    it begins, so the next real request reads the conversation instead of paying to write it
    again. Between turns it does the same: while agents the turn started are still running
    (their results will wake the lead), and after a finished turn for the user's next message,
    for an hour. A month of real sessions had 1,016 turn ends; 247 times the next message came
    after more than five minutes, and 196 of those within the hour. A refresh costs a fiftieth
    of sending the conversation again. When the hour is up the prompt is let go, unless sending
    the conversation again on the user's return would by itself make condensing pay: then it is
    condensed first, while the provider still reads it from its cache, and the return sends
    the notes. A changed model or thinking level, a rewind and a stopped or failed turn end the
    hold: nothing is refreshed that the next request would not read. (Asking for the one-hour
    lifetime instead costs 60% more on every write, and one request cannot buy it late: asked
    for the one-hour lifetime, a request read nothing of a conversation cached five seconds
    earlier with five minutes and wrote all of it again.)
  - **Agents start as the hand-out arrives** — the lead writes a `task` call item by item, and
    a 15-agent call takes it about ten seconds. Each background item starts its agent as soon as
    it and the call's `context` have arrived; the finished call adopts those agents and starts
    the rest. Only a call that would run without asking starts early, and not blocking or
    `resume` items. An agent whose call never runs (the response stopped or failed, a first
    look's reply was dropped, the call was refused or invalid, or its item changed) is stopped,
    tells nobody and leaves nothing behind but its cost.
  - **One check for a shared tree** — agents that edit the lead's tree at the same time are told
    by the runtime not to build, type-check or test (a build includes the others' half-written
    files, and builds queue behind each other; three agents each ran a "narrow" `cargo test`
    three or four times, a minute or more per agent). The lead builds once while they work, so
    only what changed compiles later, builds and tests once when they have finished, and sends
    each failure back to the agent that owns it: `task` with `resume: <name>` continues a
    finished agent's own transcript. A revived agent runs with the preamble and the peers it
    first had, so its system prompt is unchanged and the provider reads its transcript from the
    cache; the new call's `context` comes with the instruction, and what it used before stays in
    its total.
  - **Rate limits** — when the provider answers 429 with a wait ("retry after N s"), Flock waits
    that long before retrying (five minutes at most per attempt, ten attempts) and holds the
    session's other agents back for the same time, instead of failing the turn.
  - **Context and compaction** — usage reports the context's tokens, the model's window, a
    system / conversation / files (`read` and `search` results) breakdown and the fraction at which
    the session compacts itself. Percentage-based and default triggers apply against an effective
    auto-compaction ceiling of 256k tokens on larger-window models (such as 1M-token models), while
    an explicit `compaction.thresholdTokens` still overrides up to the full window. Compaction
    reports `Started { turns }`, live `Progress`, then `Done { before, after, kept_turns, summary }`
    (the summary is the markdown handoff notes, with the live `<plan>` and `<files>` blocks
    appended deterministically) or `Failed`; the task chat shows a live compacting banner and
    expandable compaction dividers (`Compacted · before → after`) alongside a composer indicator,
    automatically collapsing runs of two or more consecutive compaction dividers into one expandable
    summary row (`Compacted N× · before → after`) so long autonomous runs do not stack dividers.
    *Compact now* (`Command::Compact`) compacts at once when idle, or before the next request
    when busy. The notes are asked for in the conversation itself, as its next message: the
    request repeats the last one, so the provider reads it from its cache, and the model writes
    from everything it saw (with extra output headroom on reasoning models). Only when that reply
    is no use, or the conversation no longer fits a request, is the conversation retold (tool
    results truncated head+tail so trailing errors survive) to a fresh request. What a
    compaction costs is part of the session's usage. A session also compacts before its window
    fills once that pays for itself: every request reads the whole conversation again, so when
    the requests since the last compaction have paid `compaction.carryFactor` (default 4) times
    what compacting costs to carry what a compaction would drop, it compacts (`carryFactor: 0`
    waits for the window). Carrying is counted at what it really cost: a cache read normally,
    but after a pause longer than the provider keeps a prompt (five minutes) the conversation
    is sent whole again at some fifty times that. A long session that is left and picked up
    again therefore reaches that point after one return (around 300k tokens) or a few
    (smaller ones), instead of paying to send itself again on every return.
  - **Isolated workers** — `isolated: true` on a `task` item (or `isolated: true` in a
    definition's frontmatter) runs that agent in its own copy of the project: in git, a worktree
    of `HEAD` plus your uncommitted (and untracked) changes at
    `%APPDATA%\dove\agent\worktrees\<session>\<agent>`; elsewhere a directory copy that honours
    `.gitignore`. Its commands get their own `CARGO_TARGET_DIR` inside the copy, and absolute
    paths into your project are pointed at the copy, so a sibling's half-written file never
    breaks its build. The copy lies outside your project, so what reaches a project by where it
    lies goes along: the agent gets the rules files an agent in your tree gets (from your
    repository's root down), and when rustup would run another toolchain in the copy (a directory
    override, a `rust-toolchain` file above the repository) its commands get yours as
    `RUSTUP_TOOLCHAIN`. When it finishes, its diff merges back into your tree (`git apply`, else a
    3-way merge per file; outside git, a file both sides changed conflicts) and its result
    lists the files. On a conflict your tree stays untouched, the patch is saved as
    `worktrees\<session>\<agent>.patch` and the copy is kept; with `merge: "markers"` the merge
    goes ahead with conflict markers instead. A clean merge removes the copy; an agent that
    fails is not merged, and its patch is saved. Its edits still show in the Changes card with
    your project's paths while it works, and leave the session's change if its merge doesn't
    happen. The lead is told to isolate when 4 or more agents will build or test
    the project at once, or when they might touch the same files. With `merge: "review"` (or
    `isolation.merge: review` in `config.json`, the default for items that don't say) nothing
    merges on its own: the change waits beside its copy, and the user lists, merges or discards
    it (`dove_agent::isolation::{held_merges, merge_held, discard_held}`); changes kept by a
    conflict are listed the same way. A held change's edits are none of the session's change
    (nor do review findings go to its worker because of them) until the user merges it: then
    they join it after every edit before; until then its Review diff shows them.
  - **Watching and talking to workers** — each worker's own transcript (items, streamed text,
    status, usage, approvals) reaches the UI tagged with its name, so it can be watched live;
    a finished one's is read back from `dove.db`. The user can answer a worker's question to
    the lead, or write to a worker or channel, as the lead.
  - **Environment overrides** — variables for diagnosing a provider:
    `DOVE_CACHE_RETENTION=none|short|long` (the prompt-cache lifetime asked for),
    `DOVE_STREAM_FIRST_EVENT_TIMEOUT_MS` and `DOVE_STREAM_IDLE_TIMEOUT_MS` (how long a request
    waits for the response's headers and for each read of its body; 300000 by default, `0` waits
    forever), `DOVE_NO_THINKING_LOOP_GUARD=1` (no thinking-loop guard), `DOVE_ANTHROPIC_API_VERSION`
    (the `anthropic-version` header), `DOVE_CLAUDE_CODE_VERSION` (the Claude Code version a Claude
    subscription login reports), `DOVE_GEMINI_CLI_VERSION`, `DOVE_ANTIGRAVITY_VERSION`,
    `DOVE_ANTIGRAVITY_OS`, `DOVE_ANTIGRAVITY_ARCH` and `DOVE_ANTIGRAVITY_CL` (the client identity
    Gemini CLI and Antigravity logins report) and `DOVE_AUTH_NO_BORROW=1` (the Perplexity login
    doesn't reuse the Perplexity desktop app's token). Earlier builds read these under
    `PI_`-prefixed names, which are no longer read.
    A Claude subscription login's device id (`metadata.user_id`) is derived from dove's install id;
    since that derivation changed, Anthropic sees each install as a new device once, as after
    reinstalling Claude Code.
- **`flock` CLI** — `cargo run -p dove-agents --bin flock -- "prompt" [--cwd DIR] [--model SEL]
  [--role-map role=sel,...] [--flow FLOW] [--routing inherit|mixed] [--approve yolo|write|ask] [--allow-push] [--json]
  [--resume ID] [--max-turns N] [--compact-at TOKENS] [--keep-recent TOKENS] [--then SECONDS
  "prompt"]... [--stats]` runs one prompt through the same session the IDE starts and
  streams the transcript: assistant text, tool calls with status and duration, subagent spawns
  with role and model, their progress and results, agent messages, per-agent and total usage
  and cost, and the session id. `--json` prints one event per line; exit code 0 when the turn
  finishes, 1 when it fails, and with `--json` the last line's `Exited` carries that code and why. In `ask`/`write` mode approvals are asked on stdin. A push or
  publish (`git push`, `gh pr create`, `npm publish`) follows `approvals.publish` and `--approve` like any other category (`yolo` runs it unless set to `deny`), and `--allow-push` allows pushes and publishing without asking for the run. A guard's pause (Continue, change approach, or stop?) that a run without input can't
  answer takes its unattended answer and the transcript says which: Continue under `yolo`,
  which asks for nothing, Stop under `write` and `ask`. A provider that asks Flock to slow
  down is waited out without asking. `--then 400
  "next"` keeps the session open once the run has settled, waits that long and sends the next
  prompt in it (repeatable), so a conversation with pauses can be run and measured. With
  `DOVE_LLM_DUMP_DIR` set, every request body is also written to that folder (no headers), to
  see exactly what an agent sent. `--stats` (without a prompt) prints the estimated token size of
  the first request by part and exits; a prompt with `--stats` is refused (exit 2) rather than
  skipped. `--flow` runs a Flock flow instead of the project's: a
  `.dove-flow` file, a saved flow's id or name, a flow in the project's `.dove/flows` (by name or
  file name), `off` / `none` / `solo` ("No flow") to run as a single solo agent without a flow, or
  the built-in (`flock`, or "Default team" as the Flows page calls it); a name it
  doesn't know lists the flows it does and where it looked (another project's flow is passed as
  its file). The transcript
  shows its nodes, reports and outcome, `--json` prints its events as `{"flow": …}` lines, and
  the CLI waits for the run (not only the lead's turn); a failed or stopped run exits 1. A
  `--flow` that can't run (an unknown model, a graph that doesn't compile) exits 1 before the
  prompt is sent, with its problem, instead of running the built-in Flock as a chat would.
- **Flock flows at run time** (`crates/dove-agent/src/flow/`) — every prompt is a run of the
  session's flow (the built-in one is today's Flock). When On prompt reaches one agent first,
  that agent is the chat's own (entry mode): nodes before it run first and their outputs reach
  it as an `# Inputs` block, and its "when done" fires once its turn ended and nothing it
  started still runs; custom flow leads see their wired `can ask` agents listed by name and
  purpose directly in `# Agents`. Otherwise the session runs no model (conductor mode): the flow starts its
  agents, a message while it runs goes to them, the report's summary is the answer, and the
  next prompt starts a new run with the last report as context. Runs-next wires move tokens
  (fan-out, multi-hop parallel joins across arbitrary pipeline depth matching the editor's
  `waits for …` badge, Parallel, Wait for all joining results, Loop until, Branch, Ask me first through the
  approval card); tool nodes call the session's own `bash`, `build`, `git` and MCP tools under
  its approval policy; checks, retries, and sibling continuations after a delegated agent run even
  over UI-created `can ask` wires, in that agent's copy of the repo, so its parent reads one result.
  Structural validation warns on non-forked `then` convergences (`W08`), `copies` exceeding `can ask`
  call limits (`W09`), custom `TeamLead` nodes with `Edit files` and delegated children (`W10`), and
  dead-end flow-run nodes (`W11`), and custom flows record clear skip reasons for unreached nodes. Swarms are scopes of the same run. Report to you runs once when the run
  settles, filtered by its outcome, and posts to MCP destinations (a Test run only shows what
  it would post); its Changes line counts what the run changed since it began, the new files it
  created too, not what was uncommitted before. A step that says it had nothing to do (`yield`
  with `nothing`; the chat's own agent, by starting its answer with `Nothing to do:`) ends its
  branch: the steps after it are skipped with that reason and the report says so, unless one of
  them also waits for another step. Other triggers fire runs with `Command::Fire` (queued
  behind a running one). The run's live state goes out as `Event::Flow` and its nodes' last
  states are kept with the chat, so a resumed chat draws its last run. **Flow per task**: the chat box's "+" menu ends
  with a Flow row (its detail names the flow in use; hidden for worker chats, external ACP CLI sessions, and unpromoted `/btw` side threads) whose submenu lists **No flow** ("single agent" — runs strictly as one solo agent with the task's selected model and full reasoning effort, no flow runs, delegation, Flock bus tools, or automatic review), the default flow, and
  the saved ones, a flow a chat can't run greyed with why ("no On prompt", "2 problems",
  "couldn't open"). When flow is turned off on a task, a muted clickable "No flow" pill appears in the context row to show it at a glance and open the flow picker in one click. In the new-task box it picks the flow the task starts on (first row "The
  default flow", Settings' mapping); in a task's chat the task runs on the pick from its
  next prompt, keeping its history. Both the new-task flow chip and the Flow submenu also let you
  switch the default flow (Default for this project, Default for all projects, or Use as default
  for this project, which promotes the currently picked flow in one click). Picking a different flow (including turning the flow off) while a turn or flow run is active
  queues the switch (shown on the Flow row and its submenu) and applies it automatically once
  the turn settles, before any queued follow-up prompt or trigger runs.
- **An agent's own chat** — clicking an agent in a task's team card or plan shows its own
  chat in the agents panel: its assignment, its transcript and work logs, its pending
  approval, and a chat box that writes to it. Every other place that names an agent opens
  the same: its card's Open chat on the Agents tab, Open chat on its mark in the editor, a
  double-clicked row of the agents manager, an agent in the desktop dock or its system
  notification, a worker in the orchestration view, an agent copy double-clicked in a
  flow's live run, the agent driving the debugger, Watch on the review bar once a review
  went out, and an agent on a Flow board card (the task's chat).
- **A call's whole output** — under a finished command in a chat's work log, "Show full
  output →" (when it printed more than the lines shown) opens everything it printed as a
  read-only pane in the centre, and Run in terminal types the command into a new terminal
  without running it. The pane follows the call while it runs.
- **Inspecting failed work-log steps** — any failed tool step in a work log (`Searched`,
  `Read`, `Edited`, or other tool calls) with non-empty output shows an expand chevron and
  opens inline to a tinted error box with **Copy error** and **Show full output →** (when the
  output is truncated). Logs that contain failures also show a clickable `N failed` pill on
  their header (and a footer toggle) that filters the rail to only failed steps—auto-expanding
  them, including failures inside folded kind groups—with a **Show all** button to return.
- **Thoughts box and thought viewer** — clicking a folded single-thought work log (`› Thought 4s`)
  opens its formatted thoughts box directly without a second nested dropdown, and expandable
  thought steps in multi-step and grouped logs keep stable chevrons so rows never shift sideways.
  Each thoughts box renders Markdown (preserving lists, headings, code blocks, and clickable
  links) with Copy and "Open thought →" (or "Open full thought →" when truncated inline) to open
  the complete reasoning in a centre tab with a Formatted / Raw toggle, Copy, and live streaming
  updates.
- **Clickable Markdown links** — Markdown links in agent replies, user messages, thinking
  blocks, orchestration lead answers, rendered Markdown previews, and hover cards open local
  files (relative paths, absolute paths, and `file://` URLs, with optional `#L42`, `#L42-L50`,
  `#L42-50`, `:42-50`, or `:42:10` line/range/column anchors) directly in the editor—framing and
  highlighting the full line range when a link specifies one—reveal and expand workspace folders
  in the Files sidebar (or reveal external folders in the OS file manager), and open external
  URLs in the browser, with destination tooltips on hover.
- **Clickable file chips and line ranges in chat** — clicking a file chip or line range on a
  work-log step (`Read`, `Edited`, `Wrote`, `Moved`, whether live, folded, or expanded—including
  each span of a multi-range read) opens that file in the editor, frames the read or changed
  section in the viewport, and highlights/selects the exact line range (lighting the gutter band,
  scrollbar mark, and selection toolbar) without toggling the step's inline diff or details;
  clicking elsewhere on the row still toggles it. Attached file and code-quote chips in sent
  messages open their file (highlighting the quoted line range) on click, and attached folder
  chips reveal the folder in the Files sidebar.
- **Selectable code blocks, outputs, and highlight actions in chat** — fenced code blocks,
  Mermaid diagram source, command lines and terminal outputs, inline diff previews, briefs,
  notices, subagent results, and inline Explain cards are all directly selectable (drag,
  double-click word, triple-click line, cross-block drag with surrounding prose, and
  `Ctrl+C`/`Cmd+C`). Highlighting any passage in chat floats a selection toolbar with **Ask**
  (quotes the selection into the composer), **Explain** (sends an inline explanation request in
  context), **Aside** (quotes into a `/btw` side thread when available), and **Copy**.
  Right-clicking highlighted chat text opens a context menu with the same actions plus
  **Explain in side thread** and **Copy as Markdown** (preserving the fenced code language when
  copying from a code block).
- **Collapsible long messages you send** — long messages sent in chat (past six visual lines) start
  collapsed to a five-line preview with a **Show more** toggle (and line count for multi-line
  pastes) to expand the full message and **Show less** to collapse it again; Copy and Edit still
  operate on the full message. **Settings › Appearance › Chat › Collapse long messages you send**
  (`appearance.collapse_long_messages`, on by default) controls whether long messages start
  collapsed or open in full while keeping the per-message toggle.
- **Slash commands, skills, and MCP prompts** — typing `/` in the agent composer opens a grouped,
  fuzzy-matched, keyboard-navigable popup (`↑`/`↓` or `Ctrl+P`/`Ctrl+N` to move, `Tab` to complete,
  `Enter` to pick, `Esc` to close) with source badges (`built-in`, `project`, `global`, or MCP
  server name), argument hints, and a side description pane. It rescans for the session's folder
  whenever `/` opens and combines:
  - **Commands** — `/btw [question]` (fork a side thread from the current task without
    interrupting it), `/resume [query]` (chat history) and `/compact` (compact conversation context).
  - **Skills** — `SKILL.md` folders from `.dove/skills`, `.agents/skills`, `.agent/skills`,
    `.claude/skills`, `.codex/skills`, `.cursor/skills`, `.github/skills`, `.opencode/skills`
    (project and global) and dove's own agent directory. Skills can be invoked either at the start
    of a prompt (`/skill …`) or inline mid-sentence (e.g. `using /skill …`), completing the token
    in place and attaching each referenced `SKILL.md` to the message. Skills with
    `disable-model-invocation: true` appear in `/` while staying out of the model's system prompt.
  - **Other agents' command files** — Markdown and TOML prompt templates from Dove
    (`.dove/commands/*.md`, `.agents/commands/*.md`), Claude Code (`.claude/commands/**/*.md`),
    Codex (`.codex/prompts/**/*.md` / `$CODEX_HOME/prompts`), Cursor (`.cursor/commands/**/*.md`),
    Gemini CLI (`.gemini/commands/**/*.toml`), Copilot (`.github/prompts/**/*.prompt.md`),
    OpenCode (`.opencode/commands/**/*.md`, `~/.config/opencode/commands/**/*.md`), plus any
    extra directories listed in `DOVE_COMMAND_DIRS`.
    Nested folders use `:` namespacing (e.g. `/git:commit`); name clashes follow precedence
    (built-ins → project → user) while keeping shadowed sources reachable by prefix
    (e.g. `/claude:review`, `/codex:review`, `/opencode:review`). Arguments expand `$ARGUMENTS`,
    `{{args}}`, `$1`–`$9`, and named `KEY=value` placeholders (or append when none is present).
    Embedded shell/file injection markers (`` !`…` ``, `!{…}`, `@{…}`) are never executed
    automatically without approval.
  - **MCP** — prompts advertised by connected MCP servers (`prompts/list` + `prompts/get`).
- **`/btw` side threads** — typing `/btw [question]` in an open Flock task's composer forks the
  session's SQLite history into a lightweight side thread anchored to the root main task, even
  while the main task is actively working (bypassing queueing and steering). An unpromoted `/btw`
  side thread always runs as a single solo agent using the model, full reasoning effort, approval
  mode, MCP servers, and per-session grants initialized for that chat—never launching the main
  task's Flock flow, downstream nodes, auto-review, or subagents—while keeping inherited messages
  collapsed behind a `Forked from <task> · N msgs · Show` divider (preserving full context and
  prompt caching). An explicit side-conversation boundary sits before your `/btw` question so
  inherited history, plans, and running calls stay strictly reference-only while the agent freely
  inspects the live workspace to give thorough, code-grounded answers and changes things only when
  explicitly asked. Before each `/btw` turn, a compact live update syncs new main-task progress
  (status, touched files, active workers, flow nodes, and new turns) so the side thread stays
  current while the main task keeps working. The header carries a live back-pill
  (`‹ ● <main task>`, `Alt+Left`) that reflects whether the main task is working, ready, or needs
  approval (with a `Jump back` alert strip when an approval arrives). Multiple `/btw` threads off the
  same task stay in a flat sibling switcher (`N btw ▾`) without cluttering the Tasks list or Agents
  board, and skip idle keep-warm pings and memory consolidation until promoted. Click `Split` to pop
  a side thread out beside the main chat (`Dock` returns it), or `Promote` to graduate it into a
  standalone task with its full flow and multi-agent tools restored.
- **Chat history** — an agent block remembers its chat in the project's saved layout, so
  after a restart a Flock block reopens it: the transcript, tool cards and the Flock card
  replay from `dove.db` and the chat goes on where it was (work dove closed during comes back
  interrupted, see below). The block's ⋯ menu ("Chat history",
  also in the palette) and `/resume` typed in the composer (`/resume text` filters as you
  type, Enter opens the highlighted chat) list the project's earlier Flock chats, newest
  first: title (else the first prompt), last activity, model and message count, with a
  search field. A chat belongs to the project when it ran in its folder, inside it, or in
  another worktree of the same repository; "All projects" lists the rest too, with their
  folder's name. Picking one opens it in the block when the block holds no conversation, else
  in a new block (or goes to the block already showing it); ↑/↓ move the highlight, also
  while `/resume` is in the composer. The pencil renames a chat and the bin deletes it, after
  asking (a block showing it empties). ⋯ → "New chat" starts over in the block; the old chat
  stays in the history. A restored or emptied block starts Flock at once, as a new
  block does, so the model pill and mode switch work before the first prompt; a reopened
  transcript's ages read from when its messages were sent.
- **Session import, backup, and restore** — bring earlier sessions from **Pi**
  (`~/.pi/agent/sessions`, plus any Pi-compatible JSONL tree folder via `DOVE_EXTRA_SESSION_DIRS`,
  `--path`, or the UI's folder picker), **Claude Code** (`~/.claude/projects`,
  `CLAUDE_CONFIG_DIR`), **Codex** (`~/.codex/sessions`, `CODEX_HOME`), and **OpenCode**
  (`opencode.db` and legacy JSON storage under `$XDG_DATA_HOME/opencode`,
  `~/.local/share/opencode`, or `%LOCALAPPDATA%\opencode` / `%APPDATA%\opencode` on Windows, plus
  `OPENCODE_DATA` / `OPENCODE_DB`), or any picked file/folder, straight into `dove.db`. Open the
  **Sessions** dialog from **Settings** (*Import or back up sessions* in the sidebar, or
  *Settings › Agents › External sessions & backups*), the **Import…** button in Chat History
  (`/resume`), the **Flock** menu, or the Command Palette (**Import sessions…** / **Back up or
  restore sessions…**). Imported chats become searchable, resumable Dove sessions tagged with
  their source badge, deduplicated on re-import (updating changed sessions unless you have already
  continued them in Dove), and excluded from Dove's spending/budget totals while new turns sent in
  Dove count normally; Dove automatically backs up `dove.db` before importing. From **Backup &
  restore** (or `flock sessions scan|import|list|export|restore`), export Dove sessions as a
  cross-OS portable `.jsonl` bundle (all sessions, one project, or native-only) or an atomic
  SQLite `.db` snapshot, and restore any `.jsonl` bundle or `dove.db` into Dove with preview and
  deduplication.
- **Tasks that know of each other** — tasks at work in the same project (its worktrees included)
  hear of each other, as teammates' agents do over Live Share: at the start of a turn a task is
  told which others are at work there, what each was asked, what it is doing and the files it
  changed; `agents` shows the same at any time. When two of them change the same file, the agent
  that did and the other task's lead are told once, by name, so they can agree with `message`.
  Tasks in other projects are listed by name only. A task run by the `flock` command or a second
  dove (`--new-instance`) is shown too, while it is at work; it can't be messaged, and of a file
  both changed, each hears when it changes that file.
- **A team that keeps up with itself** — `agents` shows each agent's assignment, what it is doing
  now and the files it changed. An agent at work is told at its next step which peers it can
  reach joined or finished (and what those changed), and when another agent changed a file after
  it did; nobody is woken for it. A `message` that starts with `[BLOCKER:topic]` comes first in a
  briefing and ends the reader's `wait_agents` at once, as a question does. `message` and
  `ask_agent` are in every agent's tool list.
- **Work goes back to who did it** — `ask_agent` to an agent that finished its work brings it back
  from its own transcript to answer; the error a `message` to it gets says so, and who can give it
  more work. A review's blockers and majors go to the agents that changed those files: at work, as
  a message; finished, at the start of their next assignment (`task` with `resume`), so the lead
  doesn't write them out again. An agent can decline its assignment (`yield` with `declined`);
  that, or its model refusing, reaches the lead as `declined` with the reason, for the user to
  decide, instead of as a failure to try again. All of this holds after dove restarts: in a
  reopened chat the agents that finished can be asked, `agents` names them, and findings for them
  are kept.
- **Loose ends go on the board** — an agent hands in what someone should still pick up (work undone
  or unchecked, a problem outside its assignment) as `open` beside its `yield` result. Each becomes
  an open item on the task board that names who left it; the lead reads them with the result, and
  an agent that starts later begins with the open items (the first 8), to claim what its
  assignment covers. One that is open already isn't added twice. When the lead ends its turn and
  its reply doesn't name an item its agents left open, it is reminded once, to hand it out, do it,
  drop it or tell you that it stays.
- **The team's brief** — what everyone in a task must know is said once: any of its agents records a
  rule, decision, interface or path with `message` to `#brief` (`topic: fact`, at most 400
  characters; a topic's newer entry replaces the older one). Agents at work read it at their next
  step without being woken, later ones start with it and with what you asked of the task, and it is
  kept with the chat. In a flow of your own whose messages are Wired, an agent reads what those who
  may message it wrote there, and starts with the board items they left open. `task` names
  the `files` it was given that don't exist, to the lead and to the agent.
- **Interrupted sessions** — a session that was working when dove closed or crashed is not a
  failure: reopened, it and the agents it had started show as **interrupted** (an amber pill
  in the Flock card, the Agents manager and the Orchestration
  view, whose counts read "2 interrupted"; the task's board card and the team card in its chat
  say it too; the desktop dock says "N interrupted · Resume in
  Dove"; never "failed" or "done", and no failure notification). **Resume** is one action on the
  session, offered in a line over its chat's box ("Interrupted when dove closed, with 1 agent at
  work  Resume"), on its board card and in the manager's
  details (on a worker's too, where it resumes the lead): the lead's turn goes on from its
  saved transcript with nothing new asked, and every agent that was running goes on from its
  own transcript with the assignment it had and the tasks it held, each bringing back the
  agents it had started itself. An agent goes on as it was started: on the same model, with
  the output it was asked for, and one that works in its own copy of the project in that
  same copy, which stays as it was with every edit it had made (and still waits for your
  review, where it did). An agent whose earlier edits can't be put back is not started
  again: the chat says which one and where its change is. In a flow, Resume starts at the
  agent that answers you: a command or an "Ask me first" before it ran when you sent the
  prompt and doesn't run again; when that agent's own turn was over and nothing could go on
  (an agent the flow started after it), the chat says the rest of the run was not resumed,
  and nothing after that agent runs again. Sending a message instead takes the chat on by
  hand: the lead is told which agents were cut off and can revive them, and Resume is not
  offered again. What you stopped yourself (Stop, closing the block, Kill) stays stopped,
  with agents still running or not; chats saved by a dove from before Resume never come
  back interrupted, since it saved no record of what dove's closing cut off. While another
  dove has the same chat open (a second dove started beside the first, `flock --resume`)
  its agents are running there: the chat says so and offers no Resume here. A Resume that
  can't start (no model is signed in) says why and stays on offer. Settings › Agents
  › **Resume interrupted tasks** (`resume_interrupted_agents` in `settings.json`, off by
  default) resumes them without asking as soon as dove reopens their chat; a chat that dove
  closed on again while it went on by itself (a crash it may have caused) waits for Resume
  instead and says why, until a turn of it ends. A chat on a flow that runs without a lead
  can't go on from where it stopped; it says so, and the prompt runs it again. On the Agents
  board an interrupted task sits in **Needs you**, with the line and Resume on its card (and
  the line on its row in the Agents panel), counted in the header, the Agents badge and the
  status bar (a lead waiting on its agents when one of them was cut off too). A task you
  stopped waits there too, as Stopped with Resume, never under Done (in Ready to review while
  what it changed is still to review); Stop, keep changes on its ⋯ files it under Done. A project
  reopens every task dove's closing cut off in it as it opens, whether it was shown or not
  when dove closed and whether its board was ever opened; a card shown before that reopens
  the chat with its Resume. Before a project opens, what waits on you in it (tasks cut off,
  tasks kept waiting for their Start) is counted as dove starts: the status bar's "7 need you
  in other projects" and the project picker's "needs you" on its row say so right away. The
  tasks are the project's own, each in the folder it ran in (a
  task on a new branch in its own worktree; one whose worktree was removed is not
  reopened). A task keeps its permission
  with its chat: however it is opened again (reopened at start, from the board or the chat
  history), it and its agents go on with Ask or Always allow as it ran; a chat from before
  dove kept it comes back on Ask. Its changes come back with it: what its agents changed
  before dove closed is under Changes › From agents again (one held for your review still
  held), with what its lead changed.
- **Flock card** — while agents run, the chat shows a row per working agent (name, role,
  what it is doing, a status chip, how long it has run; nested agents indented), the
  finished ones on one line beside the latest agent message (a result reads as its first
  line, a JSON one as its summary), and the board's progress; after the run it folds to one
  line that "Show agents" opens. A changed activity, chip or footer line slides up and out as
  the new one rises in, and rows open and close in height (instant with reduced motion).
- **Orchestration view** (the Flock card's Watch, or "Orchestration view" in the palette) —
  a full-window view of the latest Flock run, in three blocks.
  - **Lead:** the prompt and its answer; the plan as numbered rows from the board, each with a
    status icon; the workers with their context, cost and time; and a steer input that reaches
    every agent, or one with `@worker`.
  - **Workers:** a List (the default), a Graph (Plan → workers → Judge → Merge) or a Timeline
    of their spans. Each card shows the worker's task, worktree, progress, files read and
    edited, and cost.
  - **Needs you:** approvals; isolated workers' changes held for review (Review diff opens the
    Changes view on the worker's copy against the tree it started from, where Keep merges it
    and Undo throws it away; Merge applies it); and workers' questions to the lead (Answer
    replies as the lead).
  - Each block's ⋯ menu turns "Hold isolated changes for review" (`isolation.merge: review`) on or
    off, with or without a run; so does Settings › Agents › The team.
- **Nest overview** (Ctrl+Tab) — every block as a card with a schematic of its contents. Hold
  Ctrl and press Tab to step, release to jump; or set it to toggle.
- **Settings** (Ctrl+,, or All settings in the gear popover) — a page in the window like Agents and
  Changes: "‹ Code" or Esc goes back. Every change saves at once; a dot marks a setting changed
  from its default and hovering it offers Reset. Search ("/") looks through every page at once,
  with counts per page. **Applies to: All projects / <project> only** edits the project's own
  values, kept in `.dove/settings.jsonc` (or `.dove/settings.json`) and committed with it; a project
  value wins and the row says so (not offered for a project on an SSH host yet: its file is on the
  host). Ephemeral UI and session state (open/recent projects, recent models, pane widths, monitor
  positions) lives separately in `<data>/dove/state.json` so `settings.jsonc` stays sparse,
  symlink-friendly, and git-trackable. A change that needs a restart shows a banner with Restart now.
  **Edit settings.jsonc** opens the file with a banner and Draft 2019-09 JSON Schema hints for both
  user and project settings; comments (`//`, `/* */`), trailing commas, OS blocks (`os.macos` /
  `os.windows` / `os.linux`), and per-language blocks (`"[rust]"`) are supported, and UI edits update
  only the targeted value while preserving comments and formatting verbatim. A single invalid field
  reports an in-UI warning while all other settings continue working, and a syntactically broken file
  is never written over. A global OS file watcher hot-reloads external edits automatically regardless
  of which view is open. Both `dove` and `flock` read the same unified `settings.jsonc` (migrating
  legacy `agent/config.json` once with a `.bak` backup), support isolated profiles (`--profile NAME`;
  `flock --saved-logins` runs one on the sign-ins dove has already saved, for tests with a live model; `flock relay` lets a dove in a
  container use the saved Claude sign-in without receiving it),
  repeatable read-only `--config FILE` overlays, and per-key provenance badges (also inspectable via
  `flock config`). **Import from VS Code or Cursor** brings their settings, keys, theme and language
  servers across (backing up settings first).
  - **General:** when Dove opens (reopen every project, the last one, or none), check for
    updates (checks GitHub Releases; About Dove and the top-bar Update pill let you download,
    SHA-256 verify, and install the newer release inside Dove), run Dove as
    administrator (Windows, on an administrator account, off by default: the profiler then
    records without asking each time, but Windows blocks dragging files in from File Explorer
    and terminals end when Dove closes; applies the next time Dove starts), save automatically
    after a pause (never while the file changed on disk waits for a choice), remove trailing
    spaces and end files with a new line when saving (both
    off by default; a project's `.editorconfig` `trim_trailing_whitespace` and
    `insert_final_newline` win; saving automatically leaves the caret's line), files to hide
    from Files and search (Include ignored files still
    finds them), send crash reports (after a crash, offers a GitHub issue with the report filled
    in; nothing is sent by itself), and Sharing (Live Share's name, network and conflicting
    edits).
  - **Appearance:** theme (Dark, Light, Gruvbox Dark, Ayu Light, Nord, Catppuccin Mocha, custom
    user JSONC themes from `<config>/dove/themes/`, and Match the system with configurable dark
    and light auto-slots plus live hover preview), accent colour, interface and code text
    size, code font, line height, ligatures, density (`compact` / `default` / `comfortable`),
    Component Preview launcher, file type icons, which agent touched a file, and the motion, pace,
    panes overview and graphics settings.
  - **Editor:** tab size and spaces (a project's `.editorconfig` wins), close brackets, wrap long
    lines, line numbers (on, relative, off), minimap (the code shrunk down in its syntax colours;
    drag it to scroll), indent guides, spaces and tabs (never, in selections, always), change
    markers and how often they refresh, format when saving, suggestions (as you type, AI
    suggestions and their wait), and Languages (each language's server with Install and Update,
    and showing problems when a build fails).
  - **Terminal:** shell (the shells found on this PC), where new terminals start, extra
    environment variables (also given to agents' commands), font, cursor, lines to keep, copy
    when selecting, Ctrl+click opens links, ask before closing a terminal that is still running a
    command, and agents' terminals (as tabs or only under Run, and how long they stay after the
    task is done).
  - **AI and models:** your providers with this month's spend, Manage and a ⋯ menu (which models
    show, refresh — querying live model lists for signed-in providers including ChatGPT/Codex,
    OpenAI, Anthropic and Google as well as local servers, and refreshing automatically after a
    new sign-in or key — change the key, a budget, hide from pickers, sign out or remove the key),
    keys found in the environment (one a role already runs on shows without Connect), Add a
    provider (search, categories, sign in or paste a key checked as you type, one that isn't
    listed with a link and a key), starred models (first in every model picker), which model does
    what, effort (Low, Medium, High, Extra high or Max; the chat's model picker offers those its
    model has), what gets sent (files never sent, the project's file list), and spending (this
    month and a monthly budget that pauses paid tasks or just tells you).
  - **Agents:** what new tasks start in (Ask or Always allow), what agents may do without asking
    (edit files, run commands, delete files, use the internet, push or publish: Allow, Ask or Never;
    deleting and pushing or publishing ask to confirm; dove 0.1.2's "Ask", which asked before edits
    too, becomes Edit files: Ask), allowed commands (`cargo test *`, the command as written: one
    with `$(…)` or backticks in it asks), the default flow for new tasks (the built-in Default team
    initially, switchable to No flow or any runnable flow per project or across all projects, with a shortcut to Manage flows), the
    team's model per role and roles of your own, context warning level, tasks at once (more wait for a
    free slot: on the board under Working, in a "Waiting for a free slot" group that Working's
    count leaves out, and in their chat, each with Start now, which starts it past the limit,
    and Stop, which drops a task that never started), telling you (a notice and/or a sound
    when a task needs you or is ready), resume interrupted tasks, Guards, Flock flows and the
    desktop dock.
    **All permission rules ›** opens Permission rules: everything agents may do without asking,
    what always asks and what is never allowed, for this project (saved in
    `.dove/permissions.json`, to commit and share; until you say yes for the project, only its
    Never rules apply) and all projects, with where each rule came
    from and how often it let a call through; find, filter (Commands, Internet, Files, Git), add,
    edit and remove rules (one command or website per line; an edited rule keeps where it came
    from and whether it allows once), and see what agents ran without asking this week. Built in:
    edits outside the project and changes to the rules themselves ask; your providers' API keys are
    never put in an agent's commands.
  - **An agent asks permission:** each request says what it wants (run a command, install a
    package, edit a file, edit outside the project, delete files, use the internet, push or open
    a pull request, an MCP tool, your computer), why in the agent's own words, and what it would
    do or change (the lines of an edit, the files a delete removes, what a push sends; for an MCP
    tool, the files it names, the lines a server's `edit_file` or `write_file` removes and adds,
    and whether Undo can put them back: it can in the project, not outside it). Answers:
    Allow once; Deny, with an optional reason the agent gets; Always allow at the width you pick
    (this exact command, the command with anything after it, any command of the program; for a
    chain, every command in it or any command of each of its programs; a
    website in this project or all projects, or for this task only, named by all it lets run: any command, any website, any change to files), with a toast naming the
    rule and Undo; Install without scripts for an install; See the changes for a push. A request
    you said no to shows in the chat as "You said no to …" (the program, or a chain's line cut
    short) with your reason, the agent's next
    step under it (not as a run that failed). Files an agent deletes go to the Recycle Bin (the Trash on macOS and Linux). A
    call a Never rule stops shows what was blocked and what the agent did instead, with Allow
    this once and Edit the rule. The status bar's "need
    you" counts every waiting request across tasks (and a task waiting on you without one, such
    as a guard's pause, once: its row says what the guard stopped, "Paused: same failing
    command ×3", with Open) and opens them all, to answer without switching. A place that can't
    show a command whole (one of several lines, or too long for a notice or a one-line row) offers
    Deny and Open, not Allow: it is allowed in its task, where it shows whole. The same card
    answers a request on the Agents board's task cards; in the Agents panel, once you use the
    keyboard, its buttons show the keys that answer it (Alt D, Alt W, Alt A). A task at work
    shows what it is doing under your message from the start: its steps ("Reading
    settings.rs 4 s") over the outline of its reply, or the outline alone while it only
    thinks; never an empty chat over Stop. While it waits on you only its card shows.
    Switching a task to Always allow while it waits lets the waiting call run when Always allow
    allows it; a guard's pause or a question keeps waiting for you. A
    guard's pause shows in the chat as "Paused: same failing command ×3" with who it paused,
    what tripped it, and Stop, Change approach and Continue. A message you steer (Ctrl+Enter,
    ⌘⏎ on macOS) while it waits answers the pause: the held step never runs, the agent reads
    your message next, and the folded work says "paused · your message answered it" beside the
    guard's name, as it says how you answered with the buttons.
  - **Tools and MCP servers:** each server with on/off, Sign in (for a remote server that isn't
    signed in or connected), Manage (its tools, its own answer for tools that read or change
    things, Edit `mcp.json`), Add a server (tested before it is added; one that answers "sign in
    first" can be added, then signed in to; a name already there is refused) and Browse servers.
    A change that can't be saved says why above the list, a sign-in that fails on its row. **From
    your other tools** offers the servers Claude Code, Codex, Gemini CLI, opencode, Copilot CLI or
    Cursor set up for every project that Dove lacks, added in one click (Add them) to Dove's own
    `mcp.json`: the command or URL only, never keys or secrets.
  - **Git and GitHub:** your name and email and signing commits (git's own config), the default
    branch for new projects, the GitHub account (Sign in / Sign out through gh), pull requests in
    Changes, pulling by merge or rebase, checking for new commits every N minutes, pushing after
    committing, and the style of messages AI writes.
  - **Keyboard shortcuts:** standalone `<config>/dove/keymap.jsonc` (falling back to `keymap.json`,
    with comments and trailing commas) organized as an array of context-scoped sections (`context`
    predicates with `&&`, `||`, `!`, `==`, `!=`, and `>`, `bindings` supporting multi-keystroke
    chords like `"ctrl-k ctrl-s"` and `"space f f"`, parameterized `["command::Id", args]` actions,
    multiple bindings per action, and explicit unbinds via `null` or `"unbind"`). Legacy
    `settings.json` `"keyboard.bindings"` overrides migrate automatically to `keymap.jsonc` on
    startup. Edits apply live via a symlink-safe hot-reload watcher (retaining previous valid
    shortcuts with a banner warning on syntax errors, and loading permissively with per-entry
    diagnostics); the JSON server provides live Draft 2019-09 autocomplete for all registered
    commands and focus context keys. In Settings › Keyboard shortcuts: every action with all of its
    active bindings and contexts, search by name, context, or keys, Start from (Dove, VS Code,
    JetBrains, Vim), Only changed, **Import Zed keymap…**, and **Edit keymap.jsonc**; clicking a row or **+ Add** records
    single keys or multi-keystroke chords (up to 4 strokes; Enter or Confirm saves, Backspace pops
    a stroke or unbinds when empty, Esc cancels, and conflict-free chords auto-commit after a short
    pause) with an inline context predicate editor; VS Code import brings over `keybindings.json`
    (including chords, `when` clauses, and `-command` unbinds) and **Import Zed keymap…**
    (`dove::ImportZedKeymap`, detecting `%APPDATA%\Zed\keymap.json` on Windows or
    `~/.config/zed/keymap.json` on macOS/Linux) merges Zed `keymap.json` sections directly into
    `keymap.jsonc`.
  - **Projects:** your projects with Open and Add a project, and what each project changes, with
    Reset and Open `.dove/settings.json`; Use ‹project›'s own flows and rules turns on or off
    whether its `.dove` flows may start on their own and its rules may let agents work without
    asking.
  - **About Dove:** version with build commit and date, What's new and Check now, GitHub and Discord, Report a bug (an issue with the
    version and system filled in), Suggest an idea, Contribute, Docs and the licenses of every
    dependency. When a newer GitHub release is found, a live **Update** pill appears in the top bar
    (showing download progress, **Restart to update** / **Close & run installer** once staged, or
    retry status on failure), a dot lights up on the settings gear, and the gear popover's row turns
    into an accented **Update to Dove …** / **Restart to update** action; clicking it (or **Help ›
    Check for Updates…**, **dove › Check for Updates…** on macOS, or **Check for updates** in
    `Ctrl+K`) opens the release notes inside Dove with **Update now** to download, SHA-256 verify,
    and install the matching package for your OS and architecture (or explains why manual update via
    GitHub is needed, such as a local Cargo build or read-only folder). You can also update from any
    terminal with `dove update` (`--check`, `--release`, `--source [DIR]`, `--relaunch`), which
    downloads and verifies published GitHub Releases or pulls and rebuilds a `make install` source
    checkout automatically. On the first launch after an upgrade or rebuild, a dismissible
    **Updated to Dove** corner banner lets you open **What's new** directly (also reachable from the
    Help/App menu and `Ctrl+K`).
- **Gear popover** (the gear in the top bar; it turns a little on hover) — theme, text size (also
  Ctrl++ / Ctrl+− / Ctrl+0 anywhere: every project window and file window scales), Layout ›, model for new tasks ›
  (search, starred, recent), what new tasks start in, this month's spend, All settings,
  Keyboard shortcuts, Tools and MCP servers, Check for updates (or live Update / Restart to update action), Docs, GitHub, Discord and Quit.
  - **Add a provider** lists every provider of the catalog's sign-in roster (ChatGPT, Claude,
    Z.AI, Kimi, OpenRouter, GitHub Copilot, Cursor, Gemini CLI, … ~100) with a dedicated
    **Subscriptions** category, top subscriptions surfaced in **Popular**, and direct switches
    inside Connect between paired API-key and subscription providers (Anthropic, OpenAI, Google,
    xAI, Z.AI). "Can't find yours?", right under the search, adds one that isn't listed with a
    link and a key (any OpenAI-compatible server); a search that finds nothing offers to add what
    you searched for, its name (or its address, when that is what you typed) filled in, by a click
    or Enter. A browser login waits
    with *Open the page again*, a paste field and Cancel; a device login shows its code big with
    Copy and *Open page*; logins of their own ask first (GitHub Enterprise domain, Snowflake
    account URL); logins with an account risk (Google Antigravity's suspensions) display their
    warning banner first. While no model was chosen for chats and new tasks, adding a provider or
    an OpenAI-compatible server goes on to picking one of its models for them (or *Skip*); a model
    already chosen stays as it is.
    When an external Agent Client Protocol (ACP) CLI such as Google Antigravity CLI (`agy`) is
    installed (on `PATH`, `/Applications/Gemini.app/Contents/Helpers/agy`, or `DOVE_AGY_PATH`),
    Dove also lists it under **CLI Agents** in the model picker (and offers it for explicit opt-in
    when no model is connected) and runs `agy acp` directly with your existing CLI sign-in,
    streaming text, thoughts, tool calls, plans and permission prompts; external ACP CLIs enforce
    their own tool policy and do not run Dove's Guards or Hold.
    Z.AI's redirect (`zcode://`) comes back to dove by itself while its login waits: on
    Windows dove is the link's handler for that long; on Linux dove becomes it for that long
    (a hidden `dove-url-zcode.desktop`, set with `xdg-mime`) unless another app already is; on
    macOS `dove.app` claims the scheme. Otherwise the paste field takes the redirect URL.
    Claude has two providers that can both be connected: *Claude (Pro/Max)* (`anthropic`, the
    subscription's browser sign-in or `ANTHROPIC_OAUTH_TOKEN`) and *Anthropic API*
    (`anthropic-api`, a Console key or `ANTHROPIC_API_KEY`, priced per token), with the same
    models; a role or flow node picks either (`anthropic/claude-…`, `anthropic-api/claude-…`). A
    key stored for Claude before the split moves to *Anthropic API* once, on open; when it was
    the only Claude credential it also stays, so settings naming `anthropic/…` keep working.
    Likewise `anthropic` falls back to `ANTHROPIC_API_KEY` without a subscription credential.
- **First launch** — on the very first launch (again from Help › Welcome) the window opens with
  no project on three steps. **Project**: open a folder, **Clone from GitHub** (any git link:
  what the repository is, through `gh` when it's on GitHub, where it goes, the whole history or
  only recent history; the clone's real progress with sizes, speed and time left, Cancel, and
  "Keep setting up" while it runs; when git can't get in, what it said, the SSH link and
  `gh auth login` in a terminal, Try again), or **New project** (Empty, Rust app or library,
  TypeScript, Python; git on by default); a folder without git is offered git; dropping a folder
  anywhere on the window works on every step, and later too. "Bring my settings" lists what
  comes over from VS Code or Cursor (theme, font, keys and the custom shortcuts Dove has a match
  for, editor settings, extensions Dove has built in) before anything changes; Settings' import
  brings the same shortcuts. A saved key shows in full with Show. **Connect a model**: a key found in the environment
  offered, popular providers as tiles (or **Subscriptions**, or those on this computer, or all of them, searchable),
  Anthropic, OpenAI, Google, xAI and Z.AI also offer "Have …? Sign in with it instead", and every sign-in provider is under Subscriptions and All;
  each key checked as it is typed (hidden, it shows its start and end, "sk-proj-•••7HcB", so a
  wrong paste can be told apart) and saved in the system's keychain (Windows Credential Manager, the macOS Keychain for Developer ID–signed builds; on Linux and local or self-signed macOS builds an encrypted file in dove's settings folder); Ollama and LM Studio
  found installed or running (Get Ollama, Check again); offline, keys are saved and checked once
  back. **Who does what**: a model for Ask AI, Lead, Worker, Reviewer, Tester, small jobs and
  suggestions, leaning toward best results, a balance or the lowest cost, with what each costs a
  typical use and a daily spend limit (the balance is picked by itself only while no job has a
  model of yours, and $5 a day suggested only on the very first launch: running the welcome
  again replaces nothing until you pick). "Open dove" lands in the Code tab with the README open
  and the Agents panel greeting: what was set up (the project and its files, the models, who
  does what and the limit) and three first things to try, over a box that reads "Ask AI, or
  describe a task" and starts on Ask (Always allow only if you chose it in Settings › Agents),
  until a task starts or New task;
  "Set this up later" or "Continue without AI" are fine too. Settings from before this first
  launch count as done.
- **macOS permissions** — on a Mac, the first launch has a fourth step, **Permissions**, and
  Settings has a **Permissions** page with the same rows: Notifications, Microphone (push-to-talk,
  only in builds with `voice`), Accessibility and Screen Recording (agents using your Mac),
  Full Disk Access and Developer Tools (both optional). Each row says what Dove does with it,
  whether it is on, and has one button:
  **Allow** brings up macOS's own prompt, **Open Settings** opens the right pane of System
  Settings (Full Disk Access and Developer Tools list Dove only once you add it with +, as their
  rows say). Rows turn on when you come back to Dove, without a restart; Screen Recording offers
  Restart Dove. The step shows a check once Notifications and (if listed) Microphone are on, or
  every row was answered; every row may be skipped. When macOS refuses microphone access, the
  dictation error has Open Settings. If a permission Dove had is off at the next launch (macOS forgets them when a
  new build is signed differently), Dove says so once, with the button that turns it on again.
  System Settings can still show such a permission switched on for the old build; for
  Accessibility and Screen Recording, **Allow** clears that entry before macOS asks again.
- **Closing while agents work** — closing the last window (×, Alt+F4, Ctrl+Shift+W), or the
  window's last project, while agents work in it asks once: keep them working (Dove stays in
  the tray), pause them (they go on when the project opens again) or stop them (their work
  stays to review). Quitting Dove asks one question for every window, naming each project
  with how many agents work in it and where (in the project folder, or on a task's own
  branch): pause them (they wait in Needs you with Resume when the project opens) or stop
  them, then Quit dove. Enter takes the highlighted answer, Esc cancels. "Don't ask again"
  keeps the answer in Settings › Projects › Closing a window.
- **Closing with unsaved files** — closing a window or a project, Quit and Settings' Restart now
  first ask once about the files with unsaved changes: Save (Save All), Don't Save or Cancel.
- **Opening a big project** — while its files are read, Files says which ignored folders it
  skips (from .gitignore) and greys them as "skipped", and the empty editor (or the Welcome
  tab of a project with no README) says files can be opened and edited already.
- **No project open** — the start screen: Open a folder (Ctrl+O), Clone from GitHub, New
  project (Ctrl+Alt+N), bringing VS Code's settings, Settings and AI and models (Settings opens
  in the start screen's place; leaving it comes back) on the left; the recent projects on the
  right, pinned first, each with its branch and when it was last opened, Open and New window on
  hover, double-click to open, right-click for Open, Open in a new window, Pin to the top, Show in
  File Explorer, Copy path and Remove from recent (Undo for a few seconds; the folder stays). A
  folder that moved offers Locate… or Remove. Find a project (Ctrl+F) filters by name and folder,
  and offers to open a folder when nothing matches. A folder dropped anywhere on the window opens
  and joins the recent projects. The project picker's All projects shows it too (Esc, a view
  tab or opening a file goes back to the project); opening a project that another window has
  open offers to switch to that window instead, and Open in a new window or `dove <folder>`
  brings that window up.
- **Files** (the explorer) — lazy tree of the folder with git colours and status dots, fuzzy
  filter over the whole (gitignore-aware) file index. Right-click a file, a folder or the
  empty area (the folder itself) for what applies: New file / New folder (into the folder
  clicked, the clicked file's folder, or the top), Rename (F2), Duplicate (`name copy.ext`),
  Delete (Del, or Cmd+Delete on macOS: moves it to the Recycle Bin, the Trash on macOS and Linux, after the in-app confirmation,
  Enter takes Move, its open tabs close), Copy path / Copy relative path, Reveal in File
  Explorer (Reveal in Finder on macOS), Open in
  terminal, and Open to the side for files; the ⋯ menu and an empty folder's buttons have New
  file / New folder too. New items and renames are named in a field in the tree, right where
  the item goes: Enter makes it (a path like `src/a/b.rs` makes the folders on the way and a
  new file opens), Esc or a click elsewhere cancels, and a name that exists or Windows can't
  hold says why under the field and keeps it open. A rename selects the name up to its
  extension, and an open file's tab and unsaved buffer follow it to the new path. The tree
  updates at once, with the new or renamed item selected and in view. Folders on SSH hosts
  are browse-only.
- **Editor** — tree-sitter highlighting (Rust, TS/TSX, JS, Python, JSON, TOML, Markdown,
  YAML, Bash, CSS, HTML), line numbers, dirty dot, Ctrl+S, cursor position in the pane
  header, CRLF preserved, unsaved-changes prompt on close. Right-click menu (drawn like the
  dock menu, with keycaps): cut, copy, paste, select all, copy path / relative path, reveal
  in Files, open a terminal in the file's folder, and ask Flock about the
  selection (Go to definition, type definition and implementation, code actions, Rename
  symbol and Format document only when a language server provides them).
- **Language servers** (`crates/dove-lsp`) — for C/C++ (clangd, given the build's
  `compile_commands.json` folder, else one dove makes from the project's sources and, on
  Windows, its Visual Studio projects, so References and the index span the whole project;
  none when clangd finds the project's own setup, a `compile_commands.json` or
  `compile_flags.txt` above a source or a `.clangd` naming a `CompilationDatabase`; with
  clang-tidy), Rust (rust-analyzer), Go (gopls),
  TypeScript/JavaScript (typescript-language-server), Python (pyright, else pylsp), JSON,
  CSS/SCSS/LESS and HTML (the vscode-langservers-extracted servers), YAML
  (yaml-language-server), TOML (taplo), Markdown (marksman), Shell (bash-language-server),
  Dockerfile, CMake (neocmakelsp) and Lua (lua-language-server): one per language and
  project, started without a console window when a matching file opens and restarted with
  backoff when it crashes. Edits sync incrementally; the editor gets hover, go to
  definition, completion and code actions; diagnostics fill the problems block under the
  tool that reported them (clangd, clang-tidy, rustc, …). The file pane's header shows
  "● clangd 22" while its server runs. Each of the following is there when the file's
  server says it can; asked for without that, a notice says which server can't.
  - **Rename symbol** (F2; Shift+F6 under the JetBrains keys, where F2 stays the next
    problem): a small input under the symbol with its name selected (what the server says a
    rename there renames). Enter renames it in every file, in the editors of the open ones
    (one undo step each) and on disk for the rest; Esc cancels. A name the server refuses
    is said under the input, which stays open.
  - **Go to symbol**: Ctrl+Shift+O lists the active file's symbols in Ctrl K (`@`), Ctrl+T
    the project's (asked of the project's running servers as you type), each with its kind,
    what it is in and its line; fuzzy-filtered, Enter opens the file at the symbol.
  - **Format document** (Shift+Alt+F): the server's formatting as one undo step, the
    cursor kept on its text. **Format when saving** (Settings › Editor, off by
    default) formats before every save; a server that fails or takes over 3 s is said and
    the file is saved as it is. Formatting asks for the file's indent (the status bar's
    "Spaces: 2" or "Tabs: 4"), so a server without its own config (`.clang-format`,
    `.editorconfig`, prettier) keeps the file's indentation.
  - **Signature help**: typing one of the server's trigger characters (`(`, `,`) shows the
    call's signature above the cursor with the parameter being typed highlighted, and what
    the server documents about it. It follows the cursor through the arguments and goes
    when the cursor leaves the call or on Esc.
  - **Go to type definition** and **Go to implementation** (Go menu, right-click menu,
    palette): one place opens; several (a trait's implementations) list in the references
    popover.
  - **The hover card**: resting the pointer on a name shows what the server says about it,
    and on a squiggle the problem with its quick fixes and Explain. It opens only while
    nothing else is open over the code: not with a menu, the references list, quick fixes,
    rename, the breakpoint editor or a completion list (in the pane beside it either), nor
    with the palette, Settings or another popup of the top bar or the status bar
    open; one of them opening closes a card that is up. What is open and not on
    screen (a list left in a tab that is no longer in front) holds nothing back. The
    pane's popovers take the pointer: the code under them is not hovered, and the wheel
    over them does not scroll it. The card stays while the pointer goes from the name
    into the card, and closes when the pointer moves on, on a press or a turn of the
    wheel outside the card, and on any key (text composed through an input method counts
    as one); a key pressed while the card is still on its way cancels it. While the
    debugger is paused, a card showing a variable's value stays through the keys that
    step or continue (F10, F11, F5), so the value can be watched; a card with no value
    closes on them like on any key.
  - **The registry** (`crates/dove-lsp/servers.toml`) is data, not code: each language's
    file globs and servers in order of preference; each server's program, arguments,
    version flag, root markers, initialization options, workspace settings and install
    recipe. JSON gets schemas for well-known files (`package.json`, `tsconfig.json`, …) and
    dove's own for `.dove/launch.json`; YAML picks GitHub workflows, compose files and more
    from the SchemaStore catalog; TOML knows `Cargo.toml` and `pyproject.toml`.
  - **Finding a server**: the program set for the language in Settings, then dove's own
    install, then PATH and the usual install folders.
  - **Installing**: opening a file whose server is missing shows a bar under the breadcrumb
    ("JSON support needs vscode-json-language-server · Install"), with progress, Cancel,
    the reason when it fails and Retry, "Don't ask for JSON" and a close button. Nothing is
    installed without that click. Servers go into dove's own folder,
    `%LOCALAPPDATA%\dove\servers\<server>\<version>` (`~/.local/share/dove/servers` on
    Linux): no administrator rights, nothing global, npm's and Go's caches kept there too.
    A download must match the SHA-256 pinned in the registry, an npm package its pinned
    integrity, and the program must run, before the folder is put in place; a failed or
    cancelled install leaves nothing behind and any earlier one as it was. npm servers run
    on Node.js: one on PATH (22.22 or newer), else dove installs its own with the first
    server that needs it. Servers built with Go or Python say so: Install Go (or Python) installs
    it with the system's package manager (winget, Homebrew, apt, dnf, pacman or zypper) in a
    terminal window, then looks everything up again; without one, Get Go links to it.
  - **Settings › Editor › Languages** lists every language with its server,
    version, where it was found and its state (running, installed, missing, failed, off),
    with Install, Update (when dove's install is older than the registry's version) and
    Remove, a switch to turn the language's server off, and its own program and arguments.
    Node.js has its own row with Install and Remove. C / C++, Rust, Go and Python also show their
    compiler as found ("clang 19.1.7", "stable 1.91.1 · rustup"); a missing one says "LLVM not
    installed" (Rust, Go, Python) with Install LLVM (Install Rust, …), which runs the package
    manager in a terminal window and looks everything up again when it closes.
  - `cargo test -p dove-lsp --test live -- --ignored` installs every server into the
    target folder and checks each answers on a small file (diagnostics, hover, completion).

  Ctrl+. (or clicking the inline diagnostic, or Show code actions)
  opens the quick-fix popover under the squiggle: the server's fixes (Enter applies one) and
  Explain with the agent (Tab), which starts Flock on the problem and its code. After an
  agent's `write` or `edit`, a server that already runs for the file (none is started for
  this) gets the new text, and for up to 1.5 s the agent waits for its word: errors the change
  brought on the changed lines or within three of them (up to five, `L<line>: message`) and a
  count of other new errors in the file are added to the result and shown on its card; a clean
  change adds nothing. `tools.editDiagnostics: false` in `config.json` turns it off.
- **Completion** — as VS Code's suggest widget: the server is asked once per word (or on a
  trigger character, or Ctrl+Space) and the editor filters and ranks the list as you type,
  fuzzy and camelCase-aware (`cdc` finds `count_description_chars`, typed characters in
  bold), by match, then the server's order; the preselected item or your last pick for the
  prefix starts highlighted. Rows show the kind's icon, the label's details and type; the
  panel beside shows the highlighted item's signature and documentation, fetched when it
  rests there. Enter, Tab or one of the item's commit characters (or the server's)
  accept; snippets select their placeholders, Tab / Shift+Tab move between them (mirrors
  edit together, choices open a menu) and Escape leaves; auto-imports and other additional
  edits come with the insertion, also when accepted before the server described the item.
  Files no server covers (Markdown, JSON, YAML, …), or whose server is starting or has
  nothing to offer, complete the words of the open documents in that language.
- **Ask AI inside the editor** — AI in the code itself, every change kept or undone a piece
  at a time:
  - **Suggestions as you type** — once typing pauses at the end of a line (or on the fresh
    line Enter leaves under code), gray text after the caret with "Tab accept all · Ctrl →
    one word · Esc dismiss · the model" (a model on your computer reads "on this
    computer"). Ctrl → takes the next word and leaves the
    rest. None show where they are off: Settings › Editor › AI suggestions off in (a
    language such as "Markdown", or files such as ".env files" or `*.md`), while paused,
    while a spending limit pauses agents, without a model picked for suggestions (or for
    one-shot actions; never the lead's), and on lines an agent is changing — there a note
    under the lines says so ("No suggestions on lines 40–43 while Worker changes them.
    Ctrl+I there asks to wait or take over.") while the caret is on them.
  - **Suggestions in the status bar** — "✦ Suggestions" (or "Suggestions off", "paused",
    "off here") opens a popover: on or off, the model, what a suggestion costs on it
    ("free · on this computer", "about $0.002 a suggestion"), the files they're off in
    (× takes one out, Add offers the front file's language and kind of file), Pause for 1
    hour (while paused: "Paused until 15:40" and Go on now) and All settings.
  - **The next edit** — after you rename a name on a line, the line shows green and the
    next place that still has the old name is pointed to under it ("↓ Tab jump to line 88
    · same rename", "2 more after that"), its line lit with what it becomes ("→ self.wait"). Tab jumps there
    with the old name selected (no selection toolbar over it), Tab again makes the same rename and points to the next;
    Esc lets it go. A suggestion showing or the completion menu keep Tab.
  - **Ctrl+I** — on a selection (or the caret's line) asks AI to change those lines as you
    say ("Ask AI" or "Worker" writes it). The answer streams into the lines as it comes
    ("Writing: …", Stop keeps what is written so far; the old lines not yet replaced dim
    below), and the code stays where it was. Done, the
    change shows in place as a diff: the bar says what was asked, how many changes and the
    model, with Undo all and Keep all (Ctrl Y); each change has its removed lines on red,
    its new ones on green with AI's purple in the gutter, and Undo / Keep beside it; the
    bar counts down ("1 change left · 1 kept", Undo the rest / Keep the rest). Ctrl Z takes
    back a line and the change follows; it ends when nothing is left to keep. A follow-up
    field under the change (“Follow up: “also add a test for it”” until you type) has AI rewrite just
    this change; changes already kept stay. A failed answer says why, with Try again.
    Ctrl+I on an empty line writes new code there ("Write code at line N"), marked until
    you keep it. On lines an agent is changing, Ctrl+I offers Wait (the change runs once
    the agent is done) or Take over.
  - **Explain** — the selection toolbar's, the right-click menu's and a problem's Explain
    answer in a card under the code, with the model and what it cost ("Haiku 5 · $0.001"),
    Continue in chat (the question and the lines go to the agents panel) and Esc to close.
  - **Fix with AI** — a problem's hover card writes the fix in place, as a Ctrl+I change to
    keep or undo.
- **Find and replace** — Ctrl F in a file: the find bar (the current match's line tinted),
  and with its replace row open (Ctrl H) Replace and "All N". The Search tab (Ctrl Shift F) finds across files:
  - **Fields** — match case, whole word and patterns (`.*`; `$1` in the replacement puts
    back what the brackets matched, and a bad pattern says what and where: "Unclosed
    bracket after settled"), Only and Skip under Filters (Files › Find in folder fills
    Only). ↓ in the field brings back recent searches, with "Clear recent searches".
  - **Results with a replacement** — "15 of 21 will change · 3 files": each line shows the
    old match on red and the new text on green; a file's box leaves it out (a dash when
    only some lines are left out), a line's hover button leaves that line out or brings it
    back; a file an agent is changing says "Worker is changing this file; waits for it".
    Large searches stop listing after 2,000 lines and counting at 10,000 matches, and
    suggest a filter.
  - **Replace preview** — takes the place of the front file's code: its changes in place,
    Replace all N, Skip file, and "N more changes in …".
  - **Replace N in M files** — open files change in their editor, others on disk; files an
    agent is changing are replaced once it is done. A card says what changed and what still
    waits, with Undo; one Ctrl Z in the Search tab undoes all of it, across files.
  - **Replace with AI** — describe the change ("rename the debounce field, not the
    function"): AI goes through the matches, picks the ones to change and says why it
    skipped the rest ("6 picked of 21 · Haiku 5 · $0.004"), with Ask AI's model (First
    launch's Who does what); click a line to pick or skip it, then Preview or Replace N.
  - **By meaning** — describe what you're looking for and press Enter (or Find it); AI
    searches and lists the places, best first, each with a short reason.
- **Git** — gutter and scrollbar marks for added/modified/deleted lines vs the index,
  "N vs index" badge, git panel with branch and ahead/behind, staged/unstaged files with
  per-file and bulk stage/unstage, line counts, commit box with amend.
- **Changes view** (the Changes tab, Ctrl+Alt+G) — everything not committed yet on one
  page. Left: the branch with Push (lit after a commit, red when rejected), Your changes
  with a box per file (whole, part — "2 of 3 blocks" — or not staged), what agents
  changed that nobody kept yet grouped by task with Keep all, the tasks ready to review,
  and the commit box: Write it (the message written by AI from the staged diff), Amend,
  and Commit with commit and push, commit to a new branch and undo last commit. Commits
  that take files kept from agents name them in an `Assisted-by:` trailer. Every commit
  runs the repository's git hooks, as in a terminal. Middle: the
  picked file's diff, Unified or Split, hunk by hunk under the code each is in, with Keep
  and Undo for an agent's hunk and Stage, Unstage and Undo for yours, the same for one
  line under the pointer or lines dragged over in the numbers, plus inline review comments
  (`+` in the gutter, `Comment` on the hover or selection bar, or `C`): an inline composer
  with optional code suggestions (Apply/Undo), Add to review (`Enter`), Send now
  (`Ctrl/Cmd+Enter`), in-thread agent replies and Resolve, and a bottom review bar to send
  pending comments together (`Ctrl/Cmd+Shift+Enter`). Right: History (the commit
  rail, Show more for older commits, a commit's ⋯ menu: show, explain, check out, branch from here, revert, copy hash,
  open on GitHub), Branches (find, new, switch, delete merged) and Pull requests (`gh`,
  with Pre-review with AI). Reviewing a task goes through its files with Viewed and Next
  file, Keep or Undo per file or all, and what the task was about; when every file is kept
  or undone the task is reviewed. A pull, merge, rebase, revert or cherry-pick that stops on
  a conflict shows the conflicts with Yours, Theirs, Keep both or Combine with AI, and the
  steps to finish or cancel it. A file with no
  conflict markers (fixed in the editor, not text, or deleted on one side) has Mark as
  resolved, or Keep and Delete when one side deleted it. Cancel asks before it throws the
  resolutions away.
- **Changes** (`crates/dove-diff`, `panes/diff_surface`, `panes/changes_view`; the
  `dove::OpenChanges` action) — the complete diff of a change in one scroll: every file
  with a header that stays at the top while its file scrolls under it, every line of both
  versions, unchanged code behind fold rows that open in place (Up, Down, All; folded again
  from the mark in the lane), word-level emphasis on paired lines, each side coloured from
  its own whole file, long lines wrapped (W) or scrolled sideways, an overview ruler of
  the changes on the scrollbar. Renamed, binary, image (side by side, swipe, onion) and
  generated files (collapsed at first, with the reason) each say what they are. Rows are
  drawn only while on screen and row heights are known without shaping, so a change of a
  hundred thousand rows scrolls like a small one; files are read, diffed and coloured off
  the UI thread and appear as they come. Text is selected by dragging in the code and
  whole lines in the number column (Shift click extends; a selection may cross folds and
  files, and Ctrl+C copies the lines themselves, folded ones included). Ctrl+F finds in
  the whole change and opens the fold a match is behind. J / K go to the next and previous
  change, ] / [ to the next and previous file, X opens the fold under the pointer, Z folds
  it again, V marks the file viewed, O opens it in the editor. Over a name on the new side
  the editor's hover card shows, and F12 or Ctrl+click goes to the definition, while that
  side is the file as it is on disk.
  L shows the two sides side by side (and back): a changed line beside what it became,
  nothing beside a line that was only added or removed, each side with its own numbers,
  and a selection that stays on its side. The layout picked is remembered.
  The bar under the pane's header says what is compared and picks something else: the
  working tree, what is staged, the checked-out branch against the trunk, another branch,
  a recent commit, any two revisions, or an agent's change (with a second chip for its
  range of edits). The same bar switches Unified and Split, Wrap, Hide whitespace (H) and
  Expand all (Shift+X); in a narrow pane its buttons are icons. The pane's header counts
  files, added and removed lines, files viewed, and for an agent's change the changes
  kept. The files panel at the left is the change as a folder tree (single-folder chains
  merged) with each file's status, counts and viewed mark; it marks the file at the top of
  the scroll and the others on screen, a click goes to a file, `/` filters, and it can be
  hidden or dragged wider.
  The change under the pointer, and the one J / K are on, has a bar of what can be done
  to it: Stage (S or Space) and Discard (U) in the working tree, Unstage in what is
  staged, Keep (Y, taken back with Shift+Y) and Undo (U) for an agent's change; with
  lines picked in the number column the bar acts on those lines alone. A kept change
  stays in the diff with a Kept mark; Ctrl+Y keeps every change and settles it. What
  Discard or Undo threw away can be put back (Shift+U, or the pill at the bottom). A
  file's ⋯ menu does the same to the whole file or to every file, copies its path, and
  collapses or shows every file.
  A file whose new side is the file on disk (the working tree, an agent's change) can be
  edited where it is read: Edit on its header, E or Enter turn its rows into the code
  editor on that file, at the file's full height and in the same scroll, with the changed
  lines marked in the gutter and the language server's hover and go to definition. The
  text is written a moment after the last key and on Ctrl+S (never over a change somebody
  else made to the file meanwhile, unless Ctrl+S asks for it: the header says when the
  file changed on disk under the editor); Done or Esc shows the diff again, worked out
  for what was written. Collapsing the file or marking it viewed does the same first.
  Review comments (`crates/dove-review`, `panes/review`) sit on the lines they are about.
  C comments on the selected lines, the line under the pointer or the change the keys are
  on; a click or a drag in the lane (left of the numbers, where a + shows on hover) does
  the same, and so does Comment on a change's or a selection's bar. The composer opens as
  a row of the diff under the lines, addressed to the change's agent (or the agent a new
  session would start; the chip picks another). Enter adds the comment to the review, Esc
  keeps it as a one-line draft (Continue, Discard), Alt+S adds a suggested replacement
  for the lines, and Ctrl+Alt+Enter applies your own suggestion to the file yourself (Undo
  on the block puts the lines back). The lane shows each thread's state (draft, pending,
  resolved, outdated) and a bar down its range; a fold row says how many threads it hides
  and opens just enough to show one, file headers and the files tree count them. A thread
  whose lines another edit changed goes outdated and offers Move to (where its text is
  now) and Resolve (Alt+R, which also reopens). F7 / Shift+F7 go from thread to thread, R
  edits a pending comment or writes in a sent thread. The review bar under the diff counts
  the comments and what is pending; the Threads list under the files tree shows them all,
  open or resolved, and goes to one on a click or Enter. Threads follow their lines as the
  files change and are kept beside the repository (`.git/dove-review/`) for a git
  comparison, or in dove's folder by session for an agent's change. Send (Ctrl+Shift+Enter)
  delivers one message per agent addressed, Send now (Ctrl+Enter) a single comment: a
  prompt to an idle agent, a steer to a working one; a Flock worker gets it on the bus while
  it runs, or its lead revives it with the review (`task` with `resume`) once it finished.
  The message ends by asking the agent to answer each thread in a paragraph that starts
  with its id (`[t5] …`); those answers land in their threads, and when the turn ends a
  thread left unanswered gets the agent's last words. Threads are "sent", then "working"
  (the marker breathes, the card glows, the bar times it; Stop cancels the turn) from the
  agent's first tool call or reply, then "to check". Its edits to a file while it answers
  threads on it are linked to them ("Edit 5 gutter.rs +1 −1 · View edit" opens that edit's
  own diff; the bar takes you back to the whole change), and the threads follow the code it
  put in their place. The field under a sent thread adds to it, steers the agent, or
  replies (which sends the thread back to it). A Flock reviewer's `issues` arrive as
  finding threads by severity: Send to the change's author, Add to review, or Dismiss.
  Applying your own suggestion on a thread already sent tells the agent to drop it, and
  Undo sends it again. Keep (also Ctrl+Y) asks first while comments were never sent or
  answers never checked. Review all on an agent's Changes card and Review diff on the
  dashboard open this view on that session's change: the agent's own until it hands work
  to workers, then "Flock and its
  workers' change", which has a review of its own beside each agent's in the menu above
  the diff. A pane open on the agent's change when it first hands work out moves on to
  everyone's, unless you commented there: then it stays and says where the other is. Show
  full on a work log's edit opens it on that edit alone. The same diff surface is an
  isolated worker's Review diff.
- **Flow board** (palette: Flow board) — the Flow view (the board and its card pane):
  the project's work as cards in Backlog / In
  progress / Review / Merged. Cards come from GitHub issues and pull requests through `gh`
  when it is signed in (reviews, CI checks, linked issues, the open milestone as the
  sprint), from `TODO.md` as a local backlog (`- [ ] KES-142: title #label @who`, indented
  checkboxes as its checklist), and from local git (branches with ahead/behind, last
  commit and merged state, uncommitted work on the default branch). Without GitHub it
  works on local data and offers Install GitHub CLI / Connect GitHub / Publish to GitHub
  (runs `gh` in a terminal). Dragging a card runs the transition the workflow strip shows
  (`.dove/flow.json`): create the branch, push and open a draft PR, squash-merge and
  close the issue or check off the item, or locally squash-merge; external and
  destructive steps ask first. Board, List and Timeline views, filters, New items and
  branches; cards show their language, labels, owner, age, CI dots (the PR's checks, else
  the local Build/Check/Test results on that branch) and the agent sessions on their
  branch. The card pane shows the description, the checklist (checked in `TODO.md` or the
  issue body), the branch's commits, its checks with Open problems, its agents, and the
  next step with buttons (Fix with agent, Move to Review, Mark ready, Merge…). The editor
  group's ⋯ menu has Copy link while the card pane is in front (its issue or PR URL, else
  the branch).
- **Pull requests** (`github/`, `panes/pull_requests`; palette: Pull requests) — a block
  with the project's pull requests through `gh`, as the user signed in there (dove holds no
  token): Waiting for your review, Yours, Recently merged (folded). Rows show the review
  state, the checks (✓ 12/12, running 4/9, ✗ 1 failing) and the comments by others (yours
  don't count), with a dot for comments since you last opened the PR. A filter, Refresh, and a minute's refresh while
  the block is drawn (a hidden block asks nothing). Enter or a click opens the PR in the
  Changes view, R with the Submit review popover up, F asks Flock to address its review.
  In Changes a PR is its head against where it left its base, fetched into
  `refs/dove/pr/<n>/{head,base}` (the checkout is never switched), under a header with
  its title, author, head → base, checks, threads, Submit review and Open on GitHub.
  GitHub's review threads sit on their lines (outdated ones under their file) with Reply
  and Resolve / Unresolve straight to GitHub; a comment you write on a line is Pending,
  kept in `<git dir>/dove-pr/drafts/` until Submit review (Comment, Approve or Request
  changes, with a summary) posts them all as one review. When each PR was last seen is
  `<git dir>/dove-pr/seen.json`. Without `gh`, signed out, with no GitHub remote or rate
  limited, the block says so and how to fix it.
- **Flock on pull requests** (`pr_flock/`; `design/app/pr-3-flock.png`) — through `gh` as
  the signed-in user.
  - **Open pull request** (a task's review in the Changes view: "Open PR" beside "Open chat"
    over About this task; the Git panel's pull-request button, the inbox's New, palette: Open
    pull request…): a sheet with From
    and Into branch selects, the title, the description (from a task's review written from
    its run, marked "Written from the task's run": the task's last answer, a line per
    worker's result, "Made with dove · N agents · T"; else
    from the branch's commits), all editable, Open as draft and reviewers picked from the
    repository's collaborators. Open PR ↵ (Enter, or Ctrl+Enter in the description) pushes
    the branch and runs `gh pr create`. Without `gh`, a sign-in or a GitHub remote a notice
    says what is missing instead.
  - **Ask Flock to address the review** (the inbox's F, the PR header's button): every
    unresolved review thread becomes one job for a Flock worker on the PR's branch, checked
    out detached in a worktree of dove's own (local data, `pr-runs/`), so the user's
    checkout and branches never change. The lead gets the jobs as a brief with the
    workers' names and tasks. When a worker finishes, dove commits the files it edited,
    pushes the commit to the PR's branch and only then replies on its thread with what
    the worker said it changed and the commit; a rejected push takes the commit back,
    replies nothing and marks the job failed. Threads are never resolved by dove. The
    run's Flock card lists the jobs (who said what where, the commit or what the worker is
    doing, pushed / working), "Review pushed fixes" opens the PR in Changes, and each
    reply posted shows under the card.
- **Build and problems** (`crates/dove-build`) — detects Cargo, CMake (configured into
  `build/` when it isn't yet), ninja, make, Go and npm/pnpm/yarn/bun scripts. Build, Check
  and Test run without a console window and stream into the build block with the tools'
  colours, ninja/make/cargo progress, the duration, Stop / Rerun and Build on save (Build,
  Check, Test and Clear output are in the block's ⋯ menu). Paths in the log are relative
  to the project, and the compiler command ninja echoes after `FAILED:` folds behind a
  "› command" toggle on that line.
  The Run view names the target and its configuration ("kestrel · debug build", read from
  CMake's file API, `cargo metadata` or `go list`).
  Run (F5) builds that target and runs it in a terminal tab (the same tab again while it
  is open); the flask runs every test in the test explorer.
  Diagnostics from cargo's JSON, gcc, clang and clang-tidy, MSVC and tsc, CMake, go build,
  vet and test, and eslint fill the problems block (grouped by file, error and warning
  toggles, a chip per tool, search; clicking one opens the file at its line) and the
  editor's squiggles and scrollbar marks; F8 steps through them. A failed build opens the
  problems block at its first error without taking focus (Settings › Editor › Languages turns this
  off). The status bar's problems item shows the error count.
  A program the Run view started shows its CPU, memory, threads and handles (open files on
  macOS and Linux) under its sparklines on every OS, and a background command whose port is
  taken names the program holding it (on Linux read from `/proc`, no `lsof` needed). A
  background command line reaches the system shell as written, quotes included (`cmd` on
  Windows, `sh` elsewhere).
- **Test explorer** (`crates/dove-tests`) — one explorer for every test runner the folder
  uses: `cargo test` (or cargo nextest when installed), `go test`, CTest, pytest, vitest,
  jest, `node --test` and `dotnet test`, each found by its project markers and tool. Folders
  with no runner can have a test command of their own (⋯ → Add a test command), read as
  regex lines, TAP or a JUnit XML report. Tests are listed project › package › file › test
  (⋯ groups by project or file), filtered by text and status, and run all, by group, one
  at a time, failed only or again; results stream in live with status icons, times,
  pass/fail/skip totals and progress. Compiled tests are built before they run: cargo, go and
  dotnet build as they test, and a CTest run starts with `cmake --build` on its build folder
  (as the Run view's Test job does); when that build fails the tests don't run and the
  project reads "ctest · build failed". Watch reruns a
  project's tests when one of its files is saved. The test result pane shows a failure's
  message, expected and actual values side by side (with the difference for numbers), where
  it failed as a link, the captured output and Fix with agent; Debug test starts dove's
  debugger on that one test. Failures and test build errors also fill the problems block,
  so the failing line is marked in the editor.
- **Terminal** (`crates/dove-terminal`) — alacritty_terminal grid on ConPTY (Unix pty
  elsewhere) running pwsh → Windows PowerShell → cmd (or `$SHELL`), true colour, cursor
  shapes, 10k-line scrollback, mouse selection, copy/paste, resize propagation, many
  terminals as tabs or splits. Terminals are kept by the **persistence daemon**: `dove
  --daemon` (started on demand, from a copy of dove in `%LOCALAPPDATA%\dove\daemon\<build>`
  so the app's exe stays replaceable) owns every PTY, so blocks keep running with the window
  closed; reopening reattaches them with their scrollback ("Back on studio · 4 blocks resumed
  with scrollback · offline 2.1 s"). Each build has its own daemon (the handshake checks the
  build): a new build starts its own for new blocks and reattaches older blocks through
  their daemon. A daemon exits after 10 minutes with no shell still running in it and no dove
  connected; one whose shells still run stays. A block whose daemon is gone comes back as a fresh
  shell in the same folder; without any daemon a terminal runs a PTY of its own. The daemon
  always runs with your own rights: on Windows a dove running as administrator keeps its
  terminals itself, so they end when it closes, and a daemon that runs with other rights than
  dove (one an earlier version started as administrator) is left alone, its blocks coming back
  as fresh shells. On Windows a program run in a terminal that can't start (a missing DLL)
  gets Windows' own "System Error"
  box, as in any terminal; everything dove starts by itself (toolchain detection, language
  servers, builds, an agent's commands) exits quietly instead and is reported where it ran: a
  build's log says `could not start …: a DLL it needs was not found`. A terminal running
  without the daemon is quiet too.
  **Settings › Terminal › Shell** lists the shells found on this PC (PowerShell,
  Command Prompt, Git Bash, each WSL distro; zsh, bash, fish elsewhere) and picks the one
  new terminals run; the bottom panel's + menu marks it "default" and ends with Terminal
  settings… to get there.
- **Remote hosts** (`crates/dove-remote`) — a project can live on this PC, an SSH host from
  `~/.ssh/config` or a WSL distro (`wsl -l -v`). The host switcher (Ctrl+Shift+J, or the
  host item in the status bar on a remote host: the host, a green or red dot and its
  latency) lists every host with its transport and
  latency (a TCP connect; Tailscale addresses are named) and its sessions (folders with
  running blocks, "4 blocks · up 3 d"); "Add a host…" adds `user@host[:port]` to
  `~/.ssh/config`. On an SSH host terminals run the system `ssh -tt` (keys, agents and
  ProxyJump just work) and files are browsed and edited over SFTP (russh with the ssh-agent
  or unencrypted `~/.ssh` keys, checked against `known_hosts`; else `ssh -s <host> sftp`); on
  WSL terminals run `wsl.exe -d <distro>` and files are `\\wsl.localhost\<distro>` paths.
  Crumbs, file headers and terminal tabs show the host. The daemon runs on this PC: SSH
  blocks survive the window, not this PC going away (no `dove remote serve` yet).
- **Live Share** (`crates/dove-share`, `crates/dove-agent/src/team`, `src/live_share`) —
  teammates working on one repository, each in their own dove, see each other's work and their
  agents coordinate instead of colliding. **Work with a teammate** in the Agents page's header
  (its icon in a narrow window) says what it does and offers Start and Join; while a session is
  on it reads **Team** and opens the Team block. Ctrl K finds both by "teammate",
  "collaborate", "pair" or "together" too. "Start Live Share" (there, palette, Flock menu)
  shares the shown project's git repository, copies a `dove://join/…` link and says what the
  teammate does with it: they open the same repository (their own clone), run "Join Live
  Share…" and paste it. The host lets each person in from a card ("Hana wants to join Live
  Share", with the key the joining dove shows; Allow / Deny, also in the Team block). Doves
  connect peer to peer over iroh (QUIC,
  encrypted, hole punching; no server of ours): Settings › General › Sharing › Network is Public
  (across networks, through an encrypted relay when no direct path can be made) or Local
  (same network or VPN only). **What's shared**: every dove's branch, where it left the
  default branch, and every changed file (committed on the branch, staged, unstaged,
  untracked) with its base and current text (at most 200 files, 1 MiB a file, 16 MiB in
  all; binary files by hash), again whenever git or an agent changes something; and its
  agents, which join every other dove's Flock bus as `@<handle>/<name>` (`@alice/Flock`,
  `@alice` for her lead) so `message`, `ask_agent`, `answer` and `agents` work across
  machines. A handle is the first name lowercased (Settings › General › Sharing › Your name, else git's
  `user.name`), with the start of the key added when two people share it. **Conflicts**:
  before an agent's edit or write runs, it is test-merged against each teammate's version of
  the file; where both change the same or touching lines differently the edit is stopped and
  the agent told whose work it would hit (their agent, its task, both sides' lines) and to
  agree with that agent first; once it has asked, the edit goes through. Settings › General ›
  Sharing › Conflicting edits › "Ask me first" pauses for you instead (`guards.teamAskFirst`). The status bar's
  "Live Share · N" item (green dot: every connection direct, yellow: one is relayed, grey:
  waiting for teammates) opens the **Team
  block**: the session (link, Copy, Stop or Leave), the people with their branch, files and
  agents, the conflicts predicted between your work and theirs, and a health check per
  teammate (same repository, dove version, connection, agents answering, conflicts) run when
  someone joins and with Check again; its summary goes to your agents' leads and a toast
  ("Alice joined. 2 files you both changed, 1 conflict predicted."). Stopping ends the
  session for everyone (host) or leaves it (guest). One session at a time, on a repository
  on this PC.
- **Markdown block** — Rendered/Source toggle in the pane header (headings, lists, task
  checkboxes, code spans, highlighted blocks, relative/local images, and clickable local file,
  folder, and web links). Highlighting text in Rendered view shows a floating selection toolbar
  (**Ask**, **Explain**, **Add to chat**, **Copy**) and right-click menu, and maps the selection
  back to its Markdown source line range for `Ctrl+I` and chat quotes.
- **Image block** — PNG, JPEG, GIF (animated), WebP, BMP, ICO, TIFF and SVG files (and a
  binary file whose first bytes are a picture's) open as the picture, fitted to the pane
  (never past 100%) on a checkerboard for transparency. The bar under it shows the pixel
  size, file size and format and zooms: Fit, 100% (a pixel per screen pixel), out, in;
  Ctrl+= / Ctrl+- / Ctrl+0, or Ctrl+wheel around the pointer. A picture larger than the pane
  pans by dragging or with the wheel. Reading and decoding happen off the UI thread (with
  halved copies for zoomed-out views; an SVG is rasterized again for the zoom); the picture
  reloads when the file changes on disk, and a file that doesn't decode says why. An SVG
  has an Image/Source toggle. Nothing draws at rest; a GIF plays only while it is shown.
- **Themes and motion** (`crates/dove-theme`) — data-driven built-in themes (Dark, Light,
  Gruvbox Dark, Ayu Light, Nord, Catppuccin Mocha) plus custom user `.json`/`.jsonc` themes in
  `<config>/dove/themes/` (with reusable `vars` palette aliases, partial overrides that inherit
  cleanly from Dark or Light defaults, Draft 2019-09 JSON Schema autocomplete, and safe hot-reload
  that keeps the previous valid theme active with a warning toast if a file has invalid JSON).
  Semantic surfaces (`surface_subtle`, `surface_hover`, `surface_active`, `surface_selected`),
  borders (`border_subtle`, `border_default`, `border_strong`), theme-aware tooltips/scrims,
  WCAG-safe button foregrounds (`on_accent`, `on_danger`, `on_warning`, `on_success`), and
  hue-steered OKLCH `agent_roles` colors are derived perceptually in OKLab/OKLCH so any tinted
  dark, light, or high-contrast theme stays legible without hex lookup tables or hardcoded UI
  color bypasses. `SyntaxTheme` maps full dotted tree-sitter capture scopes with O(1) style IDs,
  longest dot-prefix fallback (`function.method.call` → `function.method` → `function`), and
  theme-driven `font_style`, `font_weight`, `underline`, `strikethrough`, and `background_color`.
  **VS Code & Zed theme import** (`Theme: Import VS Code or Zed theme…` in Ctrl+K, the Import
  button in Settings › Appearance, and VS Code settings import) converts VS Code workbench
  `colors` + TextMate `tokenColors` and Zed theme families into Dove theme files in
  `<config>/dove/themes/` with OKLab-derived Flow, Flame, and agent role tokens.
  `appearance.theme` supports both flat names and dual dark/light auto-slots (`{ "mode": "system",
  "dark": "gruvbox-dark", "light": "ayu-light" }`), `appearance.theme_overrides` layers global
  or per-theme overrides in `settings.jsonc`, and `appearance.color_blind_mode` shifts added diff
  green toward distinguishable cyan-blue in OKLCH. Hovering theme cards in Settings › Appearance or
  browsing `Theme:` commands in Ctrl+K previews live and reverts cleanly on leave/Esc. Choosing an
  accent colour updates `accent`/`link`/`on_accent` without overwriting literal semantic `blue`;
  motion springs/eases scaled by the Pace setting (Calm / Balanced / Fast) apply on top, and the
  taskbar icon follows the active light/dark appearance.
- **Design system & Component Preview** (`crates/dove/src/kit/`) — all UI controls consolidate into
  one canonical `kit/` design system backed by semantic `Color` roles, five `ElevationIndex` tiers
  (`Background`, `Surface`, `EditorSurface`, `ElevatedSurface`, `ModalSurface`), and
  density-responsive `UiDensity` (`compact` / `default` / `comfortable`), `DynamicSpacing`,
  `RadiusScale`, and `TextScale` ramps. Shared primitives (`Btn`, `IconBtn`, `Segmented`, `Toggle`,
  `Checkbox` with binary and `Indeterminate` states, `Select` with shared `Popup`, `Stepper`,
  `TextField`, `ChipsField`, `Card`, `Section`, `SettingRow`, `Dialog`, `Banner`, `Link`, `Tabs`,
  `Menu`, badges, spinners, and progress rings) replace legacy overlapping button/toggle/settings
  mini-kits across the app. **Developer: Component Preview** (`dove::OpenComponentPreview`, Ctrl+K,
  or Settings › Appearance › Component Preview) opens an interactive in-app Storybook panel with a
  searchable component catalogue, live theme switcher, and live `UiDensity` switcher.
- **Desktop dock** (Windows, and Linux under X11; not macOS, whose windows can't take the
  mouse in only part of themselves, nor Wayland) — when dove is minimized while agents run (or always, per
  Settings › Agents › Desktop dock), a small glass bar floats on the desktop: the dove mark (click
  restores the window, double-click maximizes it or opens the agents manager, per setting),
  an avatar with a progress ring for each session and Flock worker (+N past three), "N needs
  you" and "N working · $cost". A question shows as a toast over it with Deny / Always /
  Allow once; done, failed and edit toasts follow the "Notify me when" chips, and a
  system notification is posted when a full-screen app hides the dock (a click opens that agent). Hovering expands
  it into the project, branch and spend, the question, every agent with its progress and
  cost, and a "Steer …" field for the picked or lead agent; it stays open while that field
  has the keys or holds text or attachments, and after a send until the pointer leaves
  (typing doesn't count as the pointer leaving). Drag it anywhere: the guides
  show the eight snap points (corners and edge centres, 48 px magnet, 16 px margin); the
  left and right edges turn it vertical, with a hover card per agent. Its place is kept
  per monitor; size, opacity and staying on top are settings.
- **Debugger** (`crates/dove-dap`, `panes/debug`) — any language through the Debug Adapter
  Protocol: lldb-dap or CodeLLDB (C, C++, Rust, Zig, Swift), Delve (Go), debugpy (Python),
  vscode-js-debug (JavaScript, TypeScript, with its child sessions) and netcoredbg (.NET),
  picked by what the project builds; a missing adapter is offered for install in the Debug
  pane (go install, pip, or the GitHub release) with progress and Cancel. F5 builds what
  Run runs and debugs it (`.dove/launch.json`, or `.vscode/launch.json`, overrides it; a
  Python or JS file in front is debugged as a script); "Attach to process" lists the
  running processes with their runtime. The Debug pane shows threads (goroutines for Go),
  the call stack, variables read as they are opened, watch expressions, breakpoints with
  on/off switches and the adapter's exception breakpoints; the debug console evaluates in
  the selected frame. In the editor: click the lane right of the line numbers (or F9) for
  a breakpoint, right-click for a condition, hit count or log message (a logpoint); the
  execution line is tinted with an arrow, values show at the ends of the function's lines,
  and a glass toolbar floats over the file with Continue, the steps, Restart and Stop. A
  frame with no source file on this computer (a system DLL's, a runtime built elsewhere)
  opens its function's disassembly as the adapter serves it, with the current instruction
  marked the same way, and steps there go one instruction; a watch that can't resolve in
  such a frame says "not available in this frame". Breakpoints and watches are kept per
  project.
- **Disassembly** (`crates/dove-disasm`, `panes/disasm`; Ctrl+Alt+D, the editor's right-click
  "Show disassembly", or the palette's "Show disassembly") — the function at the cursor,
  found in the build's output (PE, ELF, Mach-O; lines from DWARF, `.dSYM` or the PDB) and
  disassembled with llvm-objdump, opens in an **Assembly** pane right of the file: each
  source line and its instructions share a colour band (in the editor too), jump arrows,
  register highlighting on hover, an instruction tooltip (what it does, latency and ports),
  the profiler's hot instructions, and Asm / LLVM IR / Opt remarks views (clang, GCC via
  `compile_commands.json`, `cargo rustc`, `go build`); ⋯ picks another function or binary,
  and the editor group's ⋯ menu has Reload the binary while the Assembly pane is in front.
  The **Loop analysis** pane under it runs llvm-mca on the loop around the selection
  (cycles per iteration, IPC, vector width, the bottleneck, branches and loads) and compares
  it with an -O3, -O2 or native-CPU build; the compiler's "not vectorized" remarks show as
  pills in the editor. Missing LLVM tools are offered for install (the system's package manager: winget, Homebrew, apt, dnf, pacman or zypper; or rustup).


## Keybindings

On macOS, Cmd takes Ctrl's place in dove's own shortcuts (Cmd+K, Cmd+S, Cmd+Shift+B), except
Ctrl+Tab, Ctrl+\`, Ctrl+Space, Ctrl+F5 and Ctrl+Alt+D, whose Cmd chords macOS keeps for itself,
and keys that belong to the terminal or to Vim's Ctrl+W. The palette and the menu bar show ⌘.

| Keys | Command |
| --- | --- |
| Ctrl+K | Ctrl K: files, symbols, tasks, settings and commands, or ask AI |
| Ctrl+Shift+P | Ctrl K: commands |
| Ctrl+P | Ctrl K: files |
| Ctrl+, | Settings |
| Ctrl+Tab | Nest overview (hold Ctrl, Tab to step, release to open) |
| Alt+1 … Alt+9 | Focus the Nth tab of the editor group last focused |
| Ctrl+O | Open folder (as a new project of the window) |
| Ctrl+Shift+Space | Project picker: open and recent projects, Open folder…, Clone a repository…, New window (Alt+1 … Alt+9 inside it show the Nth open project) |
| Ctrl+Shift+J | Host switcher: this PC, SSH hosts, WSL, and their sessions |
| Ctrl+S | Save file |
| Ctrl+W | Close the focused block (a file asks to save first). In a terminal on Windows and Linux it's Ctrl+Shift+W, since Ctrl+W belongs to the shell. On macOS, with no block left, Cmd+W closes the window |
| Ctrl+Shift+W, Alt+F4 (Cmd+Shift+W on macOS) | Close the window |
| Ctrl+Shift+V | Markdown preview (rendered view) |
| Ctrl+= / Ctrl+- / Ctrl+0 (image) | Zoom the picture in / out / fit it to the pane |
| Alt+Shift+C / Ctrl+Alt+Shift+C (editor) | Copy the file's path / relative path |
| Alt+Shift+R (editor) | Reveal the file in the files block |
| Ctrl+Alt+\` (editor) | Terminal in the file's folder |
| Ctrl+I (editor) | Change the selected lines (or write code on an empty line) with AI, in place |
| Ctrl+. (editor) | Quick fix for the problem under the cursor |
| F2 (editor) | Rename the symbol at the cursor |
| Shift+Alt+F (editor) | Format the document |
| Ctrl+Shift+O | Ctrl K: the active file's symbols |
| Ctrl+T | Ctrl K: the project's symbols (in a terminal on Windows and Linux Ctrl+T stays the shell's) |
| Ctrl+Shift+\` | New terminal |
| Ctrl+\` | Toggle terminal dock |
| Ctrl+\\ / Ctrl+Shift+\\ | Split focused pane right / down with a terminal |
| Ctrl+B | Toggle the files block (in a path popover: pin that folder) |
| F2 / Del (files block) | Rename the selected file or folder / move it to the Recycle Bin (on macOS and Linux: the Trash; on macOS also with Cmd+Delete) |
| Ctrl+Shift+G | Toggle git panel |
| Ctrl+Alt+G | Changes view |
| Esc (tool view) | Back to the code view (when the pane has no use for Esc) |
| Ctrl+Shift+B / Ctrl+Alt+B | Build / check the project |
| Ctrl+Shift+T / Ctrl+Alt+T | Run every test / rerun failed tests (test explorer) |
| F5 | Build and debug the selected target (continue when paused) |
| Ctrl+F5 | Build and run the selected target without the debugger |
| Ctrl+Alt+D | Show disassembly of the function at the cursor (assembly and loop analysis) |
| F9 (editor) | Toggle a breakpoint on the cursor's line |
| F10 / F11 / Shift+F11 | Step over / into / out |
| Shift+F5 / Ctrl+Shift+F5 / F6 | Stop / restart / pause debugging |
| Ctrl+Shift+M | Problems block |
| F8 / Shift+F8 | Next / previous problem |
| Ctrl+Shift+A | New agent (Flock, in a new block) |
| Alt+A / Alt+D / Alt+W (agents panel, a request's card) | Allow / deny / allow for the rest of the task the request on screen; elsewhere the keys type or reach the shell |
| Alt+Shift+A | Agents manager |
| Ctrl+Enter (commit box, in the message too) | Commit staged changes |
| Ctrl+Shift+Enter (Changes commit box) | Commit staged changes and push |
| Shift+Esc | Maximize / restore pane |
| Ctrl+Shift+C / Ctrl+Shift+V, Shift+Insert (terminal) | Copy / paste (on Windows also Ctrl+C with a selection / Ctrl+V; on Linux plain Ctrl+C and Ctrl+V stay the shell's) |
| Ctrl+Shift+L (terminal) | Add the selection, or the latest output, to the agent chat. Ctrl+L, Ctrl+G, Ctrl+N, Ctrl+J, Ctrl+Q and Ctrl+/ stay the shell's |
| Shift+PageUp / PageDown (terminal) | Scroll back |

### Named commands & bookmarks (`keymap.jsonc` / Command Palette)

Every editor, navigation, and git action is exposed as a stable `dove::*` command in the Command Palette (`>`), `CommandRegistry`, and `keymap.jsonc`'s live JSON Schema so Vim leader mappings and custom chords bind cleanly:

- **Comments (`dove::ToggleComments`, alias `dove::ToggleLineComment`):** toggles line comments on the cursor line or full/multi-line selections across languages, and toggles block comments (`/* ... */`, `<!-- ... -->`, `{- ... -}`, `--[[ ... ]]`) around mid-line partial selections or block-comment-only languages.
- **Git hunks (`dove::StageHunk`, `dove::ResetHunk`, `dove::PreviewHunk`, `dove::ToggleBlame`):** stage the hunk (or selected lines within a hunk) directly into the git index, reset the hunk back to the index inside the editor buffer with full undo support, or toggle an inline diff hunk preview card (`LineGap`) with Stage / Reset / Close controls.
- **Bookmarks (`dove::ToggleBookmark`, `dove::NextBookmark`, `dove::PreviousBookmark`, `dove::ListBookmarks`):** mark and unmark lines per project (persisted in `state.json`), highlighted in the gutter and scrollbar overview ruler, tracking line insertions/deletions automatically. Cycle forward/backward across files with wrap-around, or browse and fuzzy-jump to bookmarks via the Command Palette (`'` prefix or `List bookmarks…`).
- **Spatial pane focus & tab cycling (`dove::FocusPaneLeft`, `dove::FocusPaneRight`, `dove::FocusPaneUp`, `dove::FocusPaneDown`, `dove::NextTab`, `dove::PreviousTab`):** move focus spatially to the nearest visible pane across splits and open docks from any pane (editor, terminal, explorer, git, agent), and wrap-cycle tabs inside the focused pane group.
- **Editor & sidebar helpers (`dove::CopyFileLocation`, `dove::SelectAll`, `dove::FindInFile`, `dove::ToggleOutline`, `dove::FocusExplorer`, `dove::ToggleLeftDock`, `dove::ToggleRightDock`, `dove::AcceptInlineSuggestion`, `dove::AcceptInlineSuggestionWord`, `dove::RenameSymbol`):** copy `<relative_path>:<line>` to the clipboard, select all text, open the in-file find bar, focus the Files sidebar without closing it, toggle focus to the Outline tab, and accept full or single-word inline completions.

### Vim mode, user mappings & `vim` settings

- **Settings › Editor › Vim (`settings.jsonc`):** enable modal editing with `vim.enabled` (also synced when picking the Vim preset, or written as `"vim": { "enabled": true, ... }` or `"vim_mode": true`), and configure `vim.leader` (default `"<space>"`), `vim.clipboard` (`"system"` or `"unnamed"`), `vim.timeout_ms` (50–2000 ms, default 300), `vim.smartcase`, `vim.highlight_yank_ms` (0–2000 ms, default 300), `vim.use_regex_search`, `vim.relative_line_numbers`, and `vim.scrolloff`.
- **Window keys (the Vim preset):** `Ctrl+W` then `h` / `j` / `k` / `l` (Ctrl held or not) or an arrow moves the focus to the pane on that side, from files, the sidebar, the agents panel and every other pane; in files `v` / `s` split, `q` / `c` close, `o` zooms and `n` opens a terminal. `Ctrl+W` stays the shell's in a terminal: `F6` or `Shift+F6` leaves it. `Ctrl+W` by itself still closes the pane, after a second without another key.
- **Unified Vim mappings in `keymap.jsonc` (and optional `vim.map` in `settings.jsonc`):** sections targeting `Editor && vim_mode == normal`, `visual` (covers visual, visual-line, and visual-block), `insert`, `operator`, or `VimControl && !menu` hot-reload directly into the GPUI-free `dove-vim` engine. Both `keymap.jsonc` chord syntax (`"space f f"`, `"j k"`, `"shift-l"`, `"ctrl-h"`, `"space shift-s"`) and Vim notation (`"<leader>ff"`, `"jk"`, `"<C-h>"`, `"<S-l>"`, `"zz"`) are supported, with resolution order **User mapping → Built-in Vim → App keymap**.
- **Ambiguous prefixes & `timeout_ms` fallback:** multi-key mappings such as `j k` → `vim::NormalBefore` in Insert mode or `c p` → `["vim::SendKeys", "f ( l c w"]` in Normal mode hold the prefix for `vim.timeout_ms`; completing the sequence runs the mapping cleanly without leaking typed characters, while diverging keys or timeout expiry fall back cleanly (inserting `j` in Insert mode, or running built-in `cw` in Normal mode).
- **Non-recursive `vim::SendKeys` (alias `workspace::SendKeystrokes`) & custom `vim::Operator`:** `vim::SendKeys` executes space-separated (`"m z g g V G y ` z"`, `"f ( l c w"`) or compact (`"f(lcw"`, `">gv"`) sequences strictly against built-in Vim meanings without recursing into user mappings. `vim::Operator` (e.g. `["vim::Operator", "dove::AskAgentAboutSelection"]` on `g o`) waits for any Vim motion, text object (`goip`, `goaf`, `go2j`), or doubled operator (`goo`), expands across atomic inline chips, selects the range, and dispatches the command. Invalid keys or unknown actions surface one consolidated non-destructive warning while every valid mapping still applies live.

### Declarative tasks (`tasks.jsonc` / `.dove/tasks.jsonc`)

- **User-global & project-local task files:** define reusable terminal tasks in `<config>/dove/tasks.jsonc` (fallback `tasks.json`) or per-repository `<project>/.dove/tasks.jsonc` (fallback `.dove/tasks.json`), opened via **Edit tasks.jsonc** (`dove::EditTasks`) and **Edit project tasks (.dove/tasks.jsonc)** (`dove::EditProjectTasks`) with a starter template, live editor banner, Draft 2019-09 JSON Schema validation (`dove:tasks`), and symlink-safe hot-reload (`TasksWatcher`, including deferred `.dove/` directory creation). Project tasks override user tasks with the exact same `label` (or `"name"` alias); invalid entries emit per-task diagnostics without dropping valid tasks, and syntax errors mid-edit retain the last valid task set.
- **Reveal, hide, reuse & concurrency controls:** each task configures `reveal` (`"always"`, `"never"`, `"no_focus"`, `"on_error"`), `hide` (`"never"`, `"on_success"`, `"always"`), `use_new_terminal` (`false` reuses an idle tab for the same task label), `allow_concurrent_runs` (`false` prevents overlapping runs of the same task), `shell` (`"system"`, a shell executable string, or `{ "program": "...", "args": [...] }`), `cwd`, `env`, and `tags`.
- **Injected `DOVE_*` context & interpolation:** every task receives `DOVE_FILE`, `DOVE_RELATIVE_FILE`, `DOVE_ROW` (1-based), `DOVE_COLUMN` (1-based), `DOVE_SYMBOL`, `DOVE_SELECTED_TEXT` (UTF-8-safely capped at 16 KiB), and `DOVE_WORKTREE_ROOT`, and expands `${DOVE_*}` / `${DOVE_*:default}` placeholders inside `command`, `args`, `cwd`, and `env`.
- **`task::Spawn`, `task::Rerun`, Ctrl+K (`#`), & workspace trust gating:** bind `["task::Spawn", { "name": "test" }]` (or `["task::Spawn", "test"]`) and `"task::Rerun"` in `keymap.jsonc`, or pick any user/project task in `Ctrl+K` (and `#` tasks filter). Project-local tasks from `.dove/tasks.jsonc` never execute automatically in an untrusted workspace: Dove shows an explicit confirmation modal naming the command, arguments, and `.dove/tasks.jsonc` path before trusting the project and running it.


## Narrow windows and the keyboard

- Under 1200 px wide the Files sidebar becomes a rail of icons (Files, Search, Outline); a click opens it over the editor, its foot button keeps it docked. Under 1100 px the agents panel becomes a rail with the count of what needs you and the shown task's agents; it slides over the editor, and its pin keeps it docked. Under 1240 px the top bar's command field shortens to its icon and Ctrl K (rather than its words cut short); under 1100 px the branch chip leaves the top bar and the status bar keeps the branch, the agents, the line and the language; under 880 px the view tabs keep only their icons and counts. The Agents board shows one column at a time under 1200 px, picked above a two-wide grid. Under 1100 px Settings' list of pages becomes a picker at the top (with search beside it), and Changes goes one step at a time: the files, then the picked file's diff under "‹ Files".
- The chat, a Settings page and Settings' list of pages show a scrollbar whenever they don't fit the window.
- File tabs that don't fit the bar go into a "+N" list, newest first, with "Close the ones you haven't touched"; the shown tab always stays in the bar.
- On a narrow Agents board the header keeps the count of agents working, a short search and New task, which opens the composer (it closes again once the task starts, or with Esc). An open task column on the right can be resized by dragging its left edge (double-click to reset to 344 px; the width is remembered in `state.json`), and the board switches to single-column tabs if widening the task column narrows the board.
- Ctrl K's answers show the model and what the answer cost ("Haiku 5 · $0.002"). In the `?` list, "Ask AI instead" turns the box into a question to AI: Enter asks what you type. Ctrl K › `>` › "Keep the agent's change here" keeps the change at the cursor (Ctrl Y).
- Ctrl K: a first character narrows the list and shows as a chip in the box (Backspace drops it). `?` lists them; `>` lists every command with where it belongs and its key (Ctrl Enter changes the key); `:` goes to a line (`88`, `88:12`, `settings.rs:44`), showing it first; `@` lists symbols in this file or the whole project (Tab switches; Shift Enter opens to the side; Ctrl T opens on the whole project); while no language server finds names, Whole project finds them where the code declares them (`fn`, `struct`, `enum`, `trait`, `class`, `def`…). `#` lists tasks (those going on, with what they wait for, then done and earlier ones, "done yesterday", which Enter reopens on the board; with nothing typed only the latest three done ones, so the flows and runs show under them), the flows (the Default team opens its roles in Settings; the project's and yours open in the flow editor) and past runs (Ctrl Enter opens a task in Code). Tab asks AI and the short answer stays in the box with links to the places it names (Continue in chat, Make it a task, Ask again). A name that matches nothing says the name you likely meant and offers to search inside files (Ctrl Shift F, also on its own), ask AI or start a task; while the project is still being read the list says how far along it is and adds what it finds.
- Typing in any menu filters its rows ("dup  2 of 8"); Backspace takes a letter back, Escape clears it. Settings › Appearance › Accessibility has Less motion (no sliding panels or moving wires), Stronger focus rings, Code text size (the same setting as Text's) and Read agents' progress.
- Ctrl / shows the keys for where you are (and those that work everywhere); type to find one, Enter runs it. The editor's line comment moved to Ctrl K Ctrl C.
- F6 / Shift F6 move between Files, the editor, the terminal, the agents panel and the top bar (F6 pauses while debugging); the area is ringed and named for a moment. Ctrl 1–4 show Code, Agents, Changes and Run.
- Ctrl Shift N lists what needs you (Enter goes there, Alt A allows the chosen one); in the agents panel, or on a request's card, Alt A allows and Alt D denies the request on screen, and Alt W opens its Always allow menu. Anywhere else the keys type (Option on macOS) or reach the shell, and a request out of sight is never answered by a key; the read-out says Ctrl Shift N for one. On the Agents board, A and D answer the chosen card.
- Every kit button, segmented control, rail button and status item is a Tab stop with a focus ring in the accent colour, and has a name and role for screen readers; so are the settings' links, lists, steppers and chips, Ctrl K's rows and the Start a task chips, and the context chips in the chat box (Enter on one takes it off). Screen readers hear the top bar's buttons by what they say ("Project: dove", "Branch: …", "Notifications, 1 need you"), the views as tabs, each status bar item with its value ("Problems: 1 errors, 0 warnings", "Language: Rust"), editor and panel tabs with whether they are unsaved or pinned, the board's cards ("Task: gutter debounce"), Tasks and Flows as tabs, a request's Deny, Always allow and Allow (with their keys), and the task box's Add context, context use, Ask / Always allow, flow, model, Send and Dictate (when available); the window's minimize, maximize and close buttons are named too. The file tree is a tree that follows the row the keys are on; the editor is named after its file; the terminal is read by its title and its last lines. The Changes page (files, checkboxes, commit box, History / Branches / Pull requests, commits, pull requests and their threads), the sidebar's Search (options, results, Replace), its replace preview (Skip, each change, more changes) and AI's picks, Outline (symbols, Follow cursor), and the notification centre are Tab stops with names, roles and states too; so are the Run page (output filters, Follow new lines, Clear, places in the log and problems, Give to Worker, the test list's filters, groups and tests with how they stand, the debugger's sections, variables, watches, call stack, breakpoints and "Send this paused state to"), the agents panel's plan (each step and how it stands, Pause all, Edit plan, ⋯), rewind choices, Review, Latest, Send now and the back button, the notification banner (read out when it comes) and the tray menu, Settings › Notifications' checkboxes and Settings › Spending's switches, steppers, prices and Clear history. The sidebar, the agents panel and the bottom panel stay in what a screen reader sees between their updates. Agents' progress is read out through a live region. The "needs you" notice keeps clear of the agents panel (and its rail) on the right.

## Blame, history and pull request reviews

- Ctrl Alt B (or Blame in Ctrl K) shows, left of the line numbers, who last changed each line: the agent that helped (in its colour, the lines tinted) or the person, the commit's summary and its age, with a bar coloured by age (today, this week, older); Hide blame turns it off. Hovering a line shows its commit's card: the task an agent's change came from (Open the task), its size, See the change (the commit in Changes) and Line history.
- With Settings › Git and GitHub › Blame on the current line on (it is off at first) and the column hidden, the line you're on carries a quiet note at its end ("you, 5 days ago · …"); hovering it shows the same card. The note never shows on an agent's change nobody kept, nor while a Ctrl+I change waits.
- File history (Ctrl K) and Show line history (the line number's menu) open over the code: every commit that touched the file, filtered All / Agents / People, with the task each agent's commit came from; or how one line read after each commit that changed it, newest first, each change in red and green and the commit that wrote the line plain. Esc closes them. The top line's blame label stays whole while the code scrolls under the bars over it.
- Commits of files kept from a task name the task (`Dove-Task:`) beside the agents that helped (`Assisted-by:`).
- A pull request opens in the middle of Changes with its Conversation: who asked for changes, each open review thread with the code it is on, Reply (Enter sends), Draft a reply (AI writes one into the box, nothing is posted until you send it), Resolve; settled threads fold to a line. Fix with agents (also on a review notification) runs the review through agents and shows the run in the Conversation: its steps, each thread's fix as it goes, Open task, and Push and reply when its fixes wait for you; nothing is pushed before that. When no fix could be made it says so (Fix PR comments stopped) and leaves the threads to you. A failing check shows See log and Ask agents to fix. The footer says what stands between it and a merge and merges (Squash, Merge or Rebase) once nothing does; a merged pull request offers to delete its branch and, while you are not on it, to switch to the base and pull (asking, as Switch and Pull do, about changes not committed and about both sides having moved), and moves the tasks its commits came from to Done. Files and Checks list the pull request's files (Open the diff) and checks.
- Switching branch in Changes › Branches with changes not committed asks what to do with them: bring them along (git refuses if they clash), put them aside (a stash of just those files, named after them; an agent's edits in the same folder stay), or commit them first (with the message in the box, or one AI writes). Agents working on their own branches are not touched. A branch another folder has checked out is refused before anything is put aside or committed, and when git refuses the switch the stash comes back and the commit is taken back. A branch under On GitHub that you already have locally switches to yours.
- A task started on a new branch (Ctrl K's "on new branch") works in a worktree of its own; once it stops, its chat shows the branch with Review, Merge into <the branch it started from> and Discard. Merge asks first, with what lands (how many files, lines added and removed, the first names: what Changes › Review lists for the task) and what is left out. Only the task's own changes are committed for the merge, not everything left in its folder. In a project with no `.gitignore`, build output git doesn't track (files in `build/`, `dist/`, `out/`, `target/`, `node_modules/`, `.build/`, `.gradle/`, `cmake-build-*/`, and `*.o`, `*.obj`, `*.a`, `*.lib`, `*.so`, `*.dylib`, `*.dll`, `*.exe`, `*.pdb`, `*.class`, `*.pyc` files) is left out and the question says so; Merge with build output brings it in too. With a `.gitignore`, it decides. After the merge the chat's branch bar goes and Files shows the merged files.
- Branches lists what was put aside ("lib.rs and Cargo.toml, from feat/gutter-debounce · 10 min ago · 2 files") with Apply (brings it back and drops it) and Drop, which asks first. Both act on the stash shown, even when another was put aside since the list was read. Hovering a branch offers Compare: the checked-out branch's commits ahead and behind it, and the files that differ with their lines added and removed; Swap turns it around.
- Pull, when your branch and its remote both moved, asks how: put your commits on top (rebase, recommended when no line changed on both sides) or merge them together. Always do this sets Settings › Git and GitHub › When pulling and stops asking (Ask when both sides moved brings the question back). Pull and Sync in the status bar's branch popup pull the same way, and ask in Changes when both sides moved.
- A push turned away because the remote has commits you don't offers Pull, then push; one the server refuses for its own reasons (a protected branch, a hook) shows git's own lines. When the remote's extra commit is your own from before an amend or an undo, Push, replacing the remote's pushes over it (only if nobody pushed since). Amend warns when the commit is already pushed, and undoing a pushed commit says the remote still has it.
- Pull requests in Changes: Mine (open and merged), To review and All, each with its review state and comment count; New opens a pull request from the checked-out branch (or shows the one it already has): AI writes the title and description from its commits (Rewrite writes them again), reviewers from the repository's collaborators, Draft, and Pre-review with AI first. Dove pushes the branch if GitHub doesn't have it all, then shows the new pull request. The foot says `gh` is used and who it is signed in as.
- A notification about a pull request (Open PR) opens its Conversation in Changes.

## Notifications and spending

- The bell left of the settings gear lists what wants you: requests that need you (Deny / Allow in place), tasks ready to review or failed, flow runs, pull request reviews and spending warnings, grouped Needs you / Today / Yesterday. Its yellow count is what needs you; All | Needs you filters; Mark all read; each one's ⋯ marks it read, mutes that task or flow, or mutes every notification like it. The gear in the list pauses (1 hour, until tomorrow, until you resume) and clears it; while paused the bell says so and Windows says nothing.
- Settings › Notifications: for each kind, In Dove, Windows and Sound (the middle column and its section are named for the system: Windows, macOS, or Desktop on Linux; what needs you always shows in Dove); Windows notifications only while you're in another app, with or without details and buttons; Pause notifications; quiet hours 22:00 to 08:00 (while paused or quiet, a kind shown only by Windows collects in the bell too); muted tasks, flows and pull requests, each with Unmute. While Dove is in front a small banner in the corner stands in for Windows', also for a kind with In Dove off. Your earlier Settings › Agents › Telling you choices are carried over the first time this Dove starts (a notice is now the Windows notification, a sound the sound).
- Windows notifications carry the one useful button (Allow once, Review, Replay, Open PR); several tasks finishing together make one. A click brings Dove to what it is about. On macOS they are the system's notifications, with the same buttons, when Dove runs from its app bundle; on Linux they go to the desktop's notification service (its buttons where it shows them). Where the system can't show them (macOS outside the app bundle, Linux without a notification service) Settings › Notifications says so, and Dove's corner banner and the bell stand in. When macOS has Dove's notifications turned off, Settings › Notifications says so with a link to System Settings, and the corner banner and the bell stand in too. On macOS Dove clears the notifications an earlier run left in Notification Center, and a button on one of them does nothing. The sound is the system's information sound, macOS' Glass, or the desktop sound theme's new-message sound on Linux.
- Your own pull requests in the open projects are read through `gh` every few minutes: a review that asks for changes or approves, and new comments by others, are told ("lena-k asked for changes on PR #44") with Open PR and Fix with agents.
- With "Keep agents working" on, closing the window while agents work leaves Dove in the tray; its menu says how many agents work and how many things need you, and offers Open Dove, Pause all agents, Pause notifications and Quit Dove. The taskbar icon shows how many things need you. On macOS Dove stays in the Dock, with the same menu in the menu bar and the count on its Dock icon. On Linux the tray is the desktop's status notifier area (KDE, or GNOME with the AppIndicator extension) and the count shows on docks that take it (Ubuntu's, Dash to Dock, KDE's task manager); without a status notifier area the setting is hidden and closing the last window quits.
- Settings › Spending: today, this week and this month; the last 30 days (or 12 weeks) against the daily limit; where this month went by model, flow or project; a daily limit and a per-task limit (typed in dollars and cents, or stepped $0.05, $0.10, $0.25, $0.50, then by a dollar to $10, then by five), what happens when one is reached (pause and ask, or just tell), and a heads-up at a share of the daily limit with Raise for today. Prices you set count for models Dove has no price for (or first, if you choose); models on this computer are free. Export as CSV; Clear history stops counting what came before (nothing is deleted). Everything a paid model is asked counts: retried attempts, suggestions while typing and the one-shot AI actions (listed as "AI suggestions" and "AI actions"). A per-task limit counts the task's workers too, and a task's own limit, Let it go on and its notice are kept across restarts. The monthly budget of Settings › AI and models is replaced by the daily limit (its "when it's reached" choice carries over); each provider's own monthly budget stays, and holds only the tasks running on that provider.
- The status bar shows today's spend once anything was spent, including what tasks at work spend mid-turn (a flow's long run reaches the daily limit while it runs, not when it ends); its popover lists the tasks that cost the most. A task's cost on its Plan card opens what it cost by agent and model against its limit, in a card under the plan's head as wide as the plan.
- Before a big task: with a per-task limit set, a new task like at least three earlier ones that cost more than the limit asks first: what it may cost, the folder its prompt names and how many files are in it, what the similar tasks cost, and a limit for this task. Start with Settings' limit or with this task's own; × doesn't start it.
- Unpriced models and DeepSeek discovery: discovered DeepSeek punctuation aliases on the same provider (such as Venice's `deepseek-v4.1-flash-1214` matching bundled `deepseek-v4-1-flash-1214`) inherit bundled pricing and DeepSeek family capabilities, and when a flow or step with a USD budget runs on any unpriced model, Dove warns once that spend reports `$0.00` and the USD cap cannot be enforced for it.

## Flows page

- Agents › Flows (the Tasks | Flows switch in the board's header, or "Edit flows" in the new-task box) lists every flow you can run: your own and the open project's `.dove/flows`, each card with its graph, who does what with which model, where it lives (Just me / This project), what a run costs, a badge on the flow new tasks start on ("Default for this project" or "Default for all projects", the latter grey when the open project has a default of its own), a hover "Use as default for this project" button on runnable cards, and a ⋯ menu (Edit, Rename inline on the card, Default for this project and Default for all projects, each checked when it is this flow and else naming the flow that is (a flow of `.dove/flows` can't be the default for all projects, nor one a chat can't run either, with why), Follow default for all projects when the project has its own, Duplicate, Export as a file…, Copy as text, Keep it just for me or Move into this project, Open the file, Delete with Undo). While a task of the project runs a flow (the Default team too), its card says Running · Watch live, and a click opens the task's live graph; with several, the card says how many and a click lists them by name to pick from. ‹ Flows on the graph returns to the cards. Search flows filters the cards; Start from a template lists a few templates with See all.
- Add flow: Empty flow, Describe it to AI…, From a template… and Import…. Import (Add a flow) takes a link (a GitHub file or gist), a `.json` or `.dove-flow` file, or pasted JSON; it shows the flow's graph, matches its models to yours (a model you don't have can be swapped), lists the tools it needs with Install for missing ones (without them the nodes that use them stay turned off) and the commands it runs, and asks where it goes: Just me, on this computer, or This project, in `.dove/flows`.
- Templates: the ones that come with Dove and Community ones from GitHub's `dove-flow` topic; Preview shows the graph and how it works, Use this template makes your own copy.
- Share (in the flow editor's header): move a flow between Just me (saved on this computer only) and This project (in `.dove/flows`, so anyone who clones the project gets it through git), copy its GitHub link, copy it as text, or export it as a file.
- Versions: the saves on this computer plus, for a project flow, its git commits, each with what changed in one line ("Enough? uses Haiku 5 instead of Sonnet 5"). It opens on what changed since the last commit; pick two to compare: the graph shows what was added (green), changed (yellow) and removed (red), nodes and wires alike (a wire that differs says so on it, like "added: can ask for more"), the rest faded, with What changed in words (an agent's or a check's new model says both, "Enough? uses Haiku 5 · was Sonnet 5"; a result goes by the name its agent returns it under, "Coder gets the explanation"); Restore a version, or Copy B as a new flow.
- When git leaves both sides of a merge in a flow file, its card and the code editor's banner offer Solve the merge: both sides as graphs, pick a side for each change (changes only one of you made are already in), then Save the merge and commit it.
- Opening a `.dove/flows` file in the code editor shows "This is a Dove flow." with Open as a graph.
- Triggers of every flow in an open project's `.dove/flows` are armed once you said yes for the project; besides On schedule and On PR comment, On merge, On issue and On PR fire (read through `gh` every two minutes, filtered by the node's branch or label), one run per item, with `{pr}` or `{issue}` in the prompt. Turned-off nodes don't fire.
- A project whose `.dove` folder has flows that start on their own, or rules that let agents run commands, reach sites or take a kind of action without asking (`.dove/permissions.json`, `agents.allowed_commands` and `agents.allow.*` in `.dove/settings.json`), asks once: "Use ‹project›'s own flows and rules?", listing them. Until you pick Use them, they stay off and only its Never rules apply; Keep them off is remembered too, and Settings › Projects changes the answer. The answer is kept on this computer, never in the project. Choosing Always allow for the project while they are off asks the same question. Allow this once, after a Never rule stopped a command, lets that exact command through once in any project; a command with a critical safety override still asks.
- A flow someone else made (added from a link, a file, a paste, or pulled into the project) asks once before its first run, task or trigger: where it came from and what it will do (models and what a run costs, tools, commands, files). Run it remembers the answer; Cancel drops that run.
- When a git pull changes a project flow someone else edited, the bell says who changed which flow and what (from which commit), with See what changed, which opens the flow on its Versions tab. An open Versions tab picks up a pull, a save or a restore by itself, and so does the flow open in the editor: with nothing unsaved it shows the new version, unsaved edits go on top of it, and when both changed the same thing saving stops (the header says so) instead of writing over it.
- Add a flow shows what needs you: nodes without a key or with a missing tool are outlined in yellow in its preview, which follows the models you pick. A dialog taller than the window scrolls.

## Flow editor

- Edit (a flow card, Add flow) opens the flow in the Agents view, between the top bar and the status bar. The header: ‹ Flows, the flow's name and summary (click the flow title—or the active team crumb inside a team—to rename inline, with Enter or blur saving and Esc cancelling; inside a team ‹ Flow goes up), Edit | Runs | Versions, what's going on (saved, a change to keep, a problem, a try), Use as default, or Default for this project / Default for all projects when it is (the same rows as the card's menu, and a way back to the built-in Default team), Share (or Save flow for a flow that isn't saved yet), what a run costs about, Starts from… (which trigger starts it) and Try it. Click "1 problem" (or Try it while there is one) to go to the node it's about, inside its team if need be.
- A floating bottom-center action pill sits symmetrically between the canvas Legend and Zoom pills: Undo, Redo, Save (highlighted with a dot when unsaved or pending; also bound to Ctrl+S / Cmd+S), + Add (opens Quick Add, Space), Note (adds a comment around the selection, C), and Tidy (runs height-aware auto-layout in a single undoable step and fits the flow into view). On narrower windows the legend compacts or hides so the bottom pills never overlap.
- The left panel: Build with AI, Nodes and Flow. Drag its right edge to make it wider or narrower (240 px at least, and the canvas keeps its room); double-click the edge to go back to 260 px. The width is the same for every flow and is remembered in `state.json`. Nodes lists what you can add (Start—including On task, On PR comment, On PR, On merge, On issue, On file save, On schedule—Agents including Agent, Team lead and Team, Decide including Check, At the same time, Wait for all, Loop until and Ask me, Do including Command, Run tests, Build, Commit and MCP tool, Finish, and teams you saved for reuse). Drag a row onto the canvas, or click it to drop it in the middle. Flow has the name and summary, a limit per run with what runs typically cost, what happens when the limit is reached (pause and ask, or stop), max agents and max nesting depth, what starts it, who can talk (Wired vs Open), flow-level Guards, whether it is the default flow for new tasks, and where it's saved.
- The canvas: drag from a pin to see what fits. Inputs that take it light up, one that doesn't turns red and says why, and letting go on nothing opens a search of what can take it (a new agent, a Check, inputs already there, Ask me, Report to you; a team comes from Nodes). Drag from "can ask" (shown on hovered or selected agents) onto another agent or team to let it ask that one, and say what for, how often and both ways. Drag between the top/bottom "can talk" diamonds on agents or teams to let peers message each other directly on the bus (or onto the same card so its copies can talk to each other). An agent may ask one that already finished: it comes back from its own work to answer, nothing after it runs again, and "how often" is a limit per run. Click a wire that goes back to set its limit and what happens after. Double-click a wire for a reroute dot. Comments group nodes under a title. Hover a pin for its type, where it comes from and, after a try, what it carried last time ("212 lines, about 2K tokens"). Right-click a node to rename, change its model, duplicate, collapse into a team, turn it off (skipped in runs), ask AI to change it or delete it. Collapsing the selection into a team (Ctrl+G) adds a new Lead: it takes the work the selection got from outside, can ask each selected agent the flow doesn't already run, and its answer and its "then" are the team's. A Lead is one more level of handing work down, so when the flow's nesting limit is too low collapsing raises it as far as the team needs. Right-click the canvas for every node, a comment and paste. A node with a problem is red with the reason and a Fix (the same model through another provider, connect its provider, pick another, turn it off); Try it is off until it's fixed.
- Inside a team with a Lead, the members sit in a row below the Lead with a dashed "Add a member" card after them (after anything else in that row): click it, or drag an agent from Nodes onto it, and the new member joins the row with the Lead able to ask it (Add a member in the right panel does the same). A member that can ask another member shows it on its card ("can ask Analyst") instead of a wire.
- One then pin wired into two nodes runs them at the same time; a node that gets both their thens "waits for both" (three or more: "waits for all 3") and runs once, after all of them are done. Each answer dropped on an agent is one more input beside the ones it has ("answer A", "answer B", "answer C"); a wire is only ever replaced on an input that takes one, or when you lift it off. A flow whose On prompt starts several agents is fine as long as one node waits for them all; otherwise it's a problem, since only one could answer you.
- A node whose model's provider isn't connected says so in plain words ("DeepSeek isn't connected. The same model is on OpenRouter."), with Fix offering that provider, Connect DeepSeek…, another model, or turning the node off.
- Agents address each other by name, so no two agents in a flow share one: a second Agent dropped from Nodes is "Agent 2". An agent's Name in the right panel is the name other agents use and a run calls it by; an agent whose name is missing or taken says so, with Fix offering Rename.
- A node that needs an MCP server you don't have is turned off and says so on the node ("Turned off: the Ghidra MCP server isn't installed."), with Install (it turns back on once the server is there) and, for a tool node, "Use IDA instead" when an installed server has a matching tool.
- Moving around the canvas: scroll, drag with the middle button, or hold Space and drag with the left one; Ctrl+scroll (Cmd+scroll on macOS) zooms about the pointer. A hint at the top of the canvas says so until you close it or move the canvas yourself, and then doesn't come back. In a run's read-only canvas a plain drag moves it too. A tap on Space still opens the search for a node to add.
- Keyboard on the canvas: Tab goes through the selected node's pins (Shift+Tab back; with no node selected Tab moves on to the next control), C on a focused pin lists the inputs already there that take it ("Connect pseudocode to…"), Enter opens details, arrows move the node, Del deletes; a bar at the bottom shows these keys while a pin has focus.
- Try it runs the flow as it is on screen, including a Build with AI change you haven't kept, and never posts to Slack or other destinations (it says what it would post).
- The right panel shows the selection. An agent: its model and effort (Default, Low, Medium, High, Extra high, Max), purpose, instructions, what it gets (each input, Add an input, the task's conversation, project files), whom it can ask and talk to (interactive add/edit/remove), its tools (each chip can be removed with ×, + Tool offers Select all, Clear all and All built-in alongside individual tools and MCP servers, and Choose tools… opens a searchable per-tool MCP selector sheet), Based on definition, per-agent Guards, limits (copies, per-task budget, own worktree and merge mode), and what it returns. A check: condition type switcher (Passed, Contains text, Field equals, AI question) with its matching model/question/fields. Ask me: question, answer style and choices, wait timeout, timeout action, and notification toggle. Run command: command and timeout. Run tests: which tests (every test, or those whose name contains a filter) and a Command that runs instead of the detected one (`cargo test`, `pytest`, `npm test`…), for a project dove can't detect. Parallel, Wait for all, Loop until, Commit, and MCP tool each show their dedicated controls. Report to you: when to report plus a Destinations sheet for external MCP posting tools (Slack, Linear, GitHub, or any MCP tool). Selecting a wire shows its endpoints, settings, and delete button; selecting multiple nodes offers duplicate, collapse into team, and delete. Inside a team, or with a team selected: how it works, its members, what members get, its limits (questions to members, spend per run), Save as a team you can reuse, and editable SwarmOutput port names. Nothing selected: the models the flow runs on with what each costs a run, who can ask or talk to whom (and Open talk mode), and clickable validation problems.
- Build with AI: say what the flow should do or what to change (select nodes first to talk about them). A model edits the flow using compact semantic `FlowOp` commands with deterministic zero-overlap card layout (preserving untouched cards' coordinates) and TTL-cached MCP server discovery, highlights both added and modified nodes/wires in dashed purple, stays inside an entered team when surgical edits preserve it, and lists what changed and what a run costs more or less. Keep saves it (a new flow is saved then too), and Undo or Ctrl+Z puts the flow back. Edits you make while it thinks stay: its change goes on top of them, or isn't applied when both changed the same thing. Leaving the editor (‹ Flows, opening another flow) with a change not kept, a new flow not saved or a try's changes not kept asks whether to keep them; quitting dove keeps a change not kept. The model is told the models you have and your MCP servers with their tools, so it picks from those instead of guessing; a model written by its name ("Opus 5.5") is taken as that model. When its flow doesn't read, or uses a model or MCP server you don't have, or breaks a rule, it's asked to fix it (twice at most). If it still can't, the answer says why ("Its flow didn't read: ‘Coder’ has no role."), or puts the flow on the canvas with what's still to fix.
- Flow editor layout and formal safety checks: the canvas action pill includes a **Tidy** button that deterministically arranges cards on a 40px grid with size-aware vertical and horizontal clearance (accounting for pin rows, `"the Lead can ask"` headers, and live status headroom) as a single undoable step. Static formal verification (`V01`–`V04`: untrusted taint to protected sinks, missing approval dominance, parallel shared-worktree writers, and stale test witnesses) runs live on every edit, surfaces warnings in the inspector and Build with AI turns, and offers a one-click **Make safe ($0)** repair (in the header, inspector, node Fix menu, and Build with AI chat) that fixes violations deterministically without calling a model.
- Try it runs the flow on a sample request in a copy of your project (a git worktree; the whole repository when the project is a folder inside one), with each node's state live on the canvas. The left panel lists each node with its time and cost, what the try has cost so far, and earlier tries. Select a node to see what it got, whom it asked and what it's doing, then what it handed in as soon as it hands it in. Stop ends the try. When it's done, keep its changes (applied to your project, beside your own unsaved edits; when they can't be applied the copy stays, so you can try again) or throw them away.
- In a narrow window the panels become drawers: a rail on the left opens Build with AI, Nodes or Flow over the canvas, and a selection's details slide in from the right.

## Flow runs

- The flow editor's Runs tab lists every run of the flow: tiles for the runs in the range (finished, failed, stopped), what a typical run costs and takes, and the step with the biggest share of the cost; filters (All, Finished, Failed, Stopped, Tries), a search over what runs were asked, and the range. Selecting a run shows its graph, each step with its time, tokens and cost, and what happened, with Watch live (while running) or Replay, Run again from a step and Open task. Right-click a run to watch it live or replay it, open its task, run it again (same request or from a step), compare it with another (pick the other run: each step side by side, the steps that went differently marked, and what the difference came from), copy a summary or delete it.
- Watching a live run (from a task's `Watch live ↗`, a board card's `Live ↗`, the flow editor header's `Watch live` pill, or Runs) follows the run as it goes in the same 3-column layout as Replay: on the left, live step progress (separating required pipeline steps from on-demand `can ask` team members, e.g. `2 of 2 done · 0 of 9 team`), status, activity, event feed, and live spend by step; in the middle, the graph with live status strips on active and completed cards, animated wires into running nodes, persistent payload pills on traversed wires (click any wire to inspect what crossed it), a growing live Gantt timeline bar, and inline steer or budget-continue controls; on the right, a live node inspector that auto-follows the active step (or pins to any clicked node) with inline Ask me / approval / pause cards, live tool calls and touched files, agent copies and team drill-in, received inputs, agent-to-agent talks, streaming or handed-off output, structured details for non-agent nodes (`Report to you` destinations/deliveries/summary, checks, commands, tests, builds, commits, PRs, MCP tools, joins, loops, and approval answers), and explicit skip reasons for skipped steps. Once the run finishes, Replay transitions straight into scrubbing the completed run (with skipped-step reasons shown in clicked node popovers too).
- **Auto-organized Live Agent Graph & Talks** — open from any Agents board card (`Graph` / `💬 N · Graph` pill), an open task column's `Graph` button, a running flow's card on Flows, or the `Organized` button inside a live flow run, for both Default team (Flock) runs and custom flows. A deterministic zero-overlap layout places agents into left-to-right stage columns, sorts talking peers adjacent with dedicated vertical peer-talk slots, routes loop-back edges in a top loop corridor above cards, and routes cross-stage talks on a bottom bus below cards so no card, wire, or pill overlaps. Active flow wires and agent talk lines animate smoothly; hovering any agent isolates its connected nodes and talks. Includes an auto-derived 1-line TL;DR strip, `All | Talks | Needs you` filters, a `Graph | Timeline | Chat` view switch (with parallel Gantt lanes and vertical talk markers), auto-fit/pan/zoom controls, and a right inspector showing either an agent's live work log, touched files, and inline approvals or the full agent-to-agent conversation thread with inline steering.
- **Fast Agents tab loading** — opening the Agents tab reads lightweight indexed session metadata first and loads full transcripts (and worker transcripts) immediately only for today's and interrupted chats, enriching older finished tasks lazily when "Show earlier tasks" or search is used and caching unchanged transcripts in memory.
- Replay draws the flow as it ran, nothing runs again: on the left what happened (click a moment to go there) and the cost by step; in the middle each node's state at that moment, the wires that just carried something lit with what they carried, and the player (play or pause at 1×, 2× or 4×, skipping time nobody worked, previous and next moment, jump to the failure, a track to scrub). On the right the moment: an exchange between agents in full with what each message cost, or a step's model, time, tokens, cost, what it got and what it gave back, with Copy conversation and Run again from here.
- A task running a flow shows the flow's header, step chips and "Done so far" over its chat. Click the flow header (or Tab to it and press Enter or Space) to fold or expand it at any time; a run that finishes cleanly folds to a one-line summary with its step count and cost so the chat stays visible, and a new question or pause opens it automatically. `Open flow ↗` stays clickable on the header either way.
- An Ask me node waits for you: the task's column shows the question, the input it asks about (Show all for the rest) and Approve, Change… (send it one step back with a note: that step runs again and the flow asks again) or Stop (what was done is kept). Choices show as buttons, a typed answer takes the flow's suggestions. Once answered, the column says what you approved, chose or typed ("You answered “src/hash.rs”") and which step works next. The board's card shows the question in short with Change and Approve, and the Code tab's Agents panel shows "Answering from the Code tab" with Open task, Change… and Approve while another task's flow asks.
- A run of your flow that fails while Dove watches it says so through the bell ("Run #21 failed at Run tests") with Replay.
- When a run can't continue, only the step that failed pauses and everything done so far is kept; the task's column says why and offers the quickest way on. A key that stopped working: the same model through another connected provider, Update key (every task paused on that key resumes with the new one), another model for that step, or stop; the board's banner lists the tasks paused on the key. A provider that doesn't answer: its status page, the same model through a provider that is connected (or Connect one that has it), or Keep waiting (Dove tries every minute and resumes by itself, up to three times; then it waits for you to press Try again). Offline: the paused tasks resume when you're back; tasks on a model on this computer keep going. Too much for the model: the input's size against what the model takes, a model that takes it with what that step would cost, or Have Analyst send less (the step it came from does its work again, told to send only what's needed, and the paused step runs on what it sends). A retired model: its replacement for this run only, or saved in the flow for every step that used it. An MCP tool that stopped responding: See its log (what the server last wrote, opened in the editor), Skip the tool (the step goes on without it and says if it can't) or Restart its server (the step calls it again). An agent that keeps changing the same file while the same test fails: give it a hint, 3 more tries, or stop (it asks this in place of the Same failing command guard).
- A provider that asks Dove to slow down is waited out by itself; when the wait takes a while the task shows "Waiting on Anthropic" with the countdown and the try, and Use OpenRouter now when the same model is connected there.
- A run that reaches its flow's limit for a run pauses with "Reached this run's limit" (on the board: "Paused: reached this run's limit" with Fix): it says how many files the step's draft has so far; Allow a little more for this run only (the flow's limit stays), Raise the flow's limit (saved to the flow for every run from now on), or Stop and keep what's done. Reaching your daily limit pauses every task; the board says when the limit resets, lists the paused tasks, and offers Change limit and Allow $5 more today.
- A task that went on after a pause records it: how long it was paused and why, what you switched, and that it resumed from that step with the earlier steps' work reused.
