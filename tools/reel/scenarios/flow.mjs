// Flow: one operation start to finish, the hero's five steps from one
// continuous run (state carries over):
//   1 ask     the prompt; the lead splits it; the Flock card hands out three workers
//   2 build   the orchestration view: the workers coding side by side, messages between them
//   3 test    the dev server ready, the page clicked through in the browser, tests green
//   4 review  Changes: the whole diff, a hunk kept, a comment sent back, the fix
//   5 ship    the done line, a commit from the Git panel, the summary
// Each step is its own clip and poster; `flow` is the whole film.
import path from 'node:path';
import { call } from '../lib/model.mjs';
import { git, write } from '../lib/project.mjs';

export const name = 'flow';
export const about = 'Discount codes for a small web shop, asked, built, tested, reviewed and shipped by a Flock';

const SERVER = `import http from 'node:http';
import fs from 'node:fs';
import path from 'node:path';
import { cartTotal } from './cart.js';

const web = path.join(import.meta.dirname, '..', 'web');
const cart = [
  { name: 'Ceramic mug', price: 18 },
  { name: 'Pour-over kettle', price: 64 },
  { name: 'Single-origin beans', price: 22 },
];

const server = http.createServer((req, res) => {
  if (req.url === '/favicon.ico') return res.writeHead(204).end();
  if (req.url === '/api/cart') {
    res.setHeader('content-type', 'application/json');
    return res.end(JSON.stringify({ items: cart, total: cartTotal(cart) }));
  }
  const { pathname } = new URL(req.url, 'http://localhost');
  const file = path.join(web, pathname === '/' ? 'index.html' : pathname);
  const type = { '.html': 'text/html', '.js': 'text/javascript', '.css': 'text/css' }[path.extname(file)];
  fs.readFile(file, (error, body) => (error ? res.writeHead(404).end() : res.writeHead(200, { 'content-type': type ?? 'application/octet-stream' }).end(body)));
});

const port = Number(process.env.PORT ?? 5173);
server.listen(port, () => console.log(\`corner-shop listening on http://localhost:\${port}\`));
`;

const SERVER_NEW = SERVER.replace(
  "import { cartTotal } from './cart.js';",
  "import { cartTotal } from './cart.js';\nimport { applyCode } from './discount.js';",
).replace(
  "  const { pathname }",
  `  if (req.url.startsWith('/api/discount?code=')) {
    const code = decodeURIComponent(req.url.split('=')[1]);
    res.setHeader('content-type', 'application/json');
    return res.end(JSON.stringify(applyCode(cartTotal(cart), code)));
  }
  const { pathname }`,
);

const DISCOUNT = `// Discount codes: percent off the cart's total.
const CODES = new Map([
  ['SPRING20', 20],
  ['WELCOME10', 10],
]);

export function applyCode(total, code) {
  const percent = CODES.get(code.trim().toUpperCase());
  if (!percent) return { ok: false, total, error: 'Unknown code' };
  const off = Math.round(total * percent) / 100;
  return { ok: true, percent, total: total - off };
}
`;

const CART = `export function cartTotal(items) {
  return items.reduce((sum, item) => sum + item.price, 0);
}
`;

const INDEX = `<!doctype html>
<html>
<head><title>Corner Shop</title><link rel="stylesheet" href="style.css"></head>
<body>
  <h1>Corner Shop</h1>
  <ul id="items"></ul>
  <p class="total">Total <b id="total"></b></p>
  <button id="checkout">Checkout</button>
  <script type="module" src="app.js"></script>
</body>
</html>
`;

const INDEX_NEW = INDEX.replace(
  '  <button id="checkout">',
  '  <form id="discount">\n    <input id="code" placeholder="Discount code">\n    <button id="apply">Apply</button>\n    <span id="message"></span>\n  </form>\n  <button id="checkout">',
);

const APP = `const cart = await (await fetch('/api/cart')).json();
document.querySelector('#items').innerHTML = cart.items.map((item) => \`<li>\${item.name} <span>$\${item.price}</span></li>\`).join('');
document.querySelector('#total').textContent = \`$\${cart.total}\`;
`;

const APP_NEW = `${APP}
document.querySelector('#discount').addEventListener('submit', async (event) => {
  event.preventDefault();
  const code = document.querySelector('#code').value;
  const result = await (await fetch(\`/api/discount?code=\${encodeURIComponent(code)}\`)).json();
  document.querySelector('#message').textContent = result.ok ? \`\${result.percent}% off\` : result.error;
  if (result.ok) document.querySelector('#total').textContent = \`$\${result.total.toFixed(2)}\`;
});
`;

