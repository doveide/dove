// Replay `.jsonl` scripts against a test dove: a fresh profile and project
// per script, dove at 1600x1000 logical px driven over the automation pipe,
// screenshots compared with the design PNGs (compare.mjs). See README.md.
//
//   node tools/shots/run.mjs <script.jsonl>... [--exe path] [--keep] [--dry]
import fs from 'node:fs';
import path from 'node:path';
import { spawnSync } from 'node:child_process';
import { OUT, REPO, compare } from './compare.mjs';
import { git, write } from '../reel/lib/project.mjs';

/** Per-script profiles, projects and dove logs: `<RUN>/<script>/`. */
const RUN = path.join(OUT, 'run');
const WINDOW = { width: 1600, height: 1000 };
const DESIGNS = {
  editor: 'flock-flow-editor.png',
  tools: 'flock-flow-tools.png',
  swarms: 'flock-flow-swarms-live.png',
  templates: 'flock-flow-basic-templates.png',
};
const UNTIL_TIMEOUT = 10000;
/** One key per step kind; the keys each may carry besides it. */
const KINDS = {
  shot: ['design', 'regions'],
  expect: ['equals', 'matches'],
  until: ['equals', 'matches', 'timeout'],
  save_state: [],
  expect_state: ['path'],
  idle: [],
  sleep: [],
  click_node: ['count', 'modifiers', 'offset'],
  drag_node: ['by'],
  drag_ports: [],
  drag_palette: ['to'],
  click_target: [],
  nchittest: ['equals'],
};

const PROJECT = {
  'README.md': '# Corner shop\n\nA tiny project for the flow editor screenshots.\n',
  'src/shop.js': "export function total(items) {\n  return items.reduce((sum, item) => sum + item.price, 0);\n}\n",
};

/** The design PNGs: $DOVE_DESIGN_DIR, this checkout's design/app, or the main checkout's next to it. */
function designDir() {
  const candidates = [process.env.DOVE_DESIGN_DIR, path.join(REPO, 'design', 'app'), path.join(REPO, '..', 'dove', 'design', 'app')];
  return candidates.find((dir) => dir && fs.existsSync(path.join(dir, DESIGNS.editor))) ?? candidates[2];
}

/** A path in a script: absolute, or relative to the repository root. */
const fromRepo = (file) => path.resolve(REPO, file);

class ScriptError extends Error {}

