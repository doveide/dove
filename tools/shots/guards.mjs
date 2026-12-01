// Guards, every state, screenshotted from a test dove: a scripted model (no
// real model, no network) whose edit a project guard rewinds, whose failing
// command the built-in "same failing command" guard nudges and then pauses;
// the pause card in the composer and in Needs you; Settings › Guards (packs,
// your guards, a skipped file, the editor's live test matching
// and not); the flow editor's Guards sections.
//
//   node tools/shots/guards.mjs [--exe path/to/dove.exe]
//
// Shots go to target/guards-shots/; each step prints a line, and the run fails
// if a step does or if dove draws while nobody touches it.
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..', '..');
const OUT = path.join(REPO, 'target', 'guards-shots');
process.env.REEL_WORK ??= path.join(OUT, 'run');
const { launch, makeHome, sleep } = await import('../reel/lib/dove.mjs');
const { serve, call } = await import('../reel/lib/model.mjs');
const { write, git } = await import('../reel/lib/project.mjs');

const args = process.argv.slice(2);
const exeArg = args.indexOf('--exe');
const exe = exeArg >= 0 ? path.resolve(args[exeArg + 1]) : newest(['debug', 'release'].map((p) => path.join(REPO, 'target', p, 'dove.exe')));

function newest(files) {
  const found = files.filter((file) => fs.existsSync(file));
  if (!found.length) throw new Error('no dove.exe: build it with `cargo build -p dove`');
  return found.sort((a, b) => fs.statSync(b).mtimeMs - fs.statSync(a).mtimeMs)[0];
}

// The project: a small Rust crate, project guards, a guard file that doesn't
// compile.
const NO_BOX_LEAK = `---
description: Box::leak gives memory that is never freed; keep ownership instead.
kind: pattern
condition:
  - "Box::leak\\\\("
scope:
  - "tool:write(*.rs)"
  - "tool:edit(*.rs)"
ladder: [rewind, pause]
---
Don't reach for Box::leak in production code: keep the String, or share it as Arc<str>.
`;
const NO_UNWRAP = `---
description: Library code returns its errors instead of panicking
condition: "\\\\.unwrap\\\\(\\\\)"
scope: ["tool:write(src/**)"]
---
Don't unwrap in library code; return the error with \`?\`.
`;
const BROKEN = `---
kind: pattern
condition:
  - "(unclosed"
---
Never matches: the pattern doesn't compile.
`;
const MIGRATIONS = `---
description: Dropping tables waits for a person
kind: pattern
condition:
  - "(?i)drop\\\\s+table"
scope: ["tool"]
ladder: [pause]
---
Dropping a table needs the user's yes: ask first.
`;

function project(dir) {
  const folder = path.join(dir, 'shop');
  write(folder, {
    'README.md': '# shop\n\nA corner shop.\n',
    'src/lib.rs': 'pub mod store;\n',
    'src/store.rs': 'pub struct Store {\n    name: String,\n}\n',
    '.dove/guards/no-box-leak.md': NO_BOX_LEAK,
    '.dove/guards/broken.md': BROKEN,
    '.dove/guards/no-unwrap.md': NO_UNWRAP,
  });
  git(folder);
  return folder;
}

const LEAKY = 'pub struct Store {\n    name: &\'static str,\n}\n\nimpl Store {\n    pub fn new(name: String) -> Self {\n        Self { name: Box::leak(name.into_boxed_str()) }\n    }\n}\n';
const SHARED = 'use std::sync::Arc;\n\npub struct Store {\n    name: Arc<str>,\n}\n\nimpl Store {\n    pub fn new(name: String) -> Self {\n        Self { name: name.into() }\n    }\n}\n';

const text = (content) => (typeof content === 'string' ? content : Array.isArray(content) ? content.map((part) => part.text ?? '').join('') : '');
const said = (messages, pattern) => messages.some((message) => pattern.test(text(message.content)));

// The prompts the run types; anything else the runtime adds (a guard's
// correction, a reminder) belongs to the turn of the prompt before it.
const PROMPT = /Keep the store name|Run the tests/;

