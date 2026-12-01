// Computer: a Flock worker drives a small native window with the `computer`
// tool. The heads-up with its countdown, then while it drives: the window's
// clay outline with Flock's cursor and the worker's name, the bar with
// Stop, the step list ticking. The bundled `worker` definition has no
// `computer`, so the profile adds an `operator` definition that has it (as
// a user would) and the lead hands the job to one. Everything happens off
// the monitors: the test window (testwin.ps1) and dove's driving windows on
// a screen of their own (DOVE_AUTOMATION_SCREEN); the clip lays them over a
// wallpaper where they were. The worker only presses controls through UI
// Automation (a checkbox's Toggle, a button's Invoke), so no real input is
// sent and the test window never takes the focus.
import { spawn } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import readline from 'node:readline';
import { REEL, WORK } from '../lib/dove.mjs';
import { compose as layOver } from '../lib/compose.mjs';
import { call } from '../lib/model.mjs';
import { git, write } from '../lib/project.mjs';

export const name = 'computer';
export const about = 'A Flock worker turns on discount codes in a native settings window, with the heads-up, outline, cursor, Stop bar and steps';

/** The screen the driving windows go on, physical px: off every monitor, beside the parked dove (lib/dove.mjs parks it at 200, 30000). */
const SCREEN = { x: 4400, y: 30000, width: 3600, height: 2250 };
// REEL_REDUCED=1: motion reduced (the cursor jumps, no ripple), for checking.
export const env = {
  DOVE_AUTOMATION_SCREEN: `${SCREEN.x},${SCREEN.y},${SCREEN.width},${SCREEN.height}`,
  ...(process.env.REEL_REDUCED === '1' ? { DOVE_REDUCE_MOTION: '1' } : {}),
};
export const others = true;
export const agents = {
  operator: [
    '---',
    'name: operator',
    'description: "Operates the desktop apps the project ships with: reads and drives their windows."',
    'role: worker',
    'tools: [read, search, files, computer]',
    '---',
    'You do one job in a native window, the one your assignment describes, and report what you did.',
    '',
  ].join('\n'),
};

export function project(dir) {
  const folder = path.join(dir, 'corner-shop');
  write(folder, { 'README.md': '# Corner Shop\n\nThe till app\'s settings live in the Corner Shop till window.\n' });
  git(folder);
  return folder;
}

const PROMPT = 'Turn on discount codes in the till';
const PLAN = ['Tick Accept discount codes', 'Tick Email a receipt', 'Save'];
// The worker's task, as the heads-up and the step list quote it (the
// scripted model knows the window's id itself).
const TASK = 'Turn on discount codes and email receipts in the till, then save';

let target = 0;
let doneDriving;
const drove = new Promise((resolve) => (doneDriving = resolve));

// `computer` is an on-demand tool: the worker runs it through `tool`, which
// the transcript, the heads-up and the step list show as `computer` itself.
const click = (element, role, plan) => call('tool', { name: 'computer', args: { op: 'click', window: target, element, role, plan } });

export async function reply({ asked, steps }) {
  if (asked.includes(TASK)) {
    const script = [
      { delay: 700, tool: click('Accept discount codes', 'CheckBox', PLAN) },
      { delay: 1100, tool: click('Email a receipt', 'CheckBox', PLAN.slice(1)) },
      { delay: 1100, tool: click('Save', 'Button', PLAN.slice(2)) },
      { delay: 700, tool: call('yield', { result: 'Till: discount codes are on, receipts by email, saved.' }) },
    ];
    if (steps >= 3) setTimeout(doneDriving, 1000);
    return script[Math.min(steps, script.length - 1)];
  }
  if (steps === 0) {
    return {
      delay: 700,
      tool: call('task', {
        context: 'The till app is the native window "Corner Shop till".',
        tasks: [{ name: 'Till', agent: 'operator', task: TASK }],
      }),
    };
  }
  return { delay: 300, chunk: 30, text: 'Done: the till accepts discount codes and emails receipts, and the settings are saved.' };
}

let window = null;
const shots = (work) => path.join(work, 'target');

