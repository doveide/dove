// A scripted OpenAI-compatible model server (no real model, no network): a
// scenario's `reply(request)` decides each answer, so a clip plays the same
// way every time. Runs in the recorder's own process.
//
// `reply` gets { messages, tools, asked (the first user message's text),
// steps (assistant turns so far), last (the last message), agent (the
// agent's Flock name from its prompt's "You are @Name": `Flock` for the
// lead, a worker's `name` from the lead's `task`) } and returns one of:
//   { text, delay?, chunk? }        a message; `chunk` ms between words streams it
//   { tool: call(name, args), delay? }
//   { tools: [call(...), ...], delay? }   several calls in one turn
// `delay` is how long (ms) the model "thinks" before answering.
//
// Calls go out as a real model makes them: a tool the request lists (the
// core tools: read, write, edit, bash, search, files, plan, ask, task; a
// subagent's yield) by its name, any other (the on-demand ones: service,
// build, browser, message, computer…) through `tool`, which dove runs, shows
// and guards as the tool it names. A subagent's `yield` takes `result`.
import http from 'node:http';
import fs from 'node:fs';

export const call = (name, args) => ({ name, args });

/** `c` as the request's tool list lets a model make it (see above). */
const routed = (c, listed) =>
  listed.includes(c.name) || !listed.includes('tool') ? c : { name: 'tool', args: { name: c.name, args: c.args } };

const named = (c) => (c.name === 'tool' ? `tool:${c.args?.name}` : c.name);

const text = (content) =>
  typeof content === 'string' ? content : Array.isArray(content) ? content.map((part) => part.text ?? '').join('') : '';

/** Serve `reply` on a free local port; `{ port, close, log }`. */
export async function serve(reply, { log: logFile, plain } = {}) {
  const lines = [];
  const log = (line) => {
    const stamped = `${new Date().toISOString()} ${line}`;
    lines.push(stamped);
    if (logFile) fs.appendFileSync(logFile, stamped + '\n');
  };
  let ids = 0;
  const server = http.createServer((req, res) => {
    let raw = '';
    req.on('data', (data) => (raw += data));
    req.on('end', async () => {
      if (!req.url.endsWith('/chat/completions')) {
        res.writeHead(404).end();
        return;
      }
      const body = JSON.parse(raw || '{}');
      const messages = body.messages ?? [];
      const tools = (body.tools ?? []).map((tool) => tool.function?.name);
      const asked = text(messages.find((message) => message.role === 'user')?.content);
      const request = {
        messages,
        tools,
        asked,
        steps: messages.filter((message) => message.role === 'assistant').length,
        last: messages.at(-1),
        lastText: text(messages.at(-1)?.content),
        agent: messages.map((message) => text(message.content).match(/You are @([\w-]+)/)?.[1]).find(Boolean),
      };
      // Requests without tools are titles and summaries (`plain` may answer
      // some itself: a guard draft).
      let answer;
      try {
        answer = tools.length === 0 ? ((await plain?.(request)) ?? { text: 'Scripted', delay: 30 }) : await reply(request);
      } catch (error) {
        answer = { text: `script error: ${error.message}`, delay: 0 };
      }
      const calls = (answer.tools ?? (answer.tool ? [answer.tool] : [])).map((c) => routed(c, tools));
      const who = request.agent ?? 'lead';
      const last = request.lastText.replace(/\s+/g, ' ').slice(0, 240);
      log(`${who}#${request.steps} -> ${calls.length ? calls.map(named).join(',') : 'text'} in ${answer.delay ?? 0} ms | ${request.last?.role}: ${last}`);
      res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-cache' });
      const chunk = (value) => res.write(`data: ${JSON.stringify(value)}\n\n`);
      const n = ++ids;
      const id = `gen-${n}`;
      await new Promise((resolve) => setTimeout(resolve, answer.delay ?? 0));
      if (calls.length) {
        const tool_calls = calls.map((c, index) => ({
          index,
          id: `call_${n}_${index}`,
          type: 'function',
          function: { name: c.name, arguments: JSON.stringify(c.args) },
        }));
        chunk({ id, choices: [{ index: 0, delta: { role: 'assistant', tool_calls }, finish_reason: null }] });
        chunk({ id, choices: [{ index: 0, delta: {}, finish_reason: 'tool_calls' }], usage: { prompt_tokens: 1200, completion_tokens: 40 } });
      } else {
        const words = answer.chunk ? answer.text.split(/(?<= )/) : [answer.text];
        for (const [index, word] of words.entries()) {
          if (index > 0) await new Promise((resolve) => setTimeout(resolve, answer.chunk));
          chunk({ id, choices: [{ index: 0, delta: index === 0 ? { role: 'assistant', content: word } : { content: word }, finish_reason: null }] });
        }
        chunk({ id, choices: [{ index: 0, delta: {}, finish_reason: 'stop' }], usage: { prompt_tokens: 1200, completion_tokens: 60 } });
      }
      res.write('data: [DONE]\n\n');
      res.end();
    });
  });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  return { port: server.address().port, close: () => new Promise((resolve) => server.close(resolve)), lines };
}
