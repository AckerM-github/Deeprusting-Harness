#!/usr/bin/env node
// A tiny OpenAI-compatible provider for desktop end-to-end tests.
//
// The real provider may be unreachable, so the e2e harness starts this script
// and points the app at it through settings.json. It streams chat completions
// over SSE with the same frame shape a real provider uses:
//
//   data: {"choices":[{"index":0,"delta":{"content":"..."},"finish_reason":null}]}
//   data: {"choices":[],"usage":{...}}
//   data: [DONE]
//
// Usage:
//   node fake-provider.mjs [--port 8123] [--delay-ms 0] [--tools]
//
//   --port      port to listen on (default 8123, or FAKE_PROVIDER_PORT)
//   --delay-ms  pause between SSE frames so a test can interrupt mid-stream
//   --tools     first request answers with a list_dir tool call; the request
//               that follows it (with a role=tool message) answers with text
//
// With --tools the tool is chosen from the prompt: 「任务清单」 asks for
// todo_write, 「命令」/「审批」 asks for shell (which the window gates behind a
// confirmation), 「提问」/「问题」 asks for ask_user_question (the window shows a
// question dialog), anything else asks for list_dir.
//
// Every request is logged on stdout as one JSON line so a test can inspect it.

import http from 'node:http';

const args = process.argv.slice(2);

function flag(name, fallback) {
  const index = args.indexOf(name);
  return index >= 0 && index + 1 < args.length ? args[index + 1] : fallback;
}

const PORT = Number(flag('--port', process.env.FAKE_PROVIDER_PORT || 8123));
const DELAY_MS = Number(flag('--delay-ms', 0));
const TOOLS = args.includes('--tools');

const TODO_ARGS = {
  todos: [
    { content: '把外壳换成 SglyBot 的单色调', status: 'completed' },
    { content: '图标改成最简线条', status: 'in_progress' },
    { content: '跑一遍 e2e 并截图', status: 'pending' },
  ],
};

const SHELL_ARGS = { command: 'echo drust-approval-probe' };

/* 工作区 diff 场景用 write_file：edit_file 需要 old/new 两段文本，空文件不好造。 */
const EDIT_ARGS = { path: 'e2e-workspace-probe.txt', content: 'workspace diff probe\n' };

const TEAM_ARGS = {
  tasks: [
    { prompt: '子任务甲：列出当前目录' },
    { prompt: '子任务乙：用一句话说明 Rust 是什么' },
  ],
};

const QUESTION_ARGS = {
  question: '请在下面输入一个词回答 zeta-question',
  options: ['选项甲', '选项乙'],
  allow_custom: true,
};

/* The prompt picks the tool so one server can drive every scenario. Only tools
 * the client actually offered are eligible; list_dir is the safe fallback. */
function chooseTool(messages, tools) {
  const offered = new Set(
    (Array.isArray(tools) ? tools : []).map((tool) => tool && tool.function && tool.function.name)
  );
  let text = '';
  for (let i = messages.length - 1; i >= 0; i -= 1) {
    if (messages[i] && messages[i].role === 'user') {
      text = String(messages[i].content || '');
      break;
    }
  }
  /* 桌面的 RuntimeContext 会在用户文字前加 cwd/时间两行；cwd 本身可能含
   * "workspace"（本仓库就在 D:\\dshworkspace 旁边跑），所以匹配前先剥掉这两行，
   * 否则工作区分支会抢走本该走 shell 的提示词。 */
  const focus = text
    .split('\n')
    .filter((line) => !/^(Current working directory|Local time):/.test(line))
    .join('\n');
  const pick = /团队|team/i.test(focus)
    ? { name: 'team', args: TEAM_ARGS }
    : /改文件|工作区|workspace/i.test(focus)
      ? { name: 'write_file', args: EDIT_ARGS }
      : /任务清单|todo/i.test(focus)
        ? { name: 'todo_write', args: TODO_ARGS }
        : /提问|问题|question/i.test(focus)
          ? { name: 'ask_user_question', args: QUESTION_ARGS }
          : /审批|命令|shell/i.test(focus)
            ? { name: 'shell', args: SHELL_ARGS }
            : { name: 'list_dir', args: { path: '.' } };
  if (offered.has(pick.name)) {
    log('pick ' + pick.name);
    return pick;
  }
  log('pick list_dir (fallback; wanted ' + pick.name + ')');
  return { name: 'list_dir', args: { path: '.' } };
}

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

function readBody(req) {
  return new Promise((resolve, reject) => {
    const chunks = [];
    req.on('data', (chunk) => chunks.push(chunk));
    req.on('end', () => resolve(Buffer.concat(chunks).toString('utf8')));
    req.on('error', reject);
  });
}