const TESTS = `import test from 'node:test';
import assert from 'node:assert/strict';
import { cartTotal } from '../server/cart.js';

test('totals the cart', () => {
  assert.equal(cartTotal([{ price: 18 }, { price: 22 }]), 40);
});
`;

const DISCOUNT_TESTS = `import test from 'node:test';
import assert from 'node:assert/strict';
import { applyCode } from '../server/discount.js';

test('SPRING20 takes 20% off', () => {
  assert.deepEqual(applyCode(104, 'SPRING20'), { ok: true, percent: 20, total: 83.2 });
});

test('codes ignore case and spaces', () => {
  assert.equal(applyCode(100, ' welcome10 ').total, 90);
});

test('an unknown code changes nothing', () => {
  assert.deepEqual(applyCode(100, 'NOPE'), { ok: false, total: 100, error: 'Unknown code' });
});
`;

// Large type: the page reads in the browser's live view (a 1280 px page in a few hundred px).
const STYLE = `body { font: 28px/1.5 system-ui; max-width: 36em; margin: 2rem auto; color: #1f2328; }
h1 { font-size: 1.6em; margin: 0 0 .4em; }
.total { font-size: 1.2em; }
input, button { font: inherit; padding: .1em .5em; }
#message { margin-left: .5em; color: #1a7f37; font-weight: 600; }
#checkout { margin-top: .9em; }
`;

function shop(dir, files) {
  const folder = path.join(dir, 'corner-shop');
  write(folder, {
    'package.json': JSON.stringify({ name: 'corner-shop', type: 'module', scripts: { start: 'node server/index.js', test: 'node --test tests/' } }, null, 2) + '\n',
    'README.md': '# Corner Shop\n\nA small web shop: `server/` answers under `/api`, `web/` is the page.\n\n    npm start\n    npm test\n',
    'server/cart.js': CART,
    'web/style.css': STYLE,
    'tests/cart.test.js': TESTS,
    ...files,
  });
  git(folder);
  return folder;
}

export function project(dir) {
  return shop(dir, { 'server/index.js': SERVER, 'web/index.html': INDEX, 'web/app.js': APP });
}

/** corner-shop with discount codes in (what the flow's workers build). */
export function discountShop(dir) {
  return shop(dir, {
    'server/index.js': SERVER_NEW,
    'server/discount.js': DISCOUNT,
    'web/index.html': INDEX_NEW,
    'web/app.js': APP_NEW,
    'tests/discount.test.js': DISCOUNT_TESTS,
  });
}

/**
 * The Tests worker's definition: the bundled `worker` has no browser (its
 * tools leave `browser` out), so the part that clicks through the page goes
 * to `tester`, as a project would set it up.
 */
export const agents = {
  tester: `---
name: tester
description: "Tests a change: writes its tests, runs the app and goes through the change in a browser like a user would."
role: worker
tools: [read, write, edit, bash, search, files, build, service, browser]
---
You test one change: write the tests that cover it and run them, start the app and go through the change in the browser like a user would. Hand in what passed and what broke.
`,
};

const PROMPT = 'Add discount codes to checkout';

const step = (delay, name, args, after) => ({ delay, tool: call(name, args), after });

// Gates the play opens as it goes, so the workers do each thing while the
// view that shows it is up.
const gates = {};
const gate = (name) => (gates[name] ??= (() => {
  let open;
  const promise = new Promise((resolve) => (open = resolve));
  return { promise, open };
})());
export const open = (name) => gate(name).open();

// Each worker's turns, in order: what it calls and how long it "thinks" first.
// The lead tells them apart by their Flock names (`agent`); `HANDED_IN` is
// how each one's result reads, so the lead knows who is done.
const WORKERS = {
  Server: [
    step(500, 'read', { paths: [{ path: 'server/cart.js' }, { path: 'server/index.js' }] }),
    step(350, 'write', { path: 'server/discount.js', content: DISCOUNT }, 'build'),
    step(900, 'write', { path: 'server/index.js', content: SERVER_NEW }),
    step(600, 'message', { to: 'Web', body: 'GET /api/discount?code=SPRING20 answers { ok, percent, total }' }),
    step(900, 'yield', { result: '/api/discount applies SPRING20 and WELCOME10' }),
  ],
  Web: [
    step(600, 'read', { paths: [{ path: 'web/index.html' }, { path: 'web/app.js' }] }),
    step(350, 'write', { path: 'web/index.html', content: INDEX_NEW }, 'web'),
    step(1500, 'write', { path: 'web/app.js', content: APP_NEW }),
    step(600, 'message', { to: 'Tests', body: 'The form is #discount: #code, #apply, the result in #message' }),
    step(900, 'yield', { result: 'Checkout has a discount code field' }),
  ],
  Tests: [
    step(700, 'read', { path: 'tests/cart.test.js' }),
    step(1400, 'write', { path: 'tests/discount.test.js', content: DISCOUNT_TESTS }, 'web'),
    step(600, 'service', { op: 'start', name: 'shop', command: 'node server/index.js', ready_log: 'listening' }, 'test'),
    step(400, 'browser', { op: 'open', url: 'http://localhost:5173' }),
    step(400, 'browser', { op: 'type', selector: '#code', text: 'SPRING20' }),
    step(300, 'browser', { op: 'click', selector: '#apply' }),
    step(300, 'browser', { op: 'screenshot' }),
    step(400, 'build', { op: 'test' }),
    step(500, 'yield', { result: '4 tests pass; SPRING20 takes $104 to $83.20 in the browser' }),
  ],
};
const HANDED_IN = { Server: '/api/discount applies', Web: 'Checkout has a discount', Tests: '4 tests pass' };

