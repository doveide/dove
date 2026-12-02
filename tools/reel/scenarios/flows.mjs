// Flows: a Flock flow of your own, built in the flow editor, then run.
//   build  the editor on a half-built team (On prompt, Parallel, two swarms
//          that can talk): Wait for all, an agent and Report to you dragged
//          in from the palette and wired, the agent named Synthesizer on
//          Claude Opus 5.5, the flow valid
//   run    that flow live in the Orchestration view: the swarms' leads hand
//          out work, one tells the other something over the can-talk wire,
//          the swarms' progress and spend climb, Wait for all joins them,
//          the Synthesizer runs, the report, done
// One recording, two clips (`flows-build`, `flows-run`).
import fs from 'node:fs';
import path from 'node:path';
import { call } from '../lib/model.mjs';
import { git, write } from '../lib/project.mjs';

export const name = 'flows';
export const about = 'A Flock flow built in the flow editor (nodes dragged in and wired, a model picked), then run live';

// The bundled models the flow picks, answered by the scripted model.
export const catalog = {
  anthropic: ['claude-opus-5-5', 'claude-sonnet-5-5', 'claude-haiku-5-5'],
  openai: ['gpt-6-astra'],
};

export function project(dir) {
  const folder = path.join(dir, 'sdk');
  write(folder, {
    'README.md': '# sdk\n\nThe C++ client for the Atlas API.\n',
    'src/client.h': '#pragma once\n#include <string>\n\nclass Client {\npublic:\n  explicit Client(std::string key);\n  std::string get(const std::string& path);\nprivate:\n  std::string key_;\n};\n',
    'src/client.cpp': '#include "client.h"\n\nClient::Client(std::string key) : key_(std::move(key)) {}\n\nstd::string Client::get(const std::string& path) {\n  return http_get(base_url() + path, {{"x-api-key", key_}});\n}\n',
    'src/auth.h': '#pragma once\n#include <string>\n\n// v1: a static API key on every request.\nstd::string auth_header(const std::string& key);\n',
    'src/auth.cpp': '#include "auth.h"\n\nstd::string auth_header(const std::string& key) {\n  return "x-api-key: " + key;\n}\n',
    'tests/client_test.cpp': '#include "../src/client.h"\n\nTEST(Client, SendsTheKey) {\n  Client client("k");\n  EXPECT_EQ(client.get("/ping"), "pong");\n}\n',
    'docs/auth.md': '# Auth\n\nv1 sends `x-api-key`. v2 uses OAuth tokens that expire.\n',
  });
  git(folder);
  return folder;
}

const PROMPT = 'Add v2 auth to the SDK';
const SUMMARY = 'v2 auth is in: the client gets OAuth tokens and refreshes them 60 s before their 15 min expiry; 3 tests cover it.';

// ---------------------------------------------------------------------------
// The flow: its saved file (under the profile's agent directory) is the
// half-built one; the editor finishes it on camera.

const FLOW_ID = '0193c2e4-7a10-7c3e-9d51-2f6b8a4e1c77';

const agent = (role, model, effort, purpose, { copies = 1, budget = null, tools = [] } = {}) => ({
  role,
  model,
  effort,
  purpose,
  instructions: '',
  tools: { builtin: tools, mcp: {} },
  limits: { copies, budgetPerTask: budget, ownWorktree: false, merge: null },
});
const wire = (id, kind, from, to) => ({ id, kind, from: { node: from[0], port: from[1] }, to: { node: to[0], port: to[1] } });

