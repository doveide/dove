// Dock: the desktop dock while a Flock team works. The lead hands the job
// to Server, Web and Tests; the dock on the desktop shows each with a
// progress ring and "N working · $cost"; the pointer rests on it and it
// opens into every agent's progress and the Steer field; then it closes
// and the done toast comes. The dock shows always (`desktop_dock.show`) and
// lives on a screen of its own off the monitors (DOVE_AUTOMATION_SCREEN), so
// nothing appears on the real desktop; the clip lays its frames over a
// wallpaper and crops the corner it sits in.
import fs from 'node:fs';
import path from 'node:path';
import { compose as layOver } from '../lib/compose.mjs';
import { call } from '../lib/model.mjs';
import { git, write } from '../lib/project.mjs';

export const name = 'dock';
export const about = 'The desktop dock while Flock works: progress rings, the expanded view on hover, the done toast';

/** The screen the dock goes on, physical px: off every monitor, beside the parked dove (lib/dove.mjs parks it at 200, 30000). */
const SCREEN = { x: 4400, y: 30000, width: 3600, height: 2250 };
export const env = { DOVE_AUTOMATION_SCREEN: `${SCREEN.x},${SCREEN.y},${SCREEN.width},${SCREEN.height}` };
export const others = true;
export const settings = { desktop_dock: { show: 'Always' } };
// Bundled models (answered by the scripted model) so the dock shows real prices.
export const catalog = { anthropic: ['claude-opus-5-5', 'claude-sonnet-5-5'] };
export const config = { roles: { lead: 'anthropic/claude-opus-5-5', worker: 'anthropic/claude-sonnet-5-5', runner: 'anthropic/claude-sonnet-5-5', reviewer: 'anthropic/claude-sonnet-5-5' } };

export function project(dir) {
  const folder = path.join(dir, 'corner-shop');
  write(folder, {
    'README.md': '# Corner Shop\n\nA small web shop: `server/` answers under `/api`, `web/` is the page.\n',
    'server/routes.js': "export const routes = { '/api/cart': cart };\n",
    'web/checkout.js': 'export function checkout(cart) {\n  return total(cart);\n}\n',
    'tests/cart.test.js': "import test from 'node:test';\n",
  });
  git(folder);
  return folder;
}

const PROMPT = 'Add discount codes to checkout';

let finish;
/** Resolves once the lead's last message has streamed. */
const finished = new Promise((resolve) => (finish = resolve));

const step = (delay, name, args) => ({ delay, tool: call(name, args) });
// Long enough turns that the team is still at work while the dock is open.
const WORKERS = {
  Server: [
    step(900, 'read', { path: 'server/routes.js' }),
    step(1400, 'search', { query: 'cart', paths: ['server'] }),
    step(1600, 'write', { path: 'server/discount.js', content: "export const CODES = { SPRING20: 20 };\n" }),
    step(1500, 'read', { path: 'server/discount.js' }),
    step(1200, 'yield', { result: '/api/discount checks the code' }),
  ],
  Web: [
    step(1100, 'read', { path: 'web/checkout.js' }),
    step(1700, 'write', { path: 'web/code.js', content: "export const field = '<input id=\"code\">';\n" }),
    step(1600, 'read', { path: 'web/code.js' }),
    step(1500, 'yield', { result: 'Checkout has a discount code field' }),
  ],
  Tests: [
    step(1300, 'read', { path: 'tests/cart.test.js' }),
    step(1800, 'write', { path: 'tests/discount.test.js', content: "import test from 'node:test';\ntest('SPRING20', () => {});\n" }),
    step(2000, 'read', { path: 'tests/discount.test.js' }),
    step(1400, 'yield', { result: 'Four discount tests pass' }),
  ],
};

const flat = (messages) => messages.map((message) => (typeof message.content === 'string' ? message.content : JSON.stringify(message.content ?? '')) + JSON.stringify(message.tool_calls ?? '')).join('\n');