const said = ({ content }) => (Array.isArray(content) ? content.map((part) => part.text ?? '').join('') : String(content ?? ''));
const flat = (messages) => messages.map((message) => said(message) + JSON.stringify(message.tool_calls ?? '')).join('\n');

let doneWorkers;
const workersDone = new Promise((resolve) => (doneWorkers = resolve));
let doneReview;
const reviewDone = new Promise((resolve) => (doneReview = resolve));
let doneSummary;
const summaryDone = new Promise((resolve) => (doneSummary = resolve));

export async function reply({ agent, steps, messages }) {
  const worker = WORKERS[agent] ? agent : null;
  const lastUser = [...messages].reverse().find((message) => message.role === 'user');
  const lastUserText = lastUser ? said(lastUser) : '';
  const since = messages.length - 1 - messages.lastIndexOf(lastUser);
  // A review comment from Changes reaches a finished worker through the
  // lead, which revives it (`task` with `resume`, see panes/review/link.rs);
  // the worker fixes the line and answers the thread by its id.
  if (!worker && /\[t1\] Done/.test(lastUserText)) {
    return { delay: 300, chunk: 30, text: 'Server capped every code at 50% off. The change is ready to commit.' };
  }
  if (/\[t1\]/.test(lastUserText)) {
    if (!worker) {
      if (since > 0) return { delay: 200, text: 'Server is on it.' };
      return step(300, 'task', { context: 'A review comment on your change.', tasks: [{ name: 'Server', resume: 'Server', task: lastUserText }] });
    }
    if (since === 0) {
      return step(700, 'write', { path: 'server/discount.js', content: DISCOUNT.replace('const off = Math.round(total * percent) / 100;', 'const off = Math.round(total * Math.min(percent, 50)) / 100;') });
    }
    // The answer goes in the result: the thread reads it from there.
    setTimeout(doneReview, 1500);
    return step(300, 'yield', { result: '[t1] Done: a code never takes more than 50% off.' });
  }
  if (worker) {
    const script = WORKERS[worker];
    const next = script[Math.min(steps, script.length - 1)];
    if (next.after) await gate(next.after).promise;
    return next;
  }
  const seen = flat(messages);
  if (/Summarize|summary/i.test(lastUserText)) {
    const text = 'Shipped: discount codes at checkout. Server applies `SPRING20` and `WELCOME10` at `/api/discount`, the page has the code field, 4 tests pass.';
    setTimeout(doneSummary, 300 + 30 * text.split(' ').length);
    return { delay: 300, chunk: 30, text };
  }
  if (steps === 0) {
    return step(900, 'task', {
      context: 'corner-shop: server/ (Node http, /api), web/ (the page), tests/ (node --test).',
      tasks: [
        { name: 'Server', role: 'worker', task: 'Apply discount codes at /api/discount.' },
        { name: 'Web', role: 'worker', task: 'Add a discount code field to checkout.' },
        { name: 'Tests', agent: 'tester', role: 'worker', task: 'Test the codes, in node --test and in the browser.' },
      ],
    });
  }
  const finished = Object.keys(HANDED_IN).filter((name) => seen.includes(HANDED_IN[name]));
  if (finished.length === 3) {
    setTimeout(doneWorkers, 600);
    return { delay: 300, chunk: 30, text: 'All three are done: the codes work end to end. Review the change in Changes.' };
  }
  if (finished.length === 0) return { delay: 200, text: 'Server, Web and Tests are on it.' };
  const waiting = Object.keys(HANDED_IN).filter((name) => !finished.includes(name));
  return { delay: 200, text: `${finished.join(' and ')} done; waiting on ${waiting.join(' and ')}.` };
}

export async function prepare(dove, ctx) {
  ctx.agent = await dove.newAgent();
  await ctx.sleep(1500);
}