/** A swarm: its input, a team lead handing work to two agents, its output. */
function swarm(name, p, lead, workers, output) {
  return {
    name,
    graph: {
      nodes: [
        { id: `${p}1`, at: [0, 80], kind: 'swarmInput' },
        { id: `${p}2`, at: [216, 80], kind: 'teamLead', ...lead },
        { id: `${p}3`, at: [472, 0], kind: 'agent', ...workers[0] },
        { id: `${p}4`, at: [472, 160], kind: 'agent', ...workers[1] },
        { id: `${p}5`, at: [712, 80], kind: 'swarmOutput', outputs: [output] },
      ],
      wires: [
        wire('v1', 'handsWorkTo', [`${p}1`, 'task'], [`${p}2`, 'task']),
        wire('v2', 'handsWorkTo', [`${p}2`, 'hands'], [`${p}3`, 'task']),
        wire('v3', 'handsWorkTo', [`${p}2`, 'hands'], [`${p}4`, 'task']),
        wire('v4', 'results', [`${p}3`, 'result'], [`${p}5`, output]),
        wire('v5', 'results', [`${p}4`, 'result'], [`${p}5`, output]),
        wire('v6', 'runsNext', [`${p}2`, 'then'], [`${p}5`, 'done']),
      ],
    },
  };
}

const FLOW = {
  format: 'dove-flow',
  version: 1,
  id: FLOW_ID,
  name: 'Research + build',
  summary: 'Two swarms: researchers feed a build team; a synthesizer merges both.',
  rev: 1,
  limits: { budget: 10.0, maxAgents: 16, maxDepth: 2 },
  talk: 'wired',
  graph: {
    nodes: [
      { id: 'n1', at: [0, 400], kind: 'onPrompt' },
      { id: 'n2', at: [235, 400], kind: 'parallel', lanes: 2 },
      { id: 'n3', at: [455, 210], kind: 'swarm', swarm: 'research' },
      { id: 'n4', at: [455, 590], kind: 'swarm', swarm: 'build' },
    ],
    wires: [
      wire('w1', 'runsNext', ['n1', 'then'], ['n2', 'start']),
      wire('w2', 'handsWorkTo', ['n1', 'task'], ['n2', 'task']),
      wire('w3', 'handsWorkTo', ['n2', 'a'], ['n3', 'task']),
      wire('w4', 'handsWorkTo', ['n2', 'b'], ['n4', 'task']),
      wire('w5', 'canTalk', ['n3', 'talk'], ['n4', 'talk']),
    ],
  },
  swarms: {
    research: swarm(
      'Research swarm',
      's',
      agent('Research lead', 'anthropic/claude-opus-5-5', 'xhigh', 'Leads the research: splits the question, hands it to researchers and docs readers, merges what they find.', { tools: ['web'] }),
      [
        agent('Researcher', 'anthropic/claude-haiku-5-5', null, 'Answers one narrow question about the codebase with paths and line ranges.', { copies: 8, budget: 0.1 }),
        agent('Docs reader', 'anthropic/claude-sonnet-5-5', null, 'Reads external docs and changelogs on the web and reports what matters for the task.', { copies: 4, budget: 0.1, tools: ['web'] }),
      ],
      'findings',
    ),
    build: swarm(
      'Build swarm',
      'b',
      agent('Build lead', 'openai/gpt-6-astra', 'high', 'Leads the build: plans the change, hands it to C++ coders and the tests agent, checks the result.', { tools: ['terminal'] }),
      [
        agent('C++ coder', 'openai/gpt-6-astra', 'medium', 'Implements one slice of the C++ change it is handed.', { copies: 3, budget: 1.0, tools: ['terminal', 'editFiles'] }),
        agent('Tests agent', 'openai/gpt-6-astra', 'medium', 'Writes and runs the tests for the change and reports what fails.', { budget: 1.0, tools: ['terminal', 'editFiles'] }),
      ],
      'result',
    ),
  },
};

// Where the nodes added on camera go (world px), in a row after the swarms,
// apart enough for the run view's state chips (which widen the cards).
const ADD = { waitForAll: [750, 400], agent: [1010, 400], reportToYou: [1265, 400] };
/** A bare card's width at 100 % (flow_editor/geometry.rs NODE_W). */
const CARD_W = 168;
/** The canvas's zoom while building (a step of FlowZoomOut from 100 %). */
const ZOOM = 0.9;

// Window px (the window 1440×900), read off probes (REEL_PROBE=1): the
// inspector of a selected agent, the editor's Done, where the canvas ends,
// and a resting place for the pointer in the run view (no card or button).
const INSPECTOR = { role: [1268, 154], model: [1268, 222], high: [1290, 263], purpose: [1268, 329] };
const DONE = [1238, 23];
const CANVAS_RIGHT = 1100;
const RUN_REST = [1000, 770];