/** `{ name, file, setup, steps }` from the script at `file`; throws a ScriptError naming the line. */
function parse(file) {
  const name = path.basename(file).replace(/\.jsonl$/i, '');
  const setup = { flows: [], env: {}, settings: {} };
  const steps = [];
  const saved = new Set();
  const lines = fs.readFileSync(file, 'utf8').split(/\r?\n/);
  lines.forEach((text, index) => {
    const line = index + 1;
    const trimmed = text.trim();
    if (!trimmed || trimmed.startsWith('//')) return;
    const fail = (message) => {
      throw new ScriptError(`${file}:${line}: ${message}`);
    };
    let json;
    try {
      json = JSON.parse(trimmed);
    } catch (error) {
      fail(`not JSON: ${error.message}`);
    }
    if (!json || typeof json !== 'object' || Array.isArray(json)) fail('want a JSON object');
    if ('setup' in json) {
      if (steps.length || setup.line) fail('`setup` must be the first step');
      if (Object.keys(json).length !== 1) fail('`setup` takes nothing beside it');
      const { flows = [], env = {}, settings = {}, default: chosen, ...rest } = json.setup ?? {};
      if (Object.keys(rest).length) fail(`unknown setup keys: ${Object.keys(rest).join(', ')}`);
      if (chosen !== undefined && typeof chosen !== 'string') fail('`setup.default` wants a flow id');
      setup.default = chosen;
      if (!Array.isArray(flows) || !flows.every((flow) => typeof flow === 'string')) fail('`setup.flows` wants an array of paths');
      if (!isObject(env)) fail('`setup.env` wants an object');
      if (!isObject(settings)) fail('`setup.settings` wants an object');
      setup.line = line;
      setup.flows = flows.map((flow) => {
        const full = fromRepo(flow);
        let id;
        try {
          id = JSON.parse(fs.readFileSync(full, 'utf8')).id;
        } catch (error) {
          fail(`flow ${flow}: ${error.message}`);
        }
        if (typeof id !== 'string' || !/^[\w.-]+$/.test(id)) fail(`flow ${flow}: no usable \`id\` (${JSON.stringify(id)})`);
        return { file: full, id };
      });
      setup.env = Object.fromEntries(Object.entries(env).map(([key, value]) => [key, String(value)]));
      setup.settings = settings;
      return;
    }
    if ('cmd' in json) {
      if (typeof json.cmd !== 'string') fail('`cmd` wants a string');
      steps.push({ line, kind: 'cmd', json });
      return;
    }
    const kinds = Object.keys(KINDS).filter((kind) => kind in json);
    if (kinds.length !== 1) fail(kinds.length ? `one step at a time: ${kinds.join(', ')}` : `no step: want cmd, ${Object.keys(KINDS).join(', ')}`);
    const [kind] = kinds;
    const extra = Object.keys(json).filter((key) => key !== kind && !KINDS[kind].includes(key));
    if (extra.length) fail(`unknown keys for ${kind}: ${extra.join(', ')}`);
    const step = { line, kind, json };
    switch (kind) {
      case 'shot': {
        if (typeof json.shot !== 'string' || !/^[\w.-]+$/.test(json.shot)) fail('`shot` wants a file name (letters, digits, _ . -)');
        if (json.design !== undefined) {
          if (typeof json.design !== 'string') fail('`design` wants a name or a path');
          step.design = DESIGNS[json.design] ? path.join(designDir(), DESIGNS[json.design]) : fromRepo(json.design);
          if (!fs.existsSync(step.design)) fail(`no design at ${step.design}`);
        } else if (json.regions !== undefined) fail('`regions` needs a `design`');
        if (json.regions !== undefined) {
          if (!isObject(json.regions)) fail('`regions` wants { name: [x, y, w, h] }');
          for (const [region, rect] of Object.entries(json.regions)) {
            if (!Array.isArray(rect) || rect.length !== 4 || !rect.every(Number.isFinite)) fail(`region ${region}: want [x, y, w, h]`);
          }
        }
        break;
      }
      case 'expect':
      case 'until': {
        if (typeof json[kind] !== 'string' || !json[kind]) fail(`\`${kind}\` wants a dot path into the state answer`);
        if (('equals' in json) === ('matches' in json)) fail('want one of `equals` or `matches`');
        if ('matches' in json) {
          if (typeof json.matches !== 'string') fail('`matches` wants a regex string');
          try {
            step.regex = new RegExp(json.matches);
          } catch (error) {
            fail(error.message);
          }
        }
        if (json.timeout !== undefined && !(json.timeout > 0)) fail('`timeout` wants ms');
        break;
      }
      case 'save_state':
        if (typeof json.save_state !== 'string' || !json.save_state) fail('`save_state` wants a name');
        saved.add(json.save_state);
        break;
      case 'expect_state':
        if (!saved.has(json.expect_state)) fail(`no state saved as ${JSON.stringify(json.expect_state)} before this line`);
        if (json.path !== undefined && typeof json.path !== 'string') fail('`path` wants a dot path');
        break;
      case 'idle':
      case 'sleep':
        if (!(Number.isFinite(json[kind]) && json[kind] >= 0)) fail(`\`${kind}\` wants ms`);
        break;
      case 'click_node':
      case 'drag_node':
        if (typeof json[kind] !== 'string') fail(`\`${kind}\` wants a node id`);
        if (kind === 'drag_node' && !(Array.isArray(json.by) && json.by.length === 2)) fail('`by` wants [dx, dy]');
        break;
      case 'nchittest':
        if (!(Array.isArray(json.nchittest) && json.nchittest.length === 2) || !Number.isInteger(json.equals)) fail('`nchittest` wants [x, y] and `equals`: a hit-test code');
        break;
      case 'click_target':
        if (typeof json.click_target !== 'string') fail('`click_target` wants an inspector target name');
        break;
      case 'drag_palette':
        if (typeof json.drag_palette !== 'string' || !(Array.isArray(json.to) && json.to.length === 2)) fail('`drag_palette` wants a kind id and `to: [x, y]`');
        break;
      case 'drag_ports':
        if (!Array.isArray(json.drag_ports) || json.drag_ports.length !== 2) fail('`drag_ports` wants ["node.port", "node.port" | [x, y]]');
        break;
    }
    steps.push(step);
  });
  return { name, file, setup, steps };
}

const isObject = (value) => !!value && typeof value === 'object' && !Array.isArray(value);

/** The value at `dotted` ("a.b.0.c", "a.b[0].c", "list.length") in `root`; undefined when missing. */
function at(root, dotted) {
  if (!dotted) return root;
  let value = root;
  for (const key of dotted.replace(/\[(\d+)\]/g, '.$1').split('.').filter(Boolean)) {
    if (value === null || value === undefined) return undefined;
    value = value[key];
  }
  return value;
}