// Window positions (logical px, the 1440×900 window of lib/run.mjs) of what
// the play clicks, read off screenshots of this layout.
const AT = {
  serverRow: [355, 281], // the Flock card's first worker row
  secondTab: [198, 103], // the watch view's second agent tab (running agents come first)
  flockTab: [460, 65], // the centre pane's Flock tab, unzoomed, while the run goes
  reviewAll: [342, 353], // the Changes card's Review all, after the run
  // The ship step's layout (unzoomed after the review: Files | Flock, watch, Changes | Git):
  shipFlockTab: [331, 65], // the centre block's Flock tab
  changesHeader: [1086, 136], // the Git panel's Changes header (hovering it shows Stage all)
  stageAll: [1394, 136], // its Stage all
  commitMessage: [1119, 327], // the Git panel's message field
};
const click = (dove, [x, y]) => dove.click(x, y);

export async function play(dove, ctx) {
  // 1 Ask: the prompt, the lead splits it, three workers start on the card.
  await ctx.sleep(300);
  ctx.mark('ask');
  for (let at = 0; at < PROMPT.length; at += 2) {
    await dove.type(PROMPT.slice(at, at + 2));
    await ctx.sleep(20);
  }
  await ctx.sleep(250);
  await dove.key('enter');
  await ctx.sleep(4200);
  // 2 Build: the watch view on Server, zoomed; then Web.
  ctx.mark('build');
  await click(dove, AT.serverRow);
  // Server's first write lands as the view zooms.
  open('build');
  await ctx.sleep(500);
  await dove.key('shift-escape');
  await ctx.sleep(4000);
  open('web');
  await click(dove, AT.secondTab);
  await ctx.sleep(4500);
  // 3 Test: Tests starts the dev server, clicks through the page, runs the tests.
  ctx.mark('test');
  await click(dove, AT.secondTab);
  await ctx.sleep(300);
  open('test');
  await ctx.sleep(2500);
  await ctx.probe('test-mid');
  await Promise.race([workersDone, ctx.sleep(30000)]);
  await ctx.sleep(1500);
  await ctx.probe('test-end');
  // 4 Review: Changes from the card, a hunk kept, a comment sent, the fix.
  ctx.mark('review');
  await dove.key('shift-escape');
  await ctx.sleep(300);
  await click(dove, AT.flockTab);
  await ctx.sleep(700);
  await click(dove, AT.reviewAll);
  await ctx.sleep(900);
  await dove.key('shift-escape');
  await ctx.sleep(900);
  await ctx.probe('review-changes');
  await dove.key('j');
  await ctx.sleep(500);
  await dove.key('y');
  await ctx.sleep(900);
  await dove.key('j');
  await ctx.sleep(500);
  await dove.key('c');
  await ctx.sleep(300);
  for (const word of 'Cap it: no code should take more than half off.'.split(/(?<= )/)) {
    await dove.type(word);
    await ctx.sleep(25);
  }
  await ctx.sleep(400);
  await dove.key('ctrl-enter');
  await Promise.race([reviewDone, ctx.sleep(20000)]);
  await ctx.sleep(1500);
  // 5 Ship: back to the Flock block's done line, a commit from the Git panel.
  ctx.mark('ship');
  await ctx.probe('review-end');
  await dove.key('shift-escape');
  await ctx.sleep(300);
  await click(dove, AT.shipFlockTab);
  await ctx.sleep(1400);
  await ctx.probe('ship-1-flock');
  await dove.move(...AT.changesHeader);
  await ctx.sleep(400);
  await click(dove, AT.stageAll);
  await ctx.sleep(700);
  await ctx.probe('ship-2-staged');
  await click(dove, AT.commitMessage);
  for (const word of 'Discount codes at checkout'.split(/(?<= )/)) {
    await dove.type(word);
    await ctx.sleep(40);
  }
  await ctx.sleep(400);
  await dove.key('ctrl-enter');
  await ctx.sleep(2500);
  await ctx.probe('ship-4-committed');
  ctx.mark('end');
  await ctx.sleep(500);
}

/** The five steps, each its own clip, and the whole film. */
export const clip = (marks) => {
  const steps = ['ask', 'build', 'test', 'review', 'ship'];
  const ends = [...steps.slice(1), 'end'];
  return [
    ...steps.map((step, n) => ({
      name: `flow-${n + 1}-${step}`,
      from: marks[step] - (n === 0 ? 200 : 0),
      length: marks[ends[n]] - marks[step],
      poster: (marks[ends[n]] - marks[step]) * 0.7,
      crops: {},
    })),
    { name: 'flow', from: marks.ask - 200, length: marks.end - marks.ask + 200, poster: marks.review - marks.ask, crops: {}, maxBytes: 12 << 20 },
  ];
};
export const fade = 400;
export { workersDone, reviewDone, summaryDone };
export const maxSeconds = 120;
