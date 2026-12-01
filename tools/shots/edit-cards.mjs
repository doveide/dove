// Edit cards in a reopened chat, screenshotted from a test dove. The chat is
// written straight into the test profile's dove.db before dove starts: one
// edit stored in the tagged-patch format (`input`), one in the
// `old_string`/`new_string` format, one in today's `replace` format, each
// with a successful result. dove then opens it from Chat history, and draws
// each call as an edit card (the two older ones with an "older format" pill).
//
//   cargo build -p dove
//   node tools/shots/edit-cards.mjs [--exe path/to/dove.exe]
//
// The default dove is the newer of target/debug and target/release. Shots go
// to target/edit-cards-shots/ (01-history.png, 02-edit-cards.png); the test
// profile, project and dove's log stay in target/edit-cards-shots/run/.
// Node 22.5 or newer (node:sqlite); nothing to install.
//
// Not a `.jsonl` for run.mjs: run.mjs makes each script a fresh profile right
// before it starts dove, so a chat can't be put in its dove.db first.
import crypto from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { DatabaseSync } from 'node:sqlite';

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..', '..');
const OUT = path.join(REPO, 'target', 'edit-cards-shots');
process.env.REEL_WORK ??= path.join(OUT, 'run');
const { launch, makeHome, sleep } = await import('../reel/lib/dove.mjs');
const { serve } = await import('../reel/lib/model.mjs');
const { write, git } = await import('../reel/lib/project.mjs');

const args = process.argv.slice(2);
const exeArg = args.indexOf('--exe');
const exe = exeArg >= 0 ? path.resolve(args[exeArg + 1]) : newest(['debug', 'release'].map((p) => path.join(REPO, 'target', p, 'dove.exe')));

function newest(files) {
  const found = files.filter((file) => fs.existsSync(file));
  if (!found.length) throw new Error(`no dove.exe in ${files.join(' or ')}; build it first`);
  return found.sort((a, b) => fs.statSync(b).mtimeMs - fs.statSync(a).mtimeMs)[0];
}

// The project, as it is after the three edits.
const FILES = {
  'src/a.rs': 'pub fn summary(items: &[u32]) -> String {\n    let total = items.len();\n    format!("{total} items")\n}\n',
  'src/b.rs': 'pub fn label() -> &\'static str {\n    "Basket"\n}\n',
  'src/c.rs': 'pub const LIMIT: usize = 25;\n',
};

const TITLE = 'Tidy the basket summary';
const MODEL = { provider: 'fake', id: 'opus' };

// The three calls and what each answered.
const CALLS = [
  {
    say: 'Counting the items directly.',
    args: { input: '[src/a.rs#K3F9Q]\nREPLACE 2\n+    let total = items.len();' },
    result: 'src/a.rs: replaced line 2.',
  },
  {
    say: 'Renaming the label.',
    args: { path: 'src/b.rs', old_string: '    "Cart"', new_string: '    "Basket"' },
    result: 'src/b.rs: 1 replacement.',
  },
  {
    say: 'Raising the limit.',
    args: { kind: 'replace', path: 'src/c.rs', edits: [{ old: 'pub const LIMIT: usize = 10;', new: 'pub const LIMIT: usize = 25;' }] },
    result: 'src/c.rs: 1 replacement.',
  },
];

/**
 * The chat in `<agentDir>/dove.db`. Only the two tables a chat needs, with
 * the columns of `SCHEMA` in crates/dove-agent/src/session/store.rs; dove
 * adds the rest (the full-text index, Flock's tables) when it opens the file,
 * and `user_version` 1 is the schema version it reads.
 */