// ---------------------------------------------------------------------------
// The scripted run. The leads start once the run view shows (`go`).

let go;
const started = new Promise((resolve) => (go = resolve));
/** When the research lead's message went out (the run clip's poster). */
let messaged = 0;

const step = (delay, name, args) => ({ delay, tool: call(name, args) });
const text = (content) => (typeof content === 'string' ? content : Array.isArray(content) ? content.map((part) => part.text ?? '').join('') : '');

// Each worker's turns by its name; delays (ms) differ, so they finish apart.
const work = (reads, query, scope, result, [a, b, c]) => [
  step(a, 'read', { path: reads }),
  step(b, 'search', { query, paths: [scope] }),
  step(c, 'yield', { result }),
];
const WORKERS = {
  Res1: work('src/auth.cpp', 'auth_header', 'src', 'auth_header() in src/auth.cpp:3-5 sets the v1 key.', [500, 700, 900]),
  Res2: work('src/client.cpp', 'x-api-key', 'src', 'Client::get sends the key on every call (src/client.cpp:5-7).', [700, 800, 1100]),
  Res3: work('src/client.h', 'Client', 'src', 'Client keeps the key in key_; no token state yet.', [600, 1100, 1000]),
  Res4: work('tests/client_test.cpp', 'TEST', 'tests', 'One test covers the key; none cover expiry.', [900, 900, 1300]),
  Docs1: work('docs/auth.md', 'expire', 'docs', 'v2 tokens expire after 15 min; refresh with the refresh token.', [800, 1200, 1100]),
  Docs2: work('README.md', 'v2', 'docs', 'v2 rate-limits token refreshes to one a minute.', [1000, 1000, 1500]),
  Coder1: work('src/auth.cpp', 'auth_header', 'src', 'src/auth.cpp gets OAuth tokens for v2.', [900, 1300, 1600]),
  Coder2: work('src/client.cpp', 'http_get', 'src', 'Client refreshes the token 60 s before it expires.', [1100, 1200, 1900]),
  Coder3: work('src/auth.h', 'std::string', 'src', 'auth.h declares Token { access, expires_at }.', [800, 1500, 1500]),
  Tests1: work('tests/client_test.cpp', 'TEST', 'tests', '3 tests: a token, a refresh, an expired token.', [1200, 1400, 1700]),
  Synthesizer1: [
    step(700, 'read', { path: 'src/auth.cpp' }),
    step(1300, 'yield', { result: SUMMARY }),
  ],
};

export async function reply({ agent: me = '', steps, messages }) {
  const all = messages.map((message) => text(message.content)).join('\n');
  if (WORKERS[me]) {
    const script = WORKERS[me];
    return script[Math.min(steps, script.length - 1)];
  }
  // The swarms' leads: `Research_lead1` and `Build_lead1` (their roles' names).
  if (me.startsWith('Research_lead')) {
    if (steps === 0) {
      await started;
      // The build lead's name on the bus, from the roster.
      const build = all.split('@').slice(1).map((rest) => rest.match(/^[\w-]+/)?.[0]).find((peer) => peer && /^build/i.test(peer));
      messaged = Date.now() + 500;
      return step(500, 'message', { to: `@${build}`, body: 'v2 tokens expire in 15 min' });
    }
    if (steps === 1) {
      return step(400, 'task', {
        context: 'The SDK: src/ (C++ client), tests/, docs/.',
        blocking: true,
        tasks: [
          { name: 'Res1', agent: 'researcher', task: 'Where does the client authenticate?' },
          { name: 'Res2', agent: 'researcher', task: 'Which calls send the key?' },
          { name: 'Res3', agent: 'researcher', task: 'What auth state does Client keep?' },
          { name: 'Res4', agent: 'researcher', task: 'What do the tests cover?' },
          { name: 'Docs1', agent: 'docs_reader', task: 'How do v2 tokens work?' },
          { name: 'Docs2', agent: 'docs_reader', task: 'What limits does v2 put on refreshes?' },
        ],
      });
    }
    return step(500, 'yield', { result: 'v2 tokens expire in 15 min and refresh at most once a minute; auth lives in src/auth.cpp and Client::get.' });
  }
  if (me.startsWith('Build_lead')) {
    if (steps === 0) {
      await started;
      return step(900, 'task', {
        context: 'The SDK: src/ (C++ client), tests/.',
        blocking: true,
        tasks: [
          { name: 'Coder1', agent: 'cpp_coder', task: 'Get OAuth tokens in src/auth.cpp.' },
          { name: 'Coder2', agent: 'cpp_coder', task: 'Refresh the token in Client before it expires.' },
          { name: 'Coder3', agent: 'cpp_coder', task: 'Declare the token type in src/auth.h.' },
          { name: 'Tests1', agent: 'tests_agent', task: 'Test getting, refreshing and expiring tokens.' },
        ],
      });
    }
    return step(500, 'yield', { result: 'v2 auth built: tokens, a refresh 60 s early, 3 tests pass.' });
  }
  return { delay: 200, text: 'On it.' };
}