export async function prepare(dove, ctx) {
  ctx.agent = await dove.newAgent();
  const scale = ctx.window.scale;
  // Left of the middle, below the bar; the heads-up and steps go bottom right.
  const at = [SCREEN.x + Math.round(330 * scale), SCREEN.y + Math.round(230 * scale)];
  // Windows PowerShell under the app's name: the heads-up and the step list
  // name the window's process.
  const host = path.join(WORK, 'bin', 'CornerShop.exe');
  fs.mkdirSync(path.dirname(host), { recursive: true });
  fs.copyFileSync(path.join(process.env.SystemRoot ?? 'C:\\Windows', 'System32', 'WindowsPowerShell', 'v1.0', 'powershell.exe'), host);
  window = spawn(host, ['-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', path.join(REEL, 'testwin.ps1'), ...at.map(String), String(scale), shots(ctx.work)], {
    windowsHide: true,
    stdio: ['ignore', 'pipe', 'pipe'],
  });
  window.stderr.on('data', (data) => ctx.log(`testwin: ${String(data).trim()}`));
  const line = await new Promise((resolve, reject) => {
    readline.createInterface({ input: window.stdout }).once('line', resolve);
    window.once('exit', (code) => reject(new Error(`the test window exited (${code})`)));
    setTimeout(() => reject(new Error('the test window gave no handle in 30 s')), 30000);
  });
  target = Number(line.trim());
  await ctx.sleep(800);
}

export async function play(dove, ctx) {
  await ctx.sleep(300);
  ctx.mark('ask');
  for (let at = 0; at < PROMPT.length; at += 2) {
    await dove.type(PROMPT.slice(at, at + 2));
    await ctx.sleep(20);
  }
  await dove.key('enter');
  await Promise.race([drove, ctx.sleep(40000)]);
  // The bar and outline stay 4 s after the last op.
  await ctx.sleep(5000);
}

export async function cleanup(ctx) {
  if (!window) return;
  fs.mkdirSync(shots(ctx.work), { recursive: true });
  fs.writeFileSync(path.join(shots(ctx.work), 'stop'), '');
  await Promise.race([new Promise((resolve) => window.once('exit', resolve)), ctx.sleep(8000)]);
  if (window.exitCode === null) window.kill();
  window = null;
}

/** The test window under dove's driving windows (the outline right over it, the cards above), on a wallpaper. */
export async function compose({ dir, index, summary }, ctx) {
  const started = summary.started_unix_ms;
  const shot = JSON.parse(fs.readFileSync(path.join(shots(ctx.work), 'frames.json'), 'utf8'));
  const testWindow = { dir: shots(ctx.work), frames: shot.frames.map((frame) => ({ ...frame, t: frame.t - started })) };
  const rank = (title) => (/outline/.test(title) ? 0 : /wants to use/.test(title) ? 1 : /steps/.test(title) ? 2 : 3);
  const driving = index.others
    .filter((other) => other.frames.length)
    .sort((a, b) => rank(a.title) - rank(b.title))
    .map((other) => ({ dir: path.join(dir, other.dir), frames: other.frames }));
  ctx.log(`computer: other windows ${index.others.map((other) => `"${other.title}" ${other.frames.length}`).join(', ')}; test window ${shot.frames.length} frames`);
  if (!driving.length) throw new Error('no driving window presented a frame');
  const first = Math.min(...driving.map((layer) => layer.frames[0].t));
  const last = Math.max(...driving.map((layer) => layer.frames.at(-1).t));
  const out = path.join(ctx.work, 'composed');
  const from = Math.max(0, first - 900);
  const to = last + 600;
  const made = layOver({ layers: [testWindow, ...driving], screen: SCREEN, from, to, out });
  ctx.log(`computer: composed ${made.frames} frames, ${made.written} distinct`);
  return { dir: out, scale: ctx.window.scale, marks: { start: from, end: to } };
}

export const clip = (marks) => ({ from: marks.start, length: marks.end - marks.start, poster: (marks.end - marks.start) * 0.55 });
export const fade = 500;
export const maxSeconds = 60;
