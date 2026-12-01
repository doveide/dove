// Browser: a Flock worker clicks through corner-shop on its dev server with
// the `browser` tool while the floating live view shows it: the LIVE
// header, the element each op acts on outlined with its ref tag, the
// pointer and ripple where it clicks, the caption with "step n of m" for
// calls made together and the value read after them, ending on the page's
// success state ("20% off", the new total).
import { call } from '../lib/model.mjs';
import { discountShop } from './flow.mjs';

// Tests runs as `tester`, the definition with a browser (see flow.mjs).
export { agents } from './flow.mjs';

export const name = 'browser';
export const about = 'A Flock worker tries a discount code on the shop page, shown live in the floating browser view';

export const project = discountShop;
// A larger live view than the default 540 x 436, top right over the panes.
export const settings = { browser_view: { right: 16, top: 16, width: 700, height: 560 } };
// REEL_REDUCED=1: dove with motion reduced (DOVE_REDUCE_MOTION, honoured under
// automation only: the ripple shows at once); for checking, recorded with
// --out elsewhere.
export const env = process.env.REEL_REDUCED === '1' ? { DOVE_REDUCE_MOTION: '1' } : {};

const PROMPT = 'Try SPRING20 at checkout in the browser';
const URL = 'http://localhost:5173';

const browser = (args) => call('browser', args);

let doneChecking;
const checked = new Promise((resolve) => (doneChecking = resolve));

// The worker's turns: what it calls and how long it "thinks" first.
const TESTS = [
  { delay: 600, tool: call('service', { op: 'start', name: 'shop', command: 'node server/index.js', ready_log: 'listening' }) },
  { delay: 500, tool: browser({ op: 'open', url: URL }) },
  { delay: 700, tool: browser({ op: 'snapshot' }) },
  {
    // Made together: the caption counts them, "step n of 4".
    delay: 900,
    tools: [
      browser({ op: 'type', selector: '#code', text: 'SPRING20' }),
      browser({ op: 'click', selector: '#apply' }),
      browser({ op: 'wait', text: '20% off' }),
      browser({ op: 'eval', selector: '#total', js: 'el => el.textContent' }),
    ],
  },
  { delay: 4500, tool: call('yield', { result: 'SPRING20 takes $104.00 to $83.20 in the browser' }) },
];

export async function reply({ agent, steps, messages }) {
  if (agent === 'Tests') {
    if (steps >= TESTS.length - 1) setTimeout(doneChecking, 3200);
    return TESTS[Math.min(steps, TESTS.length - 1)];
  }
  if (steps === 0) {
    return {
      delay: 800,
      tool: call('task', {
        context: 'corner-shop: `node server/index.js` serves the page on :5173; the code field is #code, Apply is #apply.',
        tasks: [{ name: 'Tests', agent: 'tester', role: 'worker', task: 'Start the dev server and try SPRING20 at checkout in the browser.' }],
      }),
    };
  }
  const heard = messages.some((message) => JSON.stringify(message.content ?? '').includes('takes $104.00 to $83.20'));
  if (!heard) return { delay: 300, chunk: 30, text: 'Tests is on it.' };
  return { delay: 300, chunk: 30, text: 'SPRING20 works at checkout: $104.00 becomes $83.20.' };
}

export async function prepare(dove, ctx) {
  ctx.agent = await dove.newAgent();
  await ctx.sleep(1500);
}

export async function play(dove, ctx) {
  await ctx.sleep(300);
  ctx.mark('ask');
  for (let at = 0; at < PROMPT.length; at += 2) {
    await dove.type(PROMPT.slice(at, at + 2));
    await ctx.sleep(20);
  }
  await ctx.sleep(250);
  await dove.key('enter');
  // The Flock chat over the whole window, the live view floating over it.
  await ctx.sleep(500);
  await dove.key('shift-escape');
  await Promise.race([checked, ctx.sleep(40000)]);
  await ctx.probe('browser-end');
  ctx.mark('end');
  await ctx.sleep(300);
}

export const clip = (marks) => ({ from: marks.ask - 200, length: marks.end - marks.ask + 200, poster: (marks.end - marks.ask) * 0.92 });
export const fade = 500;
export const maxSeconds = 60;