/** The chat's title and the run's summary (requests without tools). */
export function plain({ lastText }) {
  if (lastText.startsWith('# ')) return { delay: 300, text: SUMMARY };
  return { delay: 30, text: 'v2 auth for the SDK' };
}

// ---------------------------------------------------------------------------
// The editor, before recording: the half-built flow, the view zoomed so
// there is room for what comes next.

/** The editor's state with its ports' window positions (`ports`), one `state` call. */
async function editor(dove) {
  const { workspace } = await dove.state();
  return { ...workspace.flowEditor, ports: workspace.flowEditorPorts };
}

/** The canvas's window origin, from a card (screen = origin + pan + at·zoom). */
function origin(f) {
  const node = f.nodes[0];
  return [node.screen[0] - f.pan[0] - node.at[0] * f.zoom, node.screen[1] - f.pan[1] - node.at[1] * f.zoom];
}

/** Pan the canvas by `by` window px over `steps` scroll events (a wheel line is 21 px), the pointer under the cards. */
async function pan(dove, ctx, by, steps = 1, every = 0) {
  for (let n = 0; n < steps; n++) {
    await dove.scroll(330, 800, -by[1] / steps / 21, -by[0] / steps / 21);
    if (every) await ctx.sleep(every);
  }
}

export async function prepare(dove, ctx) {
  const flows = path.join(ctx.work, 'home', 'AppData', 'Roaming', 'dove', 'agent', 'flows');
  fs.mkdirSync(flows, { recursive: true });
  fs.writeFileSync(path.join(flows, `${FLOW_ID}.dove-flow`), JSON.stringify(FLOW, null, 2));
  // Every project uses it (Settings › Models & roles: the default flow).
  fs.writeFileSync(path.join(flows, 'index.json'), JSON.stringify({ format: 'dove-flow-index', version: 1, default: FLOW_ID, projects: {} }, null, 2));
  await ctx.sleep(1000);
  await dove.action('dove::EditFlockFlow');
  await dove.until((state) => state.workspace?.flowEditor?.nodes?.length, { what: 'the flow editor' });
  await ctx.sleep(800);
  // Focus the canvas (an empty spot), zoom to 90 %, and put On prompt by
  // the canvas's left edge, the graph in the middle of its height.
  await dove.click(330, 140);
  await dove.action('dove::FlowZoomOut');
  await ctx.sleep(300);
  let f = await editor(dove);
  if (Math.abs(f.zoom - ZOOM) > 0.01) throw new Error(`the canvas is at ${f.zoom}, not ${ZOOM * 100} %`);
  const n1 = f.nodes.find((node) => node.id === 'n1');
  await pan(dove, ctx, [origin(f)[0] + 10 - n1.screen[0], 415 - n1.screen[1]]);
  await ctx.sleep(300);
  f = await editor(dove);
  ctx.log(`  editor at ${f.zoom} pan ${f.pan.map(Math.round)}; ${f.problems.map((p) => p.code).join(' ')}`);
  await ctx.probe('build-start');
}

