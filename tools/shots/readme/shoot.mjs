// The README's screenshots: each `.jsonl` script here runs on a fresh test
// dove (1440x900 logical px, DOVE_AUTOMATION=1, DOVE_REDUCE_MOTION=1, its
// window parked off-screen) opened on the demo projects under C:\dev
// (projects.mjs, rebuilt per script), and saves its shots to
// target/readme-shots/<shot>.png.
//
//   node tools/shots/readme/shoot.mjs [script...] [--exe path] [--keep]
//
// --keep leaves the last script's dove running (its pid is printed) to drive
// further with dove-ctl; quit it with `dove-ctl <pid> '{"cmd":"quit"}'`.
//
// The shots need rust-analyzer as dove installs it: run once with --keep,
// click Install on the editor's "Rust support needs rust-analyzer" bar, then
// copy <home>/AppData/Local/dove/servers to C:\dev\.readme-shots\servers;
// every later profile gets a copy. The demo builds with the MSVC toolchain
// (rustup's stable-x86_64-pc-windows-msvc).
//
// A script has one JSON object per line ('//' lines and blank ones skipped):
//   {"setup": {"theme": "Ivory", "variant": "failing-test", "open": ["corner-shop", …], "settings": {…}}}
//       first line only: the demo variant, extra projects open beside tally, settings.json fields
//   {"cmd": …}                        any automation command, sent as it is
//   {"key": "ctrl-k"}, {"type": "text"}, {"action": "dove::X", "data": …}, {"click": [x, y], "count": 2}
//   {"move": [x, y]}, {"scroll": [x, y], "dy": 3}, {"drag": [x, y], "to": [x, y]}
//   {"until": "dot.path", "matches": "regex", "timeout": ms}   poll `state`
//   {"sleep": ms}
//   {"shot": "name"}                  target/readme-shots/<name>.png
//   {"probe": "name"}                 <work>/<script>/probe-<name>.png, for reading positions off
//   {"dump": "dot.path"}              print that part of `state`
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const HERE = path.dirname(fileURLToPath(import.meta.url));
const REPO = path.resolve(HERE, '..', '..', '..');
const OUT = path.join(REPO, 'target', 'readme-shots');
// Profiles and the copied dove live under C:\dev too: nothing in a frame
// may show the user's home.
process.env.REEL_WORK ??= 'C:\\dev\\.readme-shots';
const { WORK, launch, makeHome, sleep } = await import('../../reel/lib/dove.mjs');
const { DEV, tally, others } = await import('./projects.mjs');

const WINDOW = { width: 1440, height: 900 };

const args = process.argv.slice(2);
const option = (name) => (args.includes(name) ? args.splice(args.indexOf(name), 2)[1] : undefined);
const exe = path.resolve(option('--exe') ?? path.join(REPO, 'target', 'release', 'dove.exe'));
const keep = args.includes('--keep') && !!args.splice(args.indexOf('--keep'), 1);
const scripts = (args.length ? args : fs.readdirSync(HERE).filter((file) => file.endsWith('.jsonl')).map((file) => file.slice(0, -6))).map((name) =>
  path.join(HERE, name.endsWith('.jsonl') ? name : `${name}.jsonl`),
);

// No credential of the user's may reach a test dove (Settings › Providers
// would list its provider as signed in): drop every key and token variable.
// A script adds fake ones in `setup.env` when it wants a row configured.
for (const name of Object.keys(process.env)) if (/(API_KEY|_KEY|TOKEN|SECRET)$/i.test(name)) delete process.env[name];

/** The toolchain the demo builds with, outside the test profile (rustup reads USERPROFILE otherwise). */
const TOOLCHAIN_ENV = {
  CARGO_HOME: process.env.CARGO_HOME ?? path.join(os.homedir(), '.cargo'),
  RUSTUP_HOME: process.env.RUSTUP_HOME ?? path.join(os.homedir(), '.rustup'),
  RUSTUP_TOOLCHAIN: 'stable-x86_64-pc-windows-msvc',
  DOVE_REDUCE_MOTION: '1',
  // Builds land outside the project, so its file tree has no target/.
  CARGO_TARGET_DIR: path.join(WORK, 'cargo-target'),
};

function parse(file) {
  return fs
    .readFileSync(file, 'utf8')
    .split(/\r?\n/)
    .map((line, n) => [line.trim(), n + 1])
    .filter(([line]) => line && !line.startsWith('//'))
    .map(([line, n]) => {
      try {
        return JSON.parse(line);
      } catch (error) {
        throw new Error(`${path.basename(file)}:${n}: ${error.message}`);
      }
    });
}

