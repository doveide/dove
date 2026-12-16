# Automation

`DOVE_AUTOMATION=1 dove <folder>` serves the named pipe `\\.\pipe\dove-automation-<pid>` on
Windows and the socket `dove-automation-<pid>.sock` in `$XDG_RUNTIME_DIR` (else `$TMPDIR`, or
a `dove-<uid>` folder in it when other users can open it) on macOS and Linux (the name is printed
to stderr; `record` is Windows only; `screenshot` needs X11 on Linux) for scripted sessions that
drive the real UI without OS input, e.g. while the desktop is locked; a client talks only to a
dove running as the same user. Each request is one JSON line. Input goes through the window's
own input paths (synthesized key and mouse events), and after each step the harness waits for
the window to draw. A test instance's home folder (where dove reads `~/.ssh`,
`~/.claude.json` and the like) is `DOVE_HOME` when set: Windows reports the real profile
whatever `USERPROFILE` says, so a harness sets both. dove's data folders follow it, before any
system lookup: `%APPDATA%\dove` (settings, the agent directory with its sessions and guards, which
`flock guards backtest` reads too) becomes `<DOVE_HOME>\AppData\Roaming\dove` and
`%LOCALAPPDATA%\dove` (servers, adapters, tools) `<DOVE_HOME>\AppData\Local\dove`, the
folders the automation harness points `APPDATA` and `LOCALAPPDATA` at; without `DOVE_HOME`, set
`APPDATA` / `LOCALAPPDATA` variables come before Windows' known folders. With `DOVE_AUTOMATION=1` dove logs the home
folder it resolved at startup. The pipe serves the window from the moment it opens.
Test builds (`cargo build -p dove --features dev-logins`, never a release) also honour
`DOVE_DEV_LOGINS=1` (with `DOVE_AUTOMATION=1` only), which makes Settings › Providers run scripted
sign-ins: a browser login that never answers, the device code `WDJB-MJHT`, a key containing `bad`
refused and any other accepted; nothing reaches a provider. A test instance's credential store
(`DOVE_AUTOMATION=1`, or any dove started with `DOVE_HOME`) keeps its master key in `auth.key`
beside its `auth.db`, never in Credential Manager or the Keychain.
`dove-ctl` (`cargo build -p dove-ctl`) is the client:

```sh
dove-ctl auto '{"cmd":"key","keys":"ctrl-p"}' '{"cmd":"type","text":"main.rs\n"}'
dove-ctl <pid> --script session.jsonl     # one request per line, # comments
dove-ctl list                             # pids serving automation
```

Commands: `key {keys}` (GPUI keystrokes, sequences separated by spaces), `type {text}`,
`click {x,y,button?,count?,modifiers?}`, `move {x,y}`, `drag {from,to,steps?,hold?}` (with
`hold` the button stays down at `to`, so later requests see the drag in progress: a screenshot,
Esc), `release {x,y}` (the held button let go there),
`scroll {x,y,dx?,dy}` (lines, positive down/right), `drop {x,y,paths}` (files dropped there,
as from the file manager), `action {name,data?}` (e.g.
`dove::OpenSettings`; the Binary view's `dove::OpenInBinary {path}`, `dove::ShowInBinary
{binary, function?, address?}` and `dove::CompareWith {path, other}` take their data),
`screenshot {path}`, `state` (window, focus contexts, the shown view,
dock blocks, panes and bounds, active file, overlays, the open confirmation under `confirm`:
its title, detail and buttons with their bounds and which one Enter and Esc take, answered
with `click` or `key`; the shown project's open binaries under `binary`: each one's key, name,
path, `load` (`opening`, `ready` or `failed` with `error`), `binary_id`, format, architecture,
entry, `place` (function, address, name) and `page` (`kind`, `key`: the Overview or another
page the binary shows instead of a place), the `active` key, whether Back and Forward can go,
the `document` in front in the Binary view (`binary`, `kind` such as `function` or
`overview`, `title`, `mode` `C`/`Assembly`/`Graph`, `line`, and the `status` words it gives
the status bar) and how many engine `notes` the Output tab holds; under `binary_learn`, what
Dove learned of each binary: the agents' changes waiting for you (`kind`, `key`, `value`, `task`,
`agent`), how many were kept, the bookmarks and the notes file; last 50 log lines), `stats` (live
entity count, and per window the frames drawn and presented and the input events dispatched
since it opened; reading it draws nothing, so two readings tell whether dove is drawing and
whether anything, a mouse over the window included, gave it a reason to; `frame_sources`
names what started each frame since the previous `stats`: the view that notified, or a
refresh or animation frame, and the source line that asked), `active {active}` (tell the
window it is the active window, or not, without taking the foreground, so a parked test
window shows and blinks its caret), `resize {width,height}` (the client area resized to that
many logical pixels, answered with the size it got, so screenshots compare with a design of
the same size), `wait {ms}`, `record {dir,fps?,seconds}` (Windows only: on
macOS and Linux it answers with an error, as GPUI has no frame tap there; the window
sampled `fps` times a second, 30 by default, into `dir` as PNGs, an unchanged frame written
once, with `frames.json` saying when each sample was taken; it blocks its connection until
`seconds` pass or `record_stop` arrives on another one; `tools/reel` turns the frames into the
website's clips), `panic` (a panic in a UI task, as a bug
would: dove writes its crash log and closes) and
`quit`. Positions are logical pixels from the window's top left. Answers are
`{"ok":true,…}` or `{"ok":false,"error":…}`, echoing a request's `id`. With several project
windows open, every request (input, `state`, `screenshot`) goes to the one in front, the one
last worked in; `"window":1` sends it to another project window by its number in `state`'s
`windows` (in the order they opened, from 0, each with the project it shows). A request with
`"window":"dock"` goes to the desktop dock's window instead (input, `screenshot`), while
the dock is open.

