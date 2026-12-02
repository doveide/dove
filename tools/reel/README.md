# reel: the website's clips, recorded from the real app

```sh
cargo build --release -p dove                 # the dove the clips show
node tools/reel/record.mjs                    # every scenario
node tools/reel/record.mjs flow flock         # some of them
node tools/reel/record.mjs flock --exe path/to/dove.exe --out site/clips --keep-frames
```

Each scenario starts a test dove (`DOVE_AUTOMATION=1`, a fresh profile under
`target/reel/<scenario>/home`, its window parked off every monitor at 1440×900
logical px) with a scripted model (no real
model, no network: `lib/model.mjs` serves the scenario's `reply`), makes its
test project, plays its steps over the
automation pipe and records every frame dove presents (the automation `record`
command; frames come from gpui's frame tap, see `vendor/README.md`). Then it
encodes into `out/` (ignored by git; `--out` elsewhere):

| file | what |
|---|---|
| `<name>.webm` | VP9, CRF 28 |
| `<name>.mp4` | H.264 high, CRF 18, yuv420p, `+faststart` |
| `<name>.png` | the poster frame, from the frames themselves |
| `<name>-<crop>.*` | the same for each crop rect |

Clips are 2 px per logical px (2880 wide for the 1440×900 window; dove draws at
the monitor's 2.5) at 60 fps, encoded for quality rather than a size cap: text
stays sharp on a 2x screen. The frames, presented whenever dove drew, are
laid on an exact 1/60 s grid (each held until the next), so the timing is the
app's own. The last 0.4–0.6 s of every clip dissolves into its first frame, so
it loops without a jump. `target/reel/<scenario>/summary.json` has the marks,
spans, frame counts and sizes; `model.log` what the scripted model answered.

## Scenarios

- `flow` — the hero: one operation, five steps from one continuous run, each
  its own clip (`flow-1-ask` … `flow-5-ship`) plus `flow`, the whole film.
  A small web shop (`corner-shop`) gets discount codes: the prompt and the
  hand-out to Server, Web and Tests on the Flock card; the agent watch view
  zoomed while they edit and message each other; Tests starting the dev
  server (`service`), clicking through the page in the browser (the floating
  live view over the watch view, its screenshot in the transcript) and
  `build test` green; Changes with all five files, a hunk kept and a review
  comment that the worker answers with a fix; then the Flock block's done
  line, Stage all and a commit from the Git panel, which ends clean.
- `browser` — a Flock worker tries a discount code on corner-shop's dev
  server with the `browser` tool, shown in the floating live view (LIVE
  header, the element outlined with its ref tag, pointer and ripple, "step n
  of 4" for the calls made together, the value read after them), ending on
  "20% off" and the new total.
- `computer` — a Flock worker drives a small native window with the
  `computer` tool: the heads-up with its countdown, then the clay outline
  with Flock's cursor and the worker's name, the bar with Stop and the step
  list ticking. The test window (`testwin.ps1`, WinForms, recording itself
  with PrintWindow) and dove's driving windows (on a screen of their own
  off the monitors, `DOVE_AUTOMATION_SCREEN`) never touch the real screen;
  `record` with `others` keeps the driving windows' frames and where they
  were, and `lib/compose.mjs` lays them over the test window on a wallpaper
  in their real positions. The worker only presses controls through UI
  Automation (Toggle, Invoke): no real input is sent, nothing takes the
  focus, and under `DOVE_AUTOMATION_SCREEN` Esc isn't a global hotkey.
- `dock` — the desktop dock while a Flock team works: a progress ring per
  agent and "N working · $cost" on the bar, the pointer resting on it opens
  every agent's step and cost and the Steer field, then the finished toasts
  and All done. The dock shows always (`desktop_dock.show`) and, like the
  driving windows, goes on a screen of its own off the monitors
  (`DOVE_AUTOMATION_SCREEN`); the clip lays it over a wallpaper. Crop
  `corner`. Roles are bundled Claude models (`catalog`, `config`) so it
  shows real prices.
- `flock` — the Flock card alone: two workers with changing activity and a
  message between them, a reviewer, the done line. Crop `card`.
- `flows` — a Flock flow of your own, two clips from one run: `flows-build`,
  the flow editor on a half-built team (On prompt, Parallel, a research and
  a build swarm that can talk) finished on camera: Wait for all, an agent
  and Report to you dragged in from the palette and wired, the agent named
  Synthesizer on Claude Opus 5.5 with its purpose, "Flow is valid"; then
  `flows-run`, that flow running in the Orchestration view: the swarms'
  leads hand out work, one messages the other over the can-talk wire, their
  progress and the spend climb, Wait for all joins them, the Synthesizer
  runs, Report to you, Done. The flow picks bundled models (`catalog`: the
  scripted model answers as them, with their names and prices).
- `debugger` — the agent runs a crashing C++ program under the Debug panel and
  explains the null `node`. Needs `clang++` and `lldb-dap` on PATH.
- `changes` — an agent's change in Changes, a hunk kept, a comment sent and
  answered. Crop `diff`.

`REEL_REDUCED=1` runs `browser` and `computer` with motion reduced
(`DOVE_REDUCE_MOTION=1`, which dove honours only under `DOVE_AUTOMATION=1`,
as Windows' Animation effects switched off would): the ripple shows at once,
the cursor jumps. Record those with `--out` elsewhere and `--keep-frames` to
look at the frames.

## Re-recording after a UI change

Run the command again: the clips always come from the dove you built. Clicks
use window positions read off screenshots (`AT` in `scenarios/flow.mjs`); if
a layout change moves a button, run with `REEL_PROBE=1`: the scenario's
`ctx.probe(name)` points save the window to `target/reel/<scenario>/probe/`
(3600×2250 at this monitor's 250%: logical px are those ÷ 2.5); read the new
position off them.

## Writing a scenario

`lib/run.mjs` documents the module shape: `project(dir)`, `reply(request)`,
`plain(request)` (titles and a flow run's summary), `catalog` (bundled models
the scripted model answers as),
`prepare(dove, ctx)` (before recording), `play(dove, ctx)` (recorded; `ctx.mark`
notes moments, `ctx.probe` saves screenshots), `clip(marks)` (one span or
several), `poster`, `fade`, `crops`, and for windows outside dove's main one
`others` and `compose` (see `computer`), `cleanup` for helper processes.
Gate the scripted workers on what the play shows (`open('build')` in `flow`),
so each happens while its view is up.

The scripted calls have to be ones the app accepts, or guards pause the run
and the clip shows failures: `reply` tells agents apart by their Flock name
(`request.agent`, the `name` the lead gave in `task`); a tool the request
doesn't list (the on-demand ones: `service`, `build`, `browser`, `message`…)
goes out through `tool` (`lib/model.mjs` does this); `yield` takes `result`
(the bundled `reviewer` wants its verdict schema); `write` replaces only a
file the agent has read; a worker gets only its definition's tools (the
bundled `worker` has no `browser` or `computer`: give the scenario `agents`
of its own, as `flow`'s `tester`); and a review agent starts only when the
prompt asks for a review. `model.log` shows every answer and the result it got.

## ffmpeg

`lib/encode.mjs` uses `$FFMPEG`, then `ffmpeg` on PATH, then winget's per-user
package. To install it for the current user only:

```sh
winget install --id Gyan.FFmpeg -e --scope user
```