function at(root, dotted) {
  let value = root;
  for (const key of dotted.replace(/\[(\d+)\]/g, '.$1').split('.').filter(Boolean)) value = value?.[key];
  return value;
}

const show = (value, max = 200) => {
  const text = value === undefined ? 'undefined' : typeof value === 'string' ? value : JSON.stringify(value);
  return text.length > max ? text.slice(0, max) + '…' : text;
};

async function step(json, dove, ctx) {
  if ('cmd' in json) return show(await dove.send(json), 120);
  if ('key' in json) return dove.key(json.key).then(() => '');
  if ('type' in json) return dove.type(json.type).then(() => '');
  if ('action' in json) return dove.action(json.action, json.data).then(() => '');
  if ('click' in json) return dove.click(json.click[0], json.click[1], { count: json.count ?? 1, button: json.button ?? 'left', modifiers: json.modifiers ?? '' }).then(() => '');
  if ('move' in json) return dove.move(json.move[0], json.move[1]).then(() => '');
  if ('scroll' in json) return dove.scroll(json.scroll[0], json.scroll[1], json.dy ?? 0, json.dx ?? 0).then(() => '');
  if ('drag' in json) return dove.drag(json.drag, json.to, json.steps ?? 10).then(() => '');
  if ('sleep' in json) return sleep(json.sleep).then(() => '');
  if ('dump' in json) return show(at(await dove.state(), json.dump), 4000);
  if ('until' in json) {
    const regex = new RegExp(json.matches);
    const started = Date.now();
    for (;;) {
      const value = at(await dove.state(), json.until);
      const text = typeof value === 'string' ? value : JSON.stringify(value) ?? '';
      if (regex.test(text)) return `${show(text, 80)} after ${Date.now() - started} ms`;
      if (Date.now() - started > (json.timeout ?? 20000)) throw new Error(`timed out: ${json.until} is ${show(text)}, want /${json.matches}/`);
      await sleep(200);
    }
  }
  if ('shot' in json || 'probe' in json) {
    const file = 'shot' in json ? path.join(OUT, `${json.shot}.png`) : path.join(ctx.work, `probe-${json.probe}.png`);
    fs.mkdirSync(path.dirname(file), { recursive: true });
    const answer = await dove.screenshot(file);
    return `${answer.width}x${answer.height}${answer.settled === false ? ' (not settled)' : ''} -> ${file}`;
  }
  throw new Error(`unknown step ${JSON.stringify(json)}`);
}

async function run(file, last) {
  const name = path.basename(file, '.jsonl');
  const [first, ...rest] = parse(file);
  const setup = first?.setup ?? {};
  const steps = first?.setup ? rest : [first, ...rest].filter(Boolean);
  const work = path.join(WORK, name);
  const home = path.join(work, 'home');
  fs.mkdirSync(work, { recursive: true });
  const folder = tally({ variant: setup.variant });
  const extra = others().filter((dir) => (setup.open ?? []).includes(path.basename(dir)));
  const open = [folder, ...extra];
  const now = Math.floor(Date.now() / 1000);
  makeHome(home, {
    settings: {
      theme: setup.theme ?? 'Dusk',
      ...(extra.length ? { projects: { open, active: folder, recent: open.map((dir, n) => ({ path: dir, opened: now - n * 3600 })) } } : {}),
      ...(setup.settings ?? {}),
    },
  });
  // Language servers dove installed before (Settings › Language servers),
  // kept beside the profiles: `servers/` is copied into each fresh profile.
  const servers = path.join(WORK, 'servers');
  if (fs.existsSync(servers)) fs.cpSync(servers, path.join(home, 'AppData', 'Local', 'dove', 'servers'), { recursive: true });
  else console.log(`  no ${servers}: dove will offer to install language servers`);
  console.log(`${name}: ${folder}${extra.length ? ` + ${extra.length} more` : ''}`);
  const dove = await launch({ exe, home, folder, ...WINDOW, env: { ...TOOLCHAIN_ENV, ...(setup.env ?? {}) }, log: path.join(work, 'dove.stderr.log') });
  let ok = false;
  try {
    for (const json of steps) {
      const line = await step(json, dove, { work });
      console.log(`  ${show(json, 90)} ${line}`);
    }
    ok = true;
  } catch (error) {
    console.log(`  FAIL ${error.message}`);
    await dove.screenshot(path.join(work, 'failed.png')).catch(() => {});
  } finally {
    if (keep && last) {
      dove.close();
      console.log(`  kept: pid ${dove.pid}, home ${home}`);
    } else {
      await dove.quit(home);
    }
  }
  return ok;
}

let failed = 0;
for (const [n, file] of scripts.entries()) if (!(await run(file, n === scripts.length - 1))) failed++;
process.exit(failed ? 1 : 0);