/** Where `a` and `b` first differ (a path and both values), or null when deep-equal. */
function difference(a, b, where = '') {
  if (Object.is(a, b)) return null;
  if (isObject(a) && isObject(b)) {
    for (const key of new Set([...Object.keys(a), ...Object.keys(b)])) {
      const found = difference(a[key], b[key], where ? `${where}.${key}` : key);
      if (found) return found;
    }
    return null;
  }
  if (Array.isArray(a) && Array.isArray(b)) {
    if (a.length !== b.length) return { where: `${where}.length`, a: a.length, b: b.length };
    for (let i = 0; i < a.length; i++) {
      const found = difference(a[i], b[i], `${where}.${i}`);
      if (found) return found;
    }
    return null;
  }
  return { where: where || '(root)', a, b };
}

const show = (value, max = 160) => {
  const text = value === undefined ? 'undefined' : JSON.stringify(value);
  return text.length > max ? text.slice(0, max) + '…' : text;
};

/** Whether `value` passes an expect/until step; else why not. */
function check(step, value) {
  const { json } = step;
  const name = json.expect ?? json.until;
  if (step.regex) {
    const text = typeof value === 'string' ? value : show(value, Infinity);
    return step.regex.test(text) ? null : `${name} is ${show(value)}, want it to match /${json.matches}/`;
  }
  const found = difference(value, json.equals);
  return found ? `${name} is ${show(value)}, want ${show(json.equals)}` + (found.where === '(root)' ? '' : ` (differs at ${found.where})`) : null;
}

/** Run one step; a line about what it found, or a thrown Error. */
async function play(step, dove, ctx) {
  const { json } = step;
  switch (step.kind) {
    case 'cmd': {
      const answer = await dove.send(json);
      return json.cmd === 'state' || json.cmd === 'stats' ? 'ok' : show(withoutOk(answer), 120);
    }
    case 'shot': {
      const file = path.join(OUT, `${json.shot}.png`);
      const answer = await dove.screenshot(file);
      let line = `${answer.width}x${answer.height}${answer.settled === false ? ' (not settled)' : ''} -> ${file}`;
      if (step.design) {
        const result = compare({ shot: file, design: step.design, name: json.shot, regions: json.regions });
        const whole = result.regions[0];
        line += `; vs ${path.basename(step.design)}: ${whole.name} diff ${whole.diff?.toFixed(1) ?? '-'}, ${result.sideBySide}`;
      }
      return line;
    }
    case 'expect': {
      const value = at(await dove.state(), json.expect);
      const failure = check(step, value);
      if (failure) throw new Error(failure);
      return show(value, 80);
    }
    case 'until': {
      const timeout = json.timeout ?? UNTIL_TIMEOUT;
      const started = Date.now();
      for (;;) {
        const value = at(await dove.state(), json.until);
        const failure = check(step, value);
        if (!failure) return `${show(value, 80)} after ${Date.now() - started} ms`;
        if (Date.now() - started > timeout) throw new Error(`timed out after ${timeout} ms: ${failure}`);
        await ctx.sleep(100);
      }
    }
    case 'save_state':
      ctx.saved.set(json.save_state, withoutOk(await dove.state()));
      return 'saved';
    case 'expect_state': {
      const now = withoutOk(await dove.state());
      const found = difference(at(ctx.saved.get(json.expect_state), json.path), at(now, json.path));
      if (found) {
        const where = [json.path, found.where === '(root)' ? '' : found.where].filter(Boolean).join('.') || '(root)';
        throw new Error(`differs from ${json.expect_state} at ${where}: was ${show(found.a)}, now ${show(found.b)}`);
      }
      return `equal to ${json.expect_state}${json.path ? ` at ${json.path}` : ''}`;
    }
    case 'idle': {
      const before = mainWindow(await dove.stats());
      await ctx.sleep(json.idle);
      const after = mainWindow(await dove.stats());
      const drawn = after.frames_drawn - before.frames_drawn;
      if (drawn !== 0 || after.frame_sources.length) {
        throw new Error(
          `drew ${drawn} frame(s) in ${json.idle} ms with no input; sources ${JSON.stringify(after.frame_sources)}; ` +
            `stats before ${JSON.stringify(before)}; after ${JSON.stringify(after)}`,
        );
      }
      return `no frames in ${json.idle} ms`;
    }
    case 'sleep':
      await ctx.sleep(json.sleep);
      return '';
    // The flow editor's cards and ports, by id, from the `state` answer.
    case 'click_node': {
      const node = await editorNode(dove, json.click_node);
      const [x, y] = [node.screen[0] + node.size[0] / 2 + (json.offset?.[0] ?? 0), node.screen[1] + 16 + (json.offset?.[1] ?? 0)];
      await dove.click(x, y, { count: json.count ?? 1, modifiers: json.modifiers ?? '' });
      return `at ${x.toFixed(0)},${y.toFixed(0)}`;
    }
    case 'drag_node': {
      const node = await editorNode(dove, json.drag_node);
      const from = [node.screen[0] + node.size[0] / 2, node.screen[1] + 16];
      const to = [from[0] + json.by[0], from[1] + json.by[1]];
      await dove.send({ cmd: 'drag', from, to, steps: 12 });
      return `${from.map(Math.round)} -> ${to.map(Math.round)}`;
    }
    // What Windows hit-tests at a window point (logical px): 1 client,
    // 2 caption (drag), 8 minimize, 9 maximize, 20 close.
    case 'nchittest': {
      // GPUI answers from the hitboxes under its last known pointer: move there first.
      await dove.move(json.nchittest[0], json.nchittest[1]);
      const { window } = await dove.state();
      const [x, y] = json.nchittest.map((v) => Math.round(v * window.scale));
      const script = path.join(REPO, 'tools', 'shots', 'nchittest.ps1');
      const result = spawnSync('powershell', ['-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', script, String(dove.pid), String(x), String(y)], { encoding: 'utf8' });
      const answer = Number((result.stdout ?? '').trim());
      if (answer !== json.equals) throw new Error(`hit-test at ${json.nchittest} is ${(result.stdout ?? '').trim() || result.stderr}, want ${json.equals}`);
      return `${answer}`;
    }
    case 'click_target': {
      const targets = (await dove.state()).workspace?.flowEditor?.inspector?.targets ?? {};
      const at = targets[json.click_target];
      if (!at) throw new Error(`no inspector target ${json.click_target}; targets: ${Object.keys(targets).join(' ')}`);
      await dove.click(at[0], at[1]);
      return `at ${at.map(Math.round)}`;
    }
    case 'drag_palette': {
      const rows = (await dove.state()).workspace?.flowEditor?.palette ?? {};
      const from = rows[json.drag_palette];
      if (!from) throw new Error(`no palette row ${json.drag_palette}; rows: ${Object.keys(rows).join(' ')}`);
      await dove.send({ cmd: 'drag', from, to: json.to, steps: 16 });
      return `${from.map(Math.round)} -> ${json.to}`;
    }
    case 'drag_ports': {
      const ports = (await dove.state()).workspace?.flowEditorPorts ?? {};
      const [a, b] = json.drag_ports;
      const from = ports[a];
      const to = typeof b === 'string' ? ports[b] : b;
      if (!from || !to) throw new Error(`no port ${!from ? a : b}; ports: ${Object.keys(ports).join(' ')}`);
      await dove.send({ cmd: 'drag', from, to, steps: 14 });
      return `${from.map(Math.round)} -> ${to.map(Math.round)}`;
    }
  }
}

