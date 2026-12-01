// A stand-in for the GitHub CLI for the PR comment trigger's end-to-end run
// (tools/flows/triggers.mjs): answers `repo view`, the inbox and pull
// request GraphQL queries and `pr list` with recorded shapes (those
// crates/dove/src/github/parse.rs is tested on). `$FAKE_GH_DIR/comment.json`
// ({ author, body, createdAt }), once the test writes it, is a new review
// comment on PR #12; every call is appended to `$FAKE_GH_DIR/calls.log`.
import fs from 'node:fs';
import path from 'node:path';

const dir = process.env.FAKE_GH_DIR;
const args = process.argv.slice(2);
if (dir) fs.appendFileSync(path.join(dir, 'calls.log'), `${new Date().toISOString()} ${args.join(' ')}\n`);

const OLD = '2026-11-01T10:00:00Z';
const comment = (() => {
  try {
    return JSON.parse(fs.readFileSync(path.join(dir, 'comment.json'), 'utf8'));
  } catch {
    return null;
  }
})();
const updated = comment?.createdAt ?? OLD;

const pr = (extra) => ({
  number: 12,
  title: 'v2 auth tokens',
  isDraft: false,
  updatedAt: updated,
  mergedAt: null,
  url: 'https://github.com/acme/dove-engine/pull/12',
  author: { login: 'me' },
  headRefName: 'v2-auth',
  baseRefName: 'main',
  reviewDecision: 'REVIEW_REQUIRED',
  commits: { nodes: [{ commit: { statusCheckRollup: null } }] },
  comments: { totalCount: 0, nodes: [] },
  ...extra,
});

const threadComments = [{ id: 'C1', author: { login: 'ana' }, body: 'Tokens expire in 15 min here?', createdAt: OLD, state: 'SUBMITTED' }];
if (comment) threadComments.push({ id: 'C2', author: { login: comment.author }, body: comment.body, createdAt: comment.createdAt, state: 'SUBMITTED' });

function graphql(body) {
  if (body.includes('requested:search')) {
    const node = pr({ reviewThreads: { nodes: [{ comments: { totalCount: threadComments.length, nodes: threadComments.map((c) => ({ createdAt: c.createdAt, author: c.author })) } }] } });
    return { data: { viewer: { login: 'me' }, requested: { nodes: [] }, mine: { nodes: [node] }, merged: { nodes: [] } } };
  }
  if (body.includes('pullRequest(number')) {
    const detail = pr({
      id: 'PR_12',
      baseRefOid: 'a'.repeat(40),
      headRefOid: 'b'.repeat(40),
      files: { nodes: [{ path: 'src/auth.rs', additions: 10, deletions: 2, changeType: 'MODIFIED' }] },
      reviewThreads: {
        nodes: [{ id: 'T1', path: 'src/auth.rs', line: 42, originalLine: 42, diffSide: 'RIGHT', isResolved: false, isOutdated: false, comments: { nodes: threadComments } }],
      },
    });
    return { data: { viewer: { login: 'me' }, repository: { pullRequest: detail } } };
  }
  return { data: null, errors: [{ message: 'fake gh: unknown query' }] };
}

if (args[0] === 'repo' && args[1] === 'view') {
  process.stdout.write(JSON.stringify({ nameWithOwner: 'acme/dove-engine' }));
} else if (args[0] === 'api' && args[1] === 'graphql') {
  let body = '';
  process.stdin.on('data', (data) => (body += data));
  process.stdin.on('end', () => process.stdout.write(JSON.stringify(graphql(body))));
} else if (args[0] === 'pr' && args[1] === 'list') {
  process.stdout.write('[]');
} else {
  process.stderr.write(`fake gh: ${args.join(' ')} is not recorded\n`);
  process.exitCode = 1;
}