function reply({ messages }) {
  const lastUser = messages.findLastIndex((message) => message.role === 'user' && PROMPT.test(text(message.content)));
  const prompt = text(messages[lastUser]?.content ?? '');
  const since = messages.slice(lastUser + 1);
  if (/store name/.test(prompt)) {
    // Rewound once (the correction is in the context): the clean edit.
    if (since.some((message) => message.role === 'tool')) return { delay: 200, chunk: 25, text: 'Done: the store keeps its name as an `Arc<str>`.' };
    if (said(messages, /Box::leak in production/)) return { delay: 300, tool: call('write', { path: 'src/store.rs', content: SHARED }) };
    return { delay: 300, tool: call('write', { path: 'src/store.rs', content: LEAKY }) };
  }
  if (said(since, /Use the workspace/)) return { delay: 200, chunk: 25, text: 'Understood: this folder has no Cargo.toml; I stopped running the tests.' };
  return { delay: 200, tool: call('bash', { command: 'cargo test -p shop' }) };
}

const results = [];
const shots = [];
function step(name, ok, detail = '') {
  results.push({ name, ok });
  console.log(`${ok ? 'ok  ' : 'FAIL'} ${name}${detail ? ` · ${detail}` : ''}`);
}

async function main() {
  fs.mkdirSync(OUT, { recursive: true });
  const work = process.env.REEL_WORK;
  fs.rmSync(work, { recursive: true, force: true });
  fs.mkdirSync(work, { recursive: true });
  const home = path.join(work, 'home');
  const folder = project(path.join(work, 'project'));
  const model = await serve(reply, { log: path.join(work, 'model.log') });
  makeHome(home, { model: { port: model.port, id: 'opus', name: 'Claude Opus' } });
  write(path.join(home, 'AppData', 'Roaming', 'dove', 'agent', 'guards'), { 'ask-before-drop-table.md': MIGRATIONS });
  // The agent's `cargo test` runs with the test home as USERPROFILE: a
  // RUSTUP_TOOLCHAIN inherited from a build shell makes rustup download that
  // toolchain into it, and the command hangs for minutes instead of failing.
  delete process.env.RUSTUP_TOOLCHAIN;
  const dove = await launch({
    exe,
    home,
    folder,
    width: 1600,
    height: 1000,
    env: { DOVE_REDUCE_MOTION: '1', RUST_BACKTRACE: '1' },
    log: path.join(work, 'dove.stderr.log'),
  });
  // Symbols for a panic's backtrace: the pdb next to the copy that runs.
  const pdb = exe.replace(/\.exe$/, '.pdb');
  if (fs.existsSync(pdb)) fs.copyFileSync(pdb, path.join(work, 'bin', 'dove.pdb'));
  // A dove that stops answering mustn't hang the run.
  const watchdog = setTimeout(() => {
    console.log(`FAIL watchdog: no end after 8 min; last steps: ${results.slice(-3).map((r) => r.name).join(', ')}`);
    dove.screenshot(path.join(OUT, 'failure.png')).catch(() => {});
    setTimeout(() => dove.quit(home).finally(() => process.exit(2)), 2000);
  }, 480000);
  watchdog.unref();
  const state = () => dove.state();
  const ws = async () => (await state()).workspace ?? {};
  const shot = async (name) => {
    await sleep(350);
    const file = path.join(OUT, `${name}.png`);
    await dove.screenshot(file);
    shots.push(file);
    step(`shot ${name}`, true, file);
  };
  const until = async (test, what, timeout = 30000) => {
    try {
      return await dove.until(async (s) => test(s), { timeout, what });
    } catch (error) {
      step(what, false, error.message);
      throw error;
    }
  };
  const clickAt = async ([x, y]) => dove.click(x, y);
  const target = async (name, from = (s) => s.workspace?.guardChips) => {
    const at = await until((s) => from(s)?.[name], `target ${name}`, 15000);
    return at;
  };
  // A clock or an age on screen ("Working 12s", a prompt's "40s") redraws
  // when it reads differently, from the agent panel's ticker; nothing else
  // may draw while nobody touches dove. The ticker's redraw is its
  // `cx.notify()` in `AgentPanel::tick`.
  const agentRs = fs.readFileSync(path.join(REPO, 'crates', 'dove', 'src', 'panes', 'agent.rs'), 'utf8').split('\n');
  const tickAt = agentRs.findIndex((line) => /fn tick\(/.test(line));
  const tickLine = agentRs.findIndex((line, ix) => ix > tickAt && /cx\.notify\(\)/.test(line)) + 1;
  const isTick = (source) => /AgentPanel$/.test(source.what) && source.at.replace(/\\/g, '/').endsWith(`panes/agent.rs:${tickLine}`);
  const idle = async (label) => {
    const a = await dove.stats();
    await sleep(1000);
    const b = await dove.stats();
    const main = (s) => s.windows?.main ?? s.main ?? Object.values(s.windows ?? {})[0] ?? {};
    const drawn = main(b).frames_drawn - main(a).frames_drawn;
    const sources = main(b).frame_sources ?? [];
    const ticks = sources.filter(isTick).reduce((sum, source) => sum + source.count, 0);
    // At most a few clocks tick within a second, each once.
    const ok = sources.every(isTick) && ticks <= 3 && drawn <= ticks;
    step(`idle ${label}`, ok, ok ? (ticks ? `${ticks} clock tick(s)` : '') : `${drawn} frame(s) ${JSON.stringify(sources)}`);
  };

  try {
    await until((s) => s.workspace != null, 'workspace shown');
    // GUARDS_SHOTS=flow: only the flow editor's shots.
    if (process.env.GUARDS_SHOTS !== 'flow') {
    // 1. A rewind: the leaky edit is dropped, the clean one runs.
    await dove.newAgent();
    await sleep(800);
    await dove.type('Keep the store name without copying it');
    await dove.key('enter');
    const chip = await until(
      (s) => Object.keys(s.workspace?.guardChips ?? {}).find((name) => name.startsWith('chip:')),
      'rewind chip',
      60000,
    );
    await until((s) => (s.agents?.sessions ?? []).every((session) => !/Working|Running/i.test(JSON.stringify(session.status ?? ''))), 'turn done', 30000).catch(() => {});
    await sleep(1500);
    await shot('01-chat-rewind-chip');
    await idle('chat with a chip');
    // The finished turn's work log is folded: the first click opens it, the
    // chip then sits lower; click it there.
    const before = (await state()).workspace.guardChips[chip];
    await clickAt(before);
    await sleep(600);
    const after = (await state()).workspace.guardChips[chip];
    if (Math.abs(after[1] - before[1]) > 4) await clickAt(after);
    await sleep(500);
    await shot('02-chat-rewind-detail');
    await idle('chip detail open');

    // 2. The same failing command: nudged, then paused.
    // The chip took focus: back to the prompt ("Ask Flock…").
    await dove.click(360, 532);
    await sleep(300);
    await dove.type('Run the tests');
    await dove.key('enter');
    await target('composer-guard-continue');
    await sleep(800);
    await shot('03-chat-nudge-and-pause');
    await idle('pause card');
    await clickAt(await target('composer-guard-change'));
    await sleep(300);
    await dove.type('Use the workspace root, there is no Cargo.toml here');
    await shot('04-pause-change-approach');

    // 3. The pause in the orchestration view's Needs you.
    await dove.action('dove::OrchestrationView');
    await sleep(1500);
    await shot('05-needs-you-pause');
    const change = (await ws()).guardChips?.['needs-guard-change'];
    if (change) {
      await clickAt(change);
      await sleep(500);
      await shot('06-needs-you-change-approach');
      await dove.key('escape');
    }
    await dove.action('dove::OrchestrationView').catch(() => {});
    await dove.key('escape').catch(() => {});
    await sleep(500);

    // Send the direction from the composer.
    const send = (await ws()).guardChips?.['composer-guard-send'];
    if (send) await clickAt(send);
    await sleep(3000);
    const chips = Object.keys((await ws()).guardChips ?? {}).filter((name) => name.startsWith('chip:'));
    step('pause answered: two chips or more', chips.length >= 2, chips.join(', '));
    await shot('07-chat-after-pause');

    // 4. Settings › Guards.
    await dove.action('dove::OpenGuardsSettings');
    await until((s) => s.workspace?.settingsSheet?.guards?.loaded, 'guards loaded');
    await sleep(800);
    await shot('10-settings-guards');
    await idle('settings guards');
    const settings = (s) => s.workspace?.settingsSheet?.guards?.targets;
    await clickAt(await target('pack-0-row', settings));
    await sleep(500);
    await shot('11-settings-guards-pack-open');
    // Fold the pack again, then scroll the page down: whichever wheel sign
    // moves the master switch's row up.
    await clickAt(await target('pack-0-row', settings));
    await sleep(400);
    const scrollPage = async (lines) => {
      const before = (await ws()).settingsSheet?.guards?.targets?.all?.[1];
      await dove.move(900, 600);
      for (const sign of [-1, 1]) {
        for (let i = 0; i < 6; i++) await dove.scroll(900, 600, sign * lines);
        await sleep(400);
        const after = (await ws()).settingsSheet?.guards?.targets?.all?.[1];
        if (after === undefined || before === undefined || Math.abs(after - before) > 4) return sign;
      }
      return 0;
    };
    const down = await scrollPage(120);
    step('settings page scrolls', down !== 0, `sign ${down}`);
    await shot('12-settings-guards-files-firings');
    const height = (await state()).window.height;
    const wrong = (await ws()).settingsSheet?.guards?.targets?.['wrong-0'];
    if (wrong && wrong[1] < height) {
      await clickAt(wrong);
      await sleep(600);
      await shot('13-settings-guards-false-alarm');
    } else {
      step('"This was wrong" on screen', false, JSON.stringify(wrong));
    }
    for (let i = 0; i < 10; i++) await dove.scroll(900, 600, down * 120);
    await sleep(400);
    await shot('14-settings-guards-problems');

    // The editor on no-box-leak, its live test matching and not.
    for (let i = 0; i < 20; i++) await dove.scroll(900, 600, -down * 120);
    await sleep(400);
    await clickAt(await target('edit-0', settings));
    await until((s) => s.workspace?.settingsSheet?.guards?.editor, 'editor open');
    await sleep(400);
    await shot('15-guard-editor');
    // The sample field is the second textarea: Tab from the guard file.
    await dove.key('tab');
    await dove.type('Self { name: Box::leak(name.into_boxed_str()) }');
    await sleep(600);
    const matched = (await ws()).settingsSheet?.guards?.editor?.matches;
    step('live test matches', matched >= 1, `matches ${matched}`);
    // The verdict sits under the fields: bring it into view.
    for (let i = 0; i < 6; i++) await dove.scroll(900, 600, down * 120);
    await sleep(300);
    await shot('16-guard-editor-test-match');
    await dove.key('ctrl-a');
    await dove.type('Self { name: name.into() }');
    await sleep(600);
    const missed = (await ws()).settingsSheet?.guards?.editor?.matches;
    step('live test misses', missed === 0, `matches ${missed}`);
    await shot('17-guard-editor-test-no-match');
    await idle('guard editor');
    await clickAt(await target('back', settings));
    await dove.key('escape');
    await sleep(600);
    }

    // 5. The flow editor: an agent node's Guards and the flow's.
    await dove.action('dove::EditFlockFlow');
    const nodes = await until((s) => s.workspace?.flowEditor?.nodes?.length && s.workspace.flowEditor.nodes, 'flow editor', 20000);
    await sleep(800);
    await shot('20-flow-settings-guards');
    const addFlow = (await ws()).flowEditor?.inspector?.targets?.['flow-guard-add'];
    if (addFlow) {
      await clickAt(addFlow);
      await sleep(400);
      await shot('21-flow-guards-menu');
      await dove.key('escape');
    }
    const agent = nodes.find((node) => /agent|lead/i.test(node.kind)) ?? nodes[0];
    const [x, y, w] = agent.screen ? [agent.screen[0], agent.screen[1], agent.size?.[0] ?? 200] : [800, 400, 0];
    await dove.click(x + w / 2, y + 16);
    await sleep(600);
    const addNode = (await ws()).flowEditor?.inspector?.targets?.['guard-add'];
    if (addNode) {
      await clickAt(addNode);
      await sleep(400);
      await shot('22-flow-node-guards-menu');
      // Its first entry (Same call repeated), a row under Add guard.
      await dove.click(addNode[0] + 20, addNode[1] + 36);
      await sleep(600);
    } else {
      step('node guard-add target', false);
    }
    await shot('23-flow-node-guards');
  } catch (error) {
    step('run', false, error.stack);
    await dove.screenshot(path.join(OUT, 'failure.png')).catch(() => {});
  } finally {
    await dove.quit(home);
    model.close();
  }
  const failed = results.filter((result) => !result.ok);
  console.log(failed.length ? `FAIL ${failed.length} step(s)` : 'PASS');
  process.exit(failed.length ? 1 : 0);
}

await main();