function seed(agentDir, cwd) {
  fs.mkdirSync(agentDir, { recursive: true });
  const db = new DatabaseSync(path.join(agentDir, 'dove.db'));
  db.exec(`
    CREATE TABLE sessions (
      id TEXT PRIMARY KEY, cwd TEXT NOT NULL, title TEXT, title_auto INTEGER NOT NULL DEFAULT 1,
      created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, leaf_entry_id TEXT,
      parent_session_id TEXT REFERENCES sessions(id) ON DELETE SET NULL
    );
    CREATE INDEX sessions_cwd_updated ON sessions(cwd, updated_at DESC);
    CREATE TABLE entries (
      id TEXT PRIMARY KEY, session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE, parent_id TEXT,
      seq INTEGER NOT NULL, kind TEXT NOT NULL, body TEXT NOT NULL CHECK (json_valid(body)), created_at INTEGER NOT NULL
    );
    CREATE UNIQUE INDEX entries_session_seq ON entries(session_id, seq);
    CREATE INDEX entries_parent ON entries(parent_id);
    PRAGMA user_version = 1;
  `);
  const session = crypto.randomUUID();
  // A chat from a few minutes ago, a second between entries.
  let at = Date.now() - 5 * 60_000;
  const usage = { input: 1200, output: 40, cacheRead: 0, cacheWrite: 0, cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0 } };
  const assistant = (content, stopReason) => ({
    role: 'assistant',
    content,
    api: 'openai-completions',
    provider: MODEL.provider,
    model: MODEL.id,
    usage,
    stopReason,
    timestamp: at,
  });
  const messages = [{ role: 'user', content: [{ type: 'text', text: 'Tidy the basket summary: count the items, call it a basket, allow 25.' }], timestamp: at }];
  CALLS.forEach((call, n) => {
    const id = `call_edit_${n + 1}`;
    messages.push(assistant([{ type: 'text', text: call.say }, { type: 'toolCall', id, name: 'edit', arguments: call.args }], 'toolUse'));
    messages.push({ role: 'toolResult', toolCallId: id, toolName: 'edit', content: [{ type: 'text', text: call.result }], isError: false, timestamp: at });
  });
  messages.push(assistant([{ type: 'text', text: 'Done: the summary counts the items, the label says Basket and the limit is 25.' }], 'stop'));

  const insert = db.prepare('INSERT INTO entries (id, session_id, parent_id, seq, kind, body, created_at) VALUES (?, ?, ?, ?, ?, ?, ?)');
  const created = at;
  let parent = null;
  db.prepare('INSERT INTO sessions (id, cwd, title, title_auto, created_at, updated_at) VALUES (?, ?, ?, 0, ?, ?)').run(session, cwd, TITLE, created, created);
  messages.forEach((message, seq) => {
    at += 1000;
    message.timestamp = at;
    const id = crypto.randomUUID();
    insert.run(id, session, parent, seq, 'message', JSON.stringify({ type: 'message', message }), at);
    parent = id;
  });
  db.prepare('UPDATE sessions SET leaf_entry_id = ?, updated_at = ? WHERE id = ?').run(parent, at, session);
  db.close();
  return session;
}

async function main() {
  const work = process.env.REEL_WORK;
  fs.rmSync(work, { recursive: true, force: true, maxRetries: 5 });
  fs.mkdirSync(work, { recursive: true });
  const home = path.join(work, 'home');
  const folder = path.join(work, 'project');
  write(folder, FILES);
  git(folder);
  // A scripted model so the chat has a model to show; nothing asks it.
  const model = await serve(() => ({ text: 'Nothing to do.' }), { log: path.join(work, 'model.log') });
  makeHome(home, { model: { port: model.port, id: MODEL.id, name: 'Claude Opus' } });
  const session = seed(path.join(home, 'AppData', 'Roaming', 'dove', 'agent'), folder);
  console.log(`seeded session ${session} in ${folder}`);

  const dove = await launch({ exe, home, folder, width: 1600, height: 1000, env: { DOVE_REDUCE_MOTION: '1' }, log: path.join(work, 'dove.stderr.log') });
  let failed = false;
  const shot = async (name) => {
    await sleep(400);
    const file = path.join(OUT, `${name}.png`);
    await dove.screenshot(file);
    console.log(`shot ${file}`);
  };
  try {
    await dove.until((s) => s.workspace != null, { what: 'workspace shown' });
    // Chat history over a new agent block: the seeded chat is the newest
    // one the block doesn't show, so it is highlighted and ↵ opens it.
    await dove.action('dove::ShowChatHistory');
    await sleep(1000);
    await shot('01-history');
    await dove.key('enter');
    const sessions = (s) => (Array.isArray(s.agents) ? s.agents : (s.agents?.sessions ?? []));
    await dove.until((s) => sessions(s).some((open) => open.title === TITLE), { timeout: 20000, what: `the chat "${TITLE}"` });
    // Replayed items arrive after the session opens.
    await sleep(2000);
    await shot('02-edit-cards');
    // Up to the first two calls, stored in the older formats.
    await dove.send({ cmd: 'scroll', x: 700, y: 300, dy: -30 });
    await shot('03-older-edit-cards');
  } catch (error) {
    failed = true;
    console.log(`FAIL ${error.message}`);
    await shot('failure').catch(() => {});
  } finally {
    await dove.quit(home);
    await model.close();
  }
  console.log(failed ? 'FAIL' : 'PASS');
  process.exit(failed ? 1 : 0);
}

await main();