function sendJson(res, status, body) {
  const text = JSON.stringify(body);
  res.writeHead(status, {
    'content-type': 'application/json; charset=utf-8',
    'content-length': Buffer.byteLength(text),
  });
  res.end(text);
}

function writeFrame(res, payload) {
  res.write('data: ' + JSON.stringify(payload) + '\n\n');
}

function log(line) {
  console.log('[fake-provider] ' + line);
}

async function streamCompletion(res, body) {
  const messages = Array.isArray(body.messages) ? body.messages : [];
  const tools = Array.isArray(body.tools) ? body.tools : [];
  const last = messages.length > 0 ? messages[messages.length - 1] : null;
  // Answer the tool call only when the newest message is the user prompt: the
  // follow-up request ends with the role=tool result, so it gets text instead.
  const wantsTool = TOOLS && tools.length > 0 && !!last && last.role === 'user';
  const model = body.model || 'fake-chat';
  const id = 'chatcmpl-fake-' + Date.now();
  const created = Math.floor(Date.now() / 1000);

  res.writeHead(200, {
    'content-type': 'text/event-stream; charset=utf-8',
    'cache-control': 'no-cache, no-transform',
    connection: 'keep-alive',
  });

  const chunk = (delta, finish) => ({
    id,
    object: 'chat.completion.chunk',
    created,
    model,
    choices: [{ index: 0, delta, finish_reason: finish || null }],
  });

  const emit = async (delta, finish) => {
    if (res.writableEnded) return;
    writeFrame(res, chunk(delta, finish));
    if (DELAY_MS > 0) await sleep(DELAY_MS);
  };

  if (wantsTool) {
    const pick = chooseTool(messages, tools);
    await emit({ role: 'assistant', content: '' }, null);
    await emit(
      {
        tool_calls: [
          {
            index: 0,
            id: 'call_fake_' + created,
            type: 'function',
            function: { name: pick.name, arguments: JSON.stringify(pick.args) },
          },
        ],
      },
      null
    );
    await emit({}, 'tool_calls');
    writeFrame(res, {
      id,
      object: 'chat.completion.chunk',
      created,
      model,
      choices: [],
      usage: { prompt_tokens: 41, completion_tokens: 12, total_tokens: 53 },
    });
  } else {
    await emit({ role: 'assistant', content: '收到，' }, null);
    await emit({ content: '这是本地假 provider 的回复。' }, null);
    await emit({}, 'stop');
    writeFrame(res, {
      id,
      object: 'chat.completion.chunk',
      created,
      model,
      choices: [],
      usage: { prompt_tokens: 58, completion_tokens: 24, total_tokens: 82 },
    });
  }

  if (!res.writableEnded) {
    res.write('data: [DONE]\n\n');
    res.end();
  }
}

const server = http.createServer(async (req, res) => {
  const url = (req.url || '/').split('?')[0];
  try {
    if (req.method === 'GET' && url.endsWith('/models')) {
      log('GET ' + url);
      sendJson(res, 200, {
        object: 'list',
        data: [{ id: 'fake-chat', object: 'model', owned_by: 'fake-provider' }],
      });
      return;
    }
    if (req.method === 'POST' && url.endsWith('/chat/completions')) {
      const raw = await readBody(req);
      let body = {};
      try {
        body = JSON.parse(raw);
      } catch {
        sendJson(res, 400, { error: { message: 'invalid JSON body' } });
        return;
      }
      const messages = Array.isArray(body.messages) ? body.messages : [];
      log(
        JSON.stringify({
          request: 'chat.completions',
          model: body.model || null,
          messages: messages.length,
          tools: Array.isArray(body.tools) ? body.tools.length : 0,
          toolResult: messages.some((message) => message && message.role === 'tool'),
        })
      );
      await streamCompletion(res, body);
      return;
    }
    log('GET ' + url + ' -> 404');
    sendJson(res, 404, { error: { message: 'not found' } });
  } catch (err) {
    log('request failed: ' + (err && err.message));
    if (!res.headersSent) sendJson(res, 500, { error: { message: String(err && err.message) } });
    else res.end();
  }
});

server.listen(PORT, '127.0.0.1', () => {
  log('listening on http://127.0.0.1:' + PORT + ' delay=' + DELAY_MS + 'ms tools=' + TOOLS);
});

function shutdown() {
  log('shutting down');
  server.close(() => process.exit(0));
  setTimeout(() => process.exit(0), 500).unref();
}

process.on('SIGINT', shutdown);
process.on('SIGTERM', shutdown);