/** Drag palette row `kind` so its card lands at world `at`; the new card's id and the editor's state. */
async function add(dove, ctx, kind, at) {
  const f = await editor(dove);
  const [ox, oy] = origin(f);
  // A dropped card's top left is the pointer less (84, 17) at 100 %.
  const to = [ox + f.pan[0] + (at[0] + 84) * f.zoom, oy + f.pan[1] + (at[1] + 17) * f.zoom];
  const before = new Set(f.nodes.map((node) => node.id));
  await dove.drag(f.palette[kind], to, 22);
  await ctx.sleep(100);
  const after = await editor(dove);
  const card = after.nodes.find((node) => !before.has(node.id));
  if (!card) throw new Error(`no ${kind} card after the drop`);
  return [card.id, after];
}

/**
 * Drag a wire from `from` to `to`: a port shown (`node.port`), or a port a
 * card shows only under the pointer, `{ card, side, row }` (an agent's
 * optional ports: start, inputs, then, result), by its row on the card.
 * The editor's state after the last step, `f`, has where they are.
 */
async function connect(dove, ctx, f, from, to) {
  const where = (end) => {
    if (typeof end === 'string') {
      if (!f.ports[end]) throw new Error(`no port ${end}; ports: ${Object.keys(f.ports).join(' ')}`);
      return f.ports[end];
    }
    const card = f.nodes.find((node) => node.id === end.card);
    // Row 0's centre: under the header and the card's body lines (read off
    // the bare agent's `task` port when it was added).
    return [card.screen[0] + (end.side === 'right' ? card.size[0] : 0), card.screen[1] + rowZero + end.row * ROW_H * f.zoom];
  };
  const start = where(from);
  if (typeof from !== 'string') {
    // The card shows the port once the pointer is over it.
    await dove.move(...start);
    await ctx.sleep(100);
  }
  await dove.drag(start, where(to), 14);
  await ctx.sleep(120);
}

/** A card row's height at 100 % (flow_editor/geometry.rs ROW_H). */
const ROW_H = 21;
/** The agent card's row 0 below its top, window px. */
let rowZero = 0;

async function typeOut(dove, ctx, text, every = 30, chunk = 2) {
  for (let at = 0; at < text.length; at += chunk) {
    await dove.type(text.slice(at, at + chunk));
    await ctx.sleep(every);
  }
}

/** Glide the canvas left (a few small scrolls) until world x `right` shows with a margin. */
async function makeRoom(dove, ctx, right) {
  const f = await editor(dove);
  const over = origin(f)[0] + f.pan[0] + (right + 16) * f.zoom - CANVAS_RIGHT;
  if (over > 0) await pan(dove, ctx, [-over, 0], 10, 12);
}