/** A card of the flow editor's shown graph, from `state.flowEditor.nodes`. */
async function editorNode(dove, id) {
  const nodes = (await dove.state()).workspace?.flowEditor?.nodes ?? [];
  const node = nodes.find((node) => node.id === id);
  if (!node || !node.screen || !node.size) throw new Error(`no card ${id} in the flow editor; cards: ${nodes.map((node) => node.id).join(' ')}`);
  return node;
}

function withoutOk(answer) {
  const { ok, id, ...rest } = answer;
  return rest;
}

function mainWindow(stats) {
  const main = stats.windows?.find((window) => window.main);
  if (!main) throw new Error(`no main window in stats: ${show(stats, 400)}`);
  return main;
}

/** The newer of target/debug/dove.exe and target/release/dove.exe. */
function defaultExe() {
  const built = ['debug', 'release']
    .map((profile) => path.join(REPO, 'target', profile, 'dove.exe'))
    .filter((exe) => fs.existsSync(exe))
    .map((exe) => ({ exe, at: fs.statSync(exe).mtimeMs }));
  if (!built.length) throw new Error('no target/debug/dove.exe or target/release/dove.exe: build dove or pass --exe');
  return built.sort((a, b) => b.at - a.at)[0].exe;
}

/** Run `script` on a fresh test dove; true when every step passed. */
async function runScript(script, { exe, keep, lib }) {
  const { launch, makeHome, sleep } = lib;
  const work = path.join(RUN, script.name);
  fs.rmSync(work, { recursive: true, force: true, maxRetries: 5 });
  fs.mkdirSync(work, { recursive: true });
  const home = path.join(work, 'home');
  makeHome(home, { settings: script.setup.settings });
  const flows = path.join(home, 'AppData', 'Roaming', 'dove', 'agent', 'flows');
  for (const flow of script.setup.flows) {
    fs.mkdirSync(flows, { recursive: true });
    fs.copyFileSync(flow.file, path.join(flows, `${flow.id}.dove-flow`));
  }
  if (script.setup.default) {
    // Every project (with no mapping of its own) uses this flow.
    fs.mkdirSync(flows, { recursive: true });
    const index = { format: 'dove-flow-index', version: 1, default: script.setup.default, projects: {} };
    fs.writeFileSync(path.join(flows, 'index.json'), JSON.stringify(index, null, 2));
  }
  const folder = path.join(work, 'project');
  write(folder, PROJECT);
  git(folder);
  const log = path.join(work, 'dove.stderr.log');
  const ctx = { sleep, saved: new Map() };
  let dove;
  let passed = false;
  try {
    dove = await launch({ exe, home, folder, ...WINDOW, env: { DOVE_REDUCE_MOTION: '1', ...script.setup.env }, log });
    const { window } = await dove.state();
    console.log(`  dove ${dove.pid}: ${window.width}x${window.height} at ${window.scale}x, log ${log}`);
    for (const step of script.steps) {
      const started = Date.now();
      try {
        const found = await play(step, dove, ctx);
        console.log(`  L${step.line} ok   ${label(step)}${found ? `: ${found}` : ''} (${Date.now() - started} ms)`);
      } catch (error) {
        console.log(`  L${step.line} FAIL ${label(step)}: ${error.message}`);
        throw new ScriptError(`${script.file}:${step.line}: ${error.message}`);
      }
    }
    passed = true;
  } catch (error) {
    if (!(error instanceof ScriptError)) console.log(`  ${error.stack ?? error.message}`);
  } finally {
    // Quits dove and kills the profile's daemons, whatever happened.
    if (dove) await dove.quit(home);
  }
  if (passed && !keep) fs.rmSync(work, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
  return passed;
}

const label = (step) => show(step.json, 100);

async function main(argv) {
  const scripts = [];
  let exe;
  let keep = false;
  let dry = false;
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === '--exe') exe = argv[++i];
    else if (arg === '--keep') keep = true;
    else if (arg === '--dry') dry = true;
    else if (arg.startsWith('--')) throw new Error(`unknown flag ${arg}`);
    else scripts.push(arg);
  }
  if (!scripts.length || (argv.includes('--exe') && !exe)) {
    console.error('usage: node tools/shots/run.mjs <script.jsonl>... [--exe path] [--keep] [--dry]');
    return 2;
  }
  const parsed = [];
  let failed = 0;
  for (const file of scripts) {
    try {
      parsed.push(parse(path.resolve(file)));
    } catch (error) {
      if (!(error instanceof ScriptError)) throw error;
      console.log(`${error.message}\nFAIL ${file}`);
      failed++;
    }
  }
  if (dry) {
    for (const script of parsed) {
      console.log(`${script.name} (${script.file})`);
      const { flows, env, settings, line } = script.setup;
      if (line) {
        console.log(`  L${line} setup`);
        for (const flow of flows) console.log(`    flow ${flow.id} <- ${flow.file}`);
        if (Object.keys(env).length) console.log(`    env ${show(env)}`);
        if (Object.keys(settings).length) console.log(`    settings ${show(settings)}`);
      }
      for (const step of script.steps) {
        console.log(`  L${step.line} ${step.kind.padEnd(12)} ${label(step)}${step.design ? `  (design ${step.design})` : ''}`);
      }
      console.log(`PARSED ${script.name}: ${script.steps.length} steps`);
    }
    return failed ? 1 : 0;
  }
  exe = exe ? path.resolve(exe) : defaultExe();
  // The launcher copies the exe into $REEL_WORK/bin: keep it under ours.
  process.env.REEL_WORK = RUN;
  const lib = await import('../reel/lib/dove.mjs');
  console.log(`dove: ${exe}`);
  for (const script of parsed) {
    console.log(`${script.name} (${script.file})`);
    const passed = await runScript(script, { exe, keep, lib });
    console.log(`${passed ? 'PASS' : 'FAIL'} ${script.name}`);
    if (!passed) failed++;
  }
  return failed ? 1 : 0;
}

main(process.argv.slice(2)).then(
  (code) => process.exit(code),
  (error) => {
    console.error(error.stack ?? error.message);
    process.exit(1);
  },
);