export function reply({ agent, steps, messages }) {
  if (WORKERS[agent]) {
    const script = WORKERS[agent];
    return script[Math.min(steps, script.length - 1)];
  }
  const seen = flat(messages);
  if (steps === 0) {
    return step(500, 'task', {
      context: 'Corner Shop: server/ (/api), web/ (the page), tests/.',
      tasks: [
        { name: 'Server', role: 'worker', task: 'Check discount codes at /api/discount.' },
        { name: 'Web', role: 'worker', task: 'Add a discount code field to checkout.' },
        { name: 'Tests', role: 'worker', task: 'Test the discount codes.' },
      ],
    });
  }
  if (seen.includes('/api/discount checks') && seen.includes('discount code field') && seen.includes('discount tests pass')) {
    const text = 'Done: checkout takes discount codes, checked by `/api/discount`, and four tests pass.';
    setTimeout(finish, 250 + 35 * text.split(' ').length);
    return { delay: 250, chunk: 35, text };
  }
  return { delay: 150, text: 'Server, Web and Tests are on it.' };
}

/** The Flock agent block, before recording. */
export async function prepare(dove, ctx) {
  ctx.agent = await dove.newAgent();
  await ctx.sleep(1500);
}

/** The dock window's state (its bounds, logical px). */
const dockState = (dove) => dove.send({ cmd: 'state', window: 'dock' });

export async function play(dove, ctx) {
  await ctx.sleep(300);
  for (let at = 0; at < PROMPT.length; at += 3) {
    await dove.type(PROMPT.slice(at, at + 3));
    await ctx.sleep(15);
  }
  await dove.key('enter');
  ctx.mark('sent');
  // The team at work: rings filling on the bar.
  await ctx.sleep(3200);
  const dock = await dockState(dove);
  ctx.log(`dock: ${JSON.stringify(dock.window ?? dock).slice(0, 300)}`);
  await ctx.probe('dock-bar');
  const { width, height } = dock.window;
  // The bar sits at the bottom of the dock's window (it opens upwards); rest on its middle.
  ctx.mark('hover');
  await dove.send({ cmd: 'move', window: 'dock', x: width / 2, y: height - 22 });
  await ctx.sleep(4200);
  await ctx.probe('dock-open');
  // Off it again: it closes.
  await dove.send({ cmd: 'move', window: 'dock', x: 4, y: 4 });
  ctx.mark('left');
  await Promise.race([finished, ctx.sleep(25000)]);
  ctx.mark('done');
  // The done toast.
  await ctx.sleep(4500);
  ctx.mark('end');
}

/** The dock's frames on a wallpaper, where it was on its screen. */
export async function compose({ dir, index, summary, marks }, ctx) {
  ctx.log(`dock: other windows ${index.others.map((other) => `"${other.title}" ${other.frames.length}`).join(', ')}`);
  const layers = index.others
    .filter((other) => other.frames.length)
    .map((other) => ({ dir: path.join(dir, other.dir), frames: other.frames }));
  if (!layers.length) throw new Error('the dock presented no frame');
  const out = path.join(ctx.work, 'composed');
  const from = Math.max(0, marks.sent - 600);
  const to = marks.end;
  const made = layOver({ layers, screen: SCREEN, from, to, out, wallpaper: [[22, 24, 28], [44, 50, 60]] });
  ctx.log(`dock: composed ${made.frames} frames, ${made.written} distinct`);
  fs.writeFileSync(path.join(ctx.work, 'composed-span.json'), JSON.stringify({ from, to, summary: summary.samples }));
  return { dir: out, scale: ctx.window.scale, marks: { start: from, stop: to } };
}

export const clip = (marks) => ({ from: marks.start, length: marks.stop - marks.start, poster: marks.hover - marks.start + 1800 });
export const fade = 500;
export const maxSeconds = 60;

/** Around the dock in the desktop's bottom-right corner, where it snaps by default: the bar, its open panel and the toasts (logical px on the 1440 × 900 screen). */
export const crops = { corner: { x: 872, y: 478, width: 560, height: 420 } };
