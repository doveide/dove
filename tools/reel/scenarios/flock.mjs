// Flock: a prompt; the lead splits the work between two workers that show
// on the Flock card with changing activity and talk to each other; a
// reviewer approves; the done line.
import path from 'node:path';
import { call } from '../lib/model.mjs';
import { git, write } from '../lib/project.mjs';

export const name = 'flock';
export const about = 'The lead splits the work, the Flock card shows two workers and a reviewer, the run ends approved';

export function project(dir) {
  const folder = path.join(dir, 'atlas');
  write(folder, {
    'README.md': '# Atlas\n\nA small web app: `server/` answers under `/api`, `web/` is the page.\n',
    'server/src/routes.rs': 'pub fn routes() -> Router {\n    Router::new()\n        .route("/api/user", get(user))\n        .route("/api/settings", get(settings))\n}\n',
    'server/src/main.rs': 'mod routes;\n\nfn main() {\n    serve(routes::routes());\n}\n',
    'web/src/Settings.tsx': 'export function Settings() {\n  return <Page title="Settings">\n    <Section title="Account" />\n  </Page>;\n}\n',
    'web/src/theme.ts': 'export const light = { bg: "#fff", fg: "#111" };\n',
  });
  git(folder);
  return folder;
}

const PROMPT = 'Add a dark theme to Settings and have it reviewed';

let finish;
/** Resolves once the lead's last message has streamed. */
const finished = new Promise((resolve) => (finish = resolve));

// Each worker's turns: the tool it calls and how long it "thinks" first.
// The lead tells them apart by their Flock names (`agent`).
const step = (delay, name, args) => ({ delay, tool: call(name, args) });
const THEME = `use axum::Json;
use serde_json::{Value, json};

/// GET /api/theme: the theme the user picked and its palette.
pub async fn theme() -> Json<Value> {
    Json(json!({ "mode": "dark", "palette": { "bg": "#1b1714", "fg": "#efe6dc" } }))
}
`;
const WORKERS = {
  Server: [
    step(350, 'read', { path: 'server/src/routes.rs' }),
    step(600, 'search', { query: 'settings', paths: ['server/src'] }),
    step(700, 'write', { path: 'server/src/theme.rs', content: THEME }),
    step(650, 'message', { to: 'Web', body: '/api/theme answers { mode, palette }' }),
    step(650, 'yield', { result: '/api/theme serves the dark palette' }),
  ],
  Web: [
    step(450, 'files', { patterns: ['web/src/**/*.tsx'] }),
    step(650, 'read', { path: 'web/src/Settings.tsx' }),
    step(900, 'read', { path: 'web/src/theme.ts' }),
    step(650, 'write', { path: 'web/src/dark.ts', content: 'export const dark = { bg: "#1b1714", fg: "#efe6dc" };\n' }),
    step(1100, 'yield', { result: 'Settings has a Dark theme switch' }),
  ],
  Review: [
    step(300, 'bash', { command: 'git status --short' }),
    step(700, 'read', { path: 'web/src/dark.ts' }),
    // The bundled reviewer's result: its verdict schema.
    step(600, 'yield', { result: { verdict: 'approve', summary: 'Both halves agree on /api/theme.', issues: [] } }),
  ],
};

const flat = (messages) => messages.map((message) => (typeof message.content === 'string' ? message.content : JSON.stringify(message.content ?? '')) + JSON.stringify(message.tool_calls ?? '')).join('\n');

/** When Server's message to Web went out: the poster is just after it. */
let messaged = 0;

export function reply({ agent, steps, messages }) {
  if (WORKERS[agent]) {
    const script = WORKERS[agent];
    const next = script[Math.min(steps, script.length - 1)];
    if (next.tool.name === 'message') messaged = Date.now() + next.delay;
    return next;
  }
  const seen = flat(messages);
  if (steps === 0) {
    return step(500, 'task', {
      context: 'Atlas: server/ (Rust, /api) and web/ (TypeScript).',
      tasks: [
        { name: 'Server', role: 'worker', task: 'Serve the dark palette at /api/theme.' },
        { name: 'Web', role: 'worker', task: 'Add a Dark theme switch to Settings.' },
      ],
    });
  }
  const reviewing = seen.includes('Check the dark theme change');
  if (!reviewing && seen.includes('/api/theme serves') && seen.includes('Settings has a Dark theme')) {
    return step(300, 'task', {
      context: 'The dark theme change, server and web.',
      tasks: [{ name: 'Review', agent: 'reviewer', role: 'reviewer', task: 'Check the dark theme change.' }],
    });
  }
  if (reviewing && seen.includes('Both halves agree')) {
    const text = 'Done: Settings has a Dark theme, served from `/api/theme`. Reviewed and approved.';
    // Streamed word by word: finished once the last word went out.
    setTimeout(finish, 250 + 35 * text.split(' ').length);
    return { delay: 250, chunk: 35, text };
  }
  return { delay: 150, text: reviewing ? 'Review is checking it.' : 'Server and Web are on it.' };
}

/** The Flock agent block, before recording. */
export async function prepare(dove, ctx) {
  ctx.agent = await dove.newAgent();
  await ctx.sleep(1500);
}

export async function play(dove, ctx) {
  await ctx.sleep(300);
  ctx.mark('typing');
  for (let at = 0; at < PROMPT.length; at += 2) {
    await dove.type(PROMPT.slice(at, at + 2));
    await ctx.sleep(20);
  }
  await ctx.sleep(250);
  await dove.key('enter');
  ctx.mark('sent');
  // The run: until the lead's last line has streamed.
  await Promise.race([finished, ctx.sleep(25000)]);
  ctx.mark('done');
  ctx.marks.messaged = messaged;
  await ctx.sleep(2500);
}

// The poster: both workers on the card, Server's message to Web under them.
export const clip = (marks) => ({
  from: marks.typing - 200,
  length: Math.max(8000, marks.done - marks.typing + 1600),
  poster: marks.messaged + 350 - (marks.typing - 200),
});
export const fade = 500;

/** The agent block. */
export const crops = (ctx) => ({ card: { x: ctx.agent.x, y: ctx.agent.y, width: ctx.agent.width, height: ctx.agent.height } });