export async function play(dove, ctx) {
  // ----- build
  ctx.mark('build');
  await ctx.sleep(500);
  let [wait, f] = await add(dove, ctx, 'waitForAll', ADD.waitForAll);
  await connect(dove, ctx, f, 'n3.findings', `${wait}.a`);
  await connect(dove, ctx, f, 'n4.result', `${wait}.b`);
  await makeRoom(dove, ctx, ADD.agent[0] + CARD_W);
  let synth;
  [synth, f] = await add(dove, ctx, 'agent', ADD.agent);
  // A bare agent shows only `task` (row 0); the rest show under the pointer.
  rowZero = f.ports[`${synth}.task`][1] - f.nodes.find((node) => node.id === synth).screen[1];
  // Inputs: start (row 1 while it's bare), then inputs (row 2 once start is wired).
  await connect(dove, ctx, f, `${wait}.then`, { card: synth, side: 'left', row: 1 });
  await connect(dove, ctx, f, `${wait}.all`, { card: synth, side: 'left', row: 2 });
  await makeRoom(dove, ctx, ADD.reportToYou[0] + CARD_W);
  let report;
  [report, f] = await add(dove, ctx, 'reportToYou', ADD.reportToYou);
  // Its sheet (where the result goes: the chat) opens over the canvas; Esc.
  await ctx.sleep(450);
  await dove.key('escape');
  await ctx.sleep(150);
  // Outputs, hands work to first while none is wired: then (row 1), then
  // result (row 2, under then and hands work to).
  await connect(dove, ctx, f, { card: synth, side: 'right', row: 1 }, `${report}.report`);
  await connect(dove, ctx, f, { card: synth, side: 'right', row: 2 }, `${report}.results`);
  await ctx.sleep(150);
  // The agent: its role, model, effort and purpose.
  const card = f.nodes.find((node) => node.id === synth);
  await dove.click(card.screen[0] + card.size[0] / 2, card.screen[1] + 12);
  await ctx.sleep(250);
  await ctx.probe('build-inspector');
  await dove.click(...INSPECTOR.role);
  await dove.key('ctrl-a');
  await typeOut(dove, ctx, 'Synthesizer', 25, 3);
  await ctx.sleep(150);
  await dove.click(...INSPECTOR.model);
  await ctx.sleep(200);
  await typeOut(dove, ctx, 'opus 5.5', 30, 2);
  await ctx.sleep(300);
  await ctx.probe('build-model');
  await dove.key('enter');
  await ctx.sleep(200);
  await dove.click(...INSPECTOR.high);
  await ctx.sleep(150);
  await dove.click(...INSPECTOR.purpose);
  await typeOut(dove, ctx, 'Merges both into one answer.', 15, 4);
  // The flow valid, the Synthesizer filled in.
  await ctx.sleep(1500);
  ctx.mark('built');
  f = await editor(dove);
  if (f.problems.length || f.wires.length !== 11) throw new Error(`the flow isn't done: ${f.wires.length} wires, problems ${JSON.stringify(f.problems)}`);
  await ctx.probe('build-end');
  await dove.until(async () => (await editor(dove)).saved === 'saved', { what: 'the flow saved' });

  // ----- between the clips: Done, a Flock chat, the prompt, the run view
  await dove.click(...DONE);
  await ctx.sleep(500);
  await dove.newAgent();
  await ctx.sleep(1200);
  await typeOut(dove, ctx, PROMPT, 20);
  await ctx.sleep(200);
  await dove.key('enter');
  await dove.until((state) => state.agents?.some((session) => session.flow?.run?.running), { what: 'the run' });
  await dove.action('dove::OrchestrationView');
  const needs = await dove.until(async () => dove.pane('Needs you'), { what: 'the orchestration view' });
  await ctx.sleep(400);
  // The run's canvas over the whole view: Needs you closed, the pointer off
  // the buttons, and the view held where it fits (a scroll of nothing
  // counts as the user's, so cards growing chips don't refit it).
  await dove.click(needs.x + needs.width - 18, needs.y + 19);
  await ctx.sleep(900);
  await dove.scroll(...RUN_REST, 0, 0);
  await ctx.sleep(200);
  await ctx.probe('run-start');

  // ----- run
  ctx.mark('run');
  go();
  const run = await dove.until((state) => state.agents?.find((session) => session.flow?.run?.outcome)?.flow.run, { timeout: 40000, what: 'the run to finish' });
  if (run.outcome !== 'Success') throw new Error(`the run ended ${JSON.stringify(run.outcome)}`);
  ctx.marks.messaged = messaged;
  ctx.log(`  run: ${run.agents} agents, $${run.spent.toFixed(2)}`);
  // Done, the report in: the run view as it ends.
  await ctx.sleep(2200);
  await ctx.probe('run-end');
  ctx.mark('end');
}

// Posters: the finished flow, valid; the swarms halfway, the message still on
// the can-talk wire (its pill shows for 4 s).
export const clip = (marks) => [
  {
    name: 'flows-build',
    from: marks.build - 100,
    length: marks.built - marks.build + 100,
    poster: marks.built - marks.build - 300,
  },
  {
    name: 'flows-run',
    from: marks.run - 100,
    length: marks.end - marks.run + 100,
    poster: marks.messaged + 2600 - (marks.run - 100),
  },
];
export const fade = 500;
export const maxSeconds = 90;
