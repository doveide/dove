# Flow editor screenshots

Drive a test dove with a script, screenshot it and put each shot next to its
design. Node built-ins and `tools/reel/lib` only; nothing to install.

```
node tools/shots/run.mjs <script.jsonl>... [--exe path] [--keep] [--dry]
node tools/shots/compare.mjs <shot.png> <design.png> <name> [regions.json]
```

`run.mjs` gives each script a fresh profile (`makeHome`) and a small git
project, launches dove at 1600x1000 logical px with `DOVE_AUTOMATION=1`,
`DOVE_REDUCE_MOTION=1`, plays the steps, then quits dove and kills the
profile's daemons, pass or fail. It prints one line per step and
`PASS`/`FAIL` per script, and exits with 1 if any script failed.

- `--exe`: the dove to run. The default is the newer of
  `target/debug/dove.exe` and `target/release/dove.exe`.
- `--keep`: keep `target/flow-shots/run/<script>/` after a pass. A failed
  run's folder is always kept.
- `--dry`: parse and print the steps without launching anything.

## Script format

A script has one JSON object per line. Blank lines and lines starting with
`//` are skipped. Relative paths are resolved from the repository root.

| Step | What it does |
|---|---|
| `{"setup": {"flows": [path…], "env": {…}, "settings": {…}}}` | Optional, and only as the first step. Copies each flow into `<home>/AppData/Roaming/dove/agent/flows/<id>.dove-flow`, using the file's `id`. Adds `env` to dove's environment and merges `settings` into `settings.json`. |
| `{"cmd": "key", …}` | Sends any automation command (`crates/dove/src/automation/protocol.rs`) unchanged. If the answer isn't `ok`, the script fails. |
| `{"shot": "name", "design": "editor", "regions": {…}}` | Saves a screenshot as `target/flow-shots/<name>.png`. If `design` is given, it is compared with that design (see below). `design` is `editor`, `tools`, `swarms`, `templates` or a PNG path. `regions` is optional. |
| `{"expect": "dot.path", "equals": json}` or `"matches": "regex"` | Checks a value in the `state` answer, e.g. `window.width` or `flow_editor.nodes.length`. Array indices can be written `a.0` or `a[0]`. `matches` tests strings as they are and anything else as its JSON. |
| `{"until": "dot.path", "equals"/"matches": …, "timeout": ms}` | Polls `state` until the value passes. The default timeout is 10000 ms. |
| `{"save_state": "name"}` | Saves the current `state` answer. |
| `{"expect_state": "name", "path": "flow_editor"}` | Deep-compares the subtree at `path` with the saved state (the whole state if `path` is omitted), e.g. to check that undo returns to the start. |
| `{"idle": ms}` | Reads `stats` twice, `ms` apart, with no input in between. Fails, printing both readings, unless the main window's `frames_drawn` is unchanged and its `frame_sources` is empty. |
| `{"sleep": ms}` | Waits. |

`example.jsonl` uses each kind of step.

## Compare

`compare.mjs` (CLI, or `compare({shot, design, name, regions?, out?})`) scales
the design and the screenshot to the smaller of their two heights with a box
filter. This works whatever the test window's scale is. It writes:

- `target/flow-shots/<name>.side-by-side.png`: the design on the left, the
  app on the right, with a 16 px gap between them.
- `target/flow-shots/<name>.report.txt`: for each region, the mean absolute
  RGB difference, the mean colour of each side and the per-channel delta
  (app minus design). Regions with a difference of 10 or more are marked
  with `*`.

Regions are `{"name": [x, y, w, h]}` in the design's logical px (the design
PNGs are 2x). The default is the whole image plus a 4x4 grid (`r0c0`…`r3c3`).
On the CLI, the regions argument is a JSON file or an inline JSON object.

The design PNGs are read from `$DOVE_DESIGN_DIR`, else this checkout's
`design/app`, else `../dove/design/app` next to it.

## Outputs

- `target/flow-shots/<shot>.png`, `.side-by-side.png`, `.report.txt`
- `target/flow-shots/run/<script>/`: `home/` (the test profile), `project/`,
  `dove.stderr.log`
- `target/flow-shots/run/bin/dove.exe`: the copy of dove that runs, so a
  build can't replace it mid-run
