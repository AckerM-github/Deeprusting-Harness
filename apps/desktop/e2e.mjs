// End-to-end checks for the desktop window over CDP.
//
// The window is a WebView2, so synthetic mouse/keyboard input does not reach it;
// every interaction here goes through Runtime.evaluate against the real DOM.
//
// Prerequisites:
//   1. a provider is reachable (a real one, or apps/desktop/fake-provider.mjs)
//   2. the app was started with CDP enabled:
//        $env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS='--remote-debugging-port=9222'
//        Start-Process target\debug\drust-desktop.exe
//   3. the data directory pointed at by DRUST_HOME was seeded with a
//      settings.json that points at that provider.
//
// Usage:
//   node e2e.mjs                                  # every scenario, screenshots in ./shots
//   node e2e.mjs --scenario normal,abort
//   node e2e.mjs --out D:/tmp/shots --prompt "hello"
//
// Scenarios: normal, approval, abort, rename, search, settings, usage, tasks, team, question.

import { mkdirSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';

const args = process.argv.slice(2);

function flag(name, fallback) {
  const index = args.indexOf(name);
  return index >= 0 && index + 1 < args.length ? args[index + 1] : fallback;
}

const PORT = Number(flag('--port', process.env.CDP_PORT || 9222));
const OUT = flag('--out', 'D:/Code/deeprusting/apps/desktop/shots').replace(/\\/g, '/').replace(/\/+$/, '');
const PROMPT = flag('--prompt', '请用一句中文说明这个仓库的 e2e 检查点 zeta');
const DATA_DIR = flag('--data-dir', process.env.DRUST_HOME || 'D:/Code/deeprusting/apps/desktop/.e2e-data')
  .replace(/\\/g, '/')
  .replace(/\/+$/, '');
const SCENARIOS = flag(
  '--scenario',
  'normal,approval,abort,rename,search,settings,usage,tasks,team,question'
)
  .split(',')
  .map((name) => name.trim())
  .filter(Boolean);

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

/* The persisted event log is the source of truth for a finished run: the UI
 * assertion alone cannot tell whether the backend really cancelled it. */
function newestSessionEvents() {
  const dir = join(DATA_DIR, 'sessions');
  let files = [];
  try {
    files = readdirSync(dir).filter((name) => name.endsWith('.jsonl'));
  } catch (err) {
    return [];
  }
  if (files.length === 0) return [];
  files.sort((a, b) => statSync(join(dir, b)).mtimeMs - statSync(join(dir, a)).mtimeMs);
  return readFileSync(join(dir, files[0]), 'utf8')
    .split('\n')
    .filter(Boolean)
    .map((line) => {
      try {
        return JSON.parse(line);
      } catch (err) {
        return null;
      }
    })
    .filter(Boolean);
}

async function waitForRunStatus(statuses, timeoutMs) {
  const deadline = Date.now() + (timeoutMs || 15000);
  for (;;) {
    const events = newestSessionEvents();
    const hit = events.find(
      (event) => event.type === 'run.finished' && statuses.indexOf(event.data && event.data.status) >= 0
    );
    if (hit) return hit;
    if (Date.now() > deadline) {
      throw new Error(
        'timeout waiting for run.finished in [' + statuses.join(',') + ']; saw ' +
          JSON.stringify(
            events
              .filter((event) => event.type === 'run.finished')
              .map((event) => event.data && event.data.status)
          )
      );
    }
    await sleep(200);
  }
}

async function findPage() {
  for (let i = 0; i < 60; i += 1) {
    try {
      const res = await fetch('http://127.0.0.1:' + PORT + '/json/list');
      const list = await res.json();
      const page = list.find((t) => (t.type === 'page' || t.type === 'webview') && t.webSocketDebuggerUrl);
      if (page) return page;
    } catch (err) {
      /* the webview is not up yet */
    }
    await sleep(500);
  }
  throw new Error('no debuggable page on port ' + PORT);
}

function open(wsUrl) {
  return new Promise((resolve, reject) => {
    const ws = new WebSocket(wsUrl);
    const pending = new Map();
    const events = [];
    let nextId = 1;
    ws.addEventListener('message', (msg) => {
      const data = JSON.parse(msg.data);
      if (data.id && pending.has(data.id)) {
        const slot = pending.get(data.id);
        pending.delete(data.id);
        if (data.error) slot.reject(new Error(JSON.stringify(data.error)));
        else slot.resolve(data.result);
        return;
      }
      if (data.method) events.push(data);
    });
    ws.addEventListener('open', () => {
      const send = (method, params) => {
        const id = nextId;
        nextId += 1;
        return new Promise((res, rej) => {
          pending.set(id, { resolve: res, reject: rej });
          ws.send(JSON.stringify({ id, method, params: params || {} }));
          setTimeout(() => {
            if (pending.has(id)) {
              pending.delete(id);
              rej(new Error('timeout: ' + method));
            }
          }, 30000);
        });
      };
      resolve({ ws, send, events });
    });
    ws.addEventListener('error', () => reject(new Error('websocket error')));
  });
}

const page = await findPage();
const cdp = await open(page.webSocketDebuggerUrl);
await cdp.send('Runtime.enable');
await cdp.send('Log.enable');
await cdp.send('Page.enable');

mkdirSync(OUT, { recursive: true });

async function ev(expr) {
  const out = await cdp.send('Runtime.evaluate', {
    expression: expr,
    returnByValue: true,
    awaitPromise: true,
  });
  if (out.exceptionDetails) {
    const details = out.exceptionDetails;
    const described = (details.exception && (details.exception.description || details.exception.value)) ||
      details.text ||
      JSON.stringify(details);
    throw new Error('evaluate failed: ' + String(described));
  }
  return out.result.value;
}

async function shot(name) {
  const out = await cdp.send('Page.captureScreenshot', { format: 'png' });
  const path = OUT + '/' + name + '.png';
  writeFileSync(path, Buffer.from(out.data, 'base64'));
  return path;
}

async function waitFor(label, expr, timeoutMs, intervalMs) {
  const deadline = Date.now() + (timeoutMs || 60000);
  let last = null;
  while (Date.now() < deadline) {
    last = await ev(expr);
    if (last) return last;
    await sleep(intervalMs || 150);
  }
  throw new Error('timeout waiting for ' + label + ' (last=' + JSON.stringify(last) + ')');
}

function check(condition, message) {
  if (!condition) throw new Error('assertion failed: ' + message);
}

const FLOW = "(document.getElementById('flow') || {innerText:''}).innerText";

const PROBE =
  'JSON.stringify({' +
  "  mode: (document.getElementById('modeBadge') || {}).textContent," +
  "  title: (document.getElementById('sessionTitle') || {}).textContent," +
  "  model: (document.getElementById('modelChip') || {}).textContent," +
  "  status: (document.getElementById('statusLabel') || {}).textContent," +
  "  state: (document.getElementById('statusPill') || {dataset:{}}).dataset.state," +
  "  tokens: (document.getElementById('tokenCount') || {}).textContent," +
  "  stopVisible: !!(document.getElementById('stopBtn') && !document.getElementById('stopBtn').hidden)," +
  "  error: (document.getElementById('errorBar') && !document.getElementById('errorBar').hidden)" +
  "    ? document.getElementById('errorBarText').textContent : null," +
  "  flowChars: (document.getElementById('flow') || {innerText:''}).innerText.length," +
  "  blocks: (document.getElementById('flow') || {children:[]}).children.length," +
  "  sessions: document.querySelectorAll('#sessionList .session-item').length," +
  "  dialog: !!(document.getElementById('settingsDialog') || {}).open," +
  "  hits: document.querySelectorAll('#searchResults .search-hit').length," +
  "  runs: document.querySelectorAll('#inspectRunsList > *').length" +
  '})';

function inputExpr(selector, value) {
  return (
    '(function(){var input=document.querySelector(' + JSON.stringify(selector) + ');' +
    "if(!input) return 'missing';" +
    "var proto=input.tagName==='TEXTAREA'?window.HTMLTextAreaElement.prototype:window.HTMLInputElement.prototype;" +
    "var d=Object.getOwnPropertyDescriptor(proto,'value');" +
    'd.set.call(input,' + JSON.stringify(value) + ');' +
    "input.dispatchEvent(new Event('input',{bubbles:true}));input.focus();return 'set';})()"
  );
}

function clickExpr(selector) {
  return (
    '(function(){var el=document.querySelector(' + JSON.stringify(selector) + ');' +
    "if(!el) return 'missing';if(el.disabled) return 'disabled';el.click();return 'clicked';})()"
  );
}

const RUNNING_EXPR =
  '(function(){var pill=document.getElementById("statusPill");' +
  'var stop=document.getElementById("stopBtn");' +
  'return (pill && pill.dataset.state === "running" && stop && !stop.hidden) ? "running" : null;})()';

function settledExpr(flowBefore) {
  return (
    '(function(){var state=(document.getElementById("statusPill")||{dataset:{}}).dataset.state;' +
    'var text=' + FLOW + ';' +
    "if (state === 'running') return null;" +
    'if (text.length > ' + flowBefore + " && text.indexOf('假 provider') >= 0) return JSON.stringify({state:state,flowChars:text.length,status:(document.getElementById('statusLabel')||{}).textContent});" +
    "var error=document.getElementById('errorBar');" +
    "if (error && !error.hidden) return JSON.stringify({state:state,error:document.getElementById('errorBarText').textContent});" +
    'return null;})()'
  );
}

async function sendPrompt(prompt) {
  await ev(inputExpr('#promptInput', prompt));
  const clicked = await ev(clickExpr('#sendBtn'));
  check(clicked === 'clicked', 'send button must be clickable, got ' + clicked);
}

async function waitTurnSettled(flowBefore, timeoutMs) {
  const raw = await waitFor('turn to settle', settledExpr(flowBefore), timeoutMs || 120000, 200);
  return JSON.parse(raw);
}

/* ---------------------------------------------------------------- normal -- */

async function scenarioNormal() {
  const started = Date.now();
  const before = JSON.parse(await ev(PROBE));
  await sendPrompt(PROMPT);
  await waitFor('turn to start', RUNNING_EXPR, 30000, 100);
  const done = await waitTurnSettled(before.flowChars);
  const elapsedMs = Date.now() - started;
  const after = JSON.parse(await ev(PROBE));
  await sleep(300);
  await shot('e2e-normal');
  check(!done.error, 'the turn must not end in an error: ' + JSON.stringify(done));
  check(after.flowChars > before.flowChars, 'the conversation must grow');
  check(after.stopVisible === false, 'stop button must hide after the turn ends');
  return { elapsedMs, done, before, after };
}

/* ----------------------------------------------------------------- abort -- */

async function scenarioApproval() {
  const before = JSON.parse(await ev(PROBE));
  await sendPrompt('请运行一个命令验证审批 zeta');
  await waitFor(
    'approval dialog',
    "!!(document.getElementById('approvalDialog') || {}).open",
    60000,
    120
  );
  const tool = await ev("(document.getElementById('approvalTool') || {}).textContent");
  const argsText = await ev("(document.getElementById('approvalArgs') || {}).textContent");
  await sleep(250);
  const shotPath = await shot('e2e-approval');
  const denied = await ev(clickExpr('#approvalDeny'));
  check(denied === 'clicked', 'the deny button must be clickable, got ' + denied);
  const done = await waitTurnSettled(before.flowChars, 120000);
  const after = JSON.parse(await ev(PROBE));
  await sleep(300);
  const shotDenied = await shot('e2e-approval-deny');
  check(tool && tool.indexOf('shell') >= 0, 'the dialog must name the shell tool, got ' + tool);
  check(!done.error, 'a denied approval must still finish the turn: ' + JSON.stringify(done));
  check(after.state !== 'running', 'the turn must settle after the denial');
  return { tool, argsText, done, shotPath, shotDenied };
}

/* --------------------------------------------------------------- question -- */

async function scenarioQuestion() {
  const before = JSON.parse(await ev(PROBE));
  await sendPrompt('请向我提一个问题 zeta-question');
  await waitFor(
    'question dialog',
    '(function(){var dialog=document.getElementById("questionDialog");' +
      'var text=document.getElementById("questionText");' +
      'var options=document.querySelectorAll("#questionOptions .question-option");' +
      'if(!dialog || !dialog.open) return null;' +
      'if(!text || !text.textContent || text.textContent.length < 2) return null;' +
      'if(options.length < 2) return null;' +
      'return JSON.stringify({question:text.textContent,options:options.length});})()',
    60000,
    120
  );
  await sleep(250);
  const shotPath = await shot('e2e-question');
  const picked = await ev(clickExpr('#questionOptions .question-option'));
  check(picked === 'clicked', 'the first option must be clickable, got ' + picked);
  const done = await waitTurnSettled(before.flowChars, 120000);
  const closed = await waitFor(
    'question dialog to close',
    "(function(){var dialog=document.getElementById('questionDialog');" +
      'return !dialog || !dialog.open ? "closed" : null;})()',
    15000,
    100
  );
  const after = JSON.parse(await ev(PROBE));
  await sleep(300);
  const shotAnswered = await shot('e2e-question-answered');
  check(!done.error, 'answering a question must finish the turn: ' + JSON.stringify(done));
  check(after.flowChars > before.flowChars, 'the conversation must grow after the answer');
  check(after.state !== 'running', 'the turn must settle after the answer');
  return { done, closed, shotPath, shotAnswered };
}

/* ----------------------------------------------------------------- abort -- */

async function scenarioAbort() {
  const started = Date.now();
  await sendPrompt('这是一轮用于验证停止按钮的长回复 zeta');
  await waitFor('turn to start', RUNNING_EXPR, 30000, 100);
  await sleep(800);
  const clicked = await ev(clickExpr('#stopBtn'));
  check(clicked === 'clicked', 'stop button must be clickable, got ' + clicked);
  const aborted = JSON.parse(
    await waitFor(
      'abort to settle',
      '(function(){var pill=document.getElementById("statusPill");' +
        'var text=' + FLOW + ';' +
        "if (!pill || pill.dataset.state === 'running') return null;" +
        "if (text.indexOf('已停止') < 0) return null;" +
        "return JSON.stringify({state:pill.dataset.state,stoppedAt:text.indexOf('已停止')});})()",
      30000,
      100
    )
  );
  const elapsedMs = Date.now() - started;
  const finished = await waitForRunStatus(['cancelled', 'aborted'], 15000);
  check(
    finished.data.reason && finished.data.reason.kind === 'aborted',
    'the cancelled run must record reason kind aborted: ' + JSON.stringify(finished.data)
  );
  const mid = JSON.parse(await ev(PROBE));
  await sleep(300);
  const shotPath = await shot('e2e-d1-abort');
  check(mid.stopVisible === false, 'stop button must hide after the abort');
  check(mid.state !== 'running', 'UI must leave the running state after the abort');
  /* The abort must release the single-turn slot: a follow-up turn has to run. */
  const beforeNext = JSON.parse(await ev(PROBE));
  await sendPrompt('停止之后再来一轮');
  const next = await waitTurnSettled(beforeNext.flowChars);
  const afterNext = JSON.parse(await ev(PROBE));
  check(!next.error, 'the turn after an abort must succeed: ' + JSON.stringify(next));
  check(afterNext.state !== 'running', 'second turn must settle too');
  return { elapsedMs, aborted, runFinished: finished.data, mid, shotPath, next };
}

/* ---------------------------------------------------------------- rename -- */

async function scenarioRename() {
  const title = 'E2E 重命名会话';
  const clicked = await ev(
    '(function(){var button=document.querySelector(\'#sessionList .session-item [data-act="rename"]\');' +
      "if (!button) return 'missing';button.click();return 'clicked';})()"
  );
  check(clicked === 'clicked', 'rename button must exist on a session item');
  await waitFor('inline rename input', "!!document.querySelector('.session-rename-input')", 5000, 100);
  await ev(inputExpr('.session-rename-input', title));
  await sleep(200);
  const shotPath = await shot('e2e-d3-rename');
  const committed = await ev(
    "(function(){var input=document.querySelector('.session-rename-input');" +
      "if (!input) return 'missing';" +
      "input.dispatchEvent(new KeyboardEvent('keydown',{key:'Enter',bubbles:true,cancelable:true}));" +
      "return 'sent';})()"
  );
  check(committed === 'sent', 'rename input must accept Enter');
  await waitFor(
    'renamed title in the sidebar',
    '(function(){var first=document.querySelector("#sessionList .session-item .session-item-title");' +
      'return (first && first.textContent.trim() === ' + JSON.stringify(title) + ') ? first.textContent : null;})()',
    15000,
    200
  );
  const topbar = await waitFor(
    'renamed title in the topbar',
    '(function(){var title=document.getElementById("sessionTitle");' +
      'return (title && title.textContent.trim() === ' + JSON.stringify(title) + ') ? title.textContent : null;})()',
    15000,
    200
  );
  const inputGone = await ev("!document.querySelector('.session-rename-input')");
  check(inputGone, 'the inline rename input must close after Enter');
  return { title, shotPath, topbar };
}

/* ---------------------------------------------------------------- search -- */

async function scenarioSearch() {
  const query = 'zeta';
  const setResult = await ev(inputExpr('#searchInput', query));
  check(setResult === 'set', 'search input must exist');
  await waitFor(
    'search results',
    '(function(){var hits=document.querySelectorAll("#searchResults .search-hit");' +
      "if (!hits.length) return null;" +
      'return JSON.stringify({hits:hits.length,first:hits[0].innerText.slice(0,120)});})()',
    15000,
    100
  );
  const marks = await ev("document.querySelectorAll('#searchResults .search-hit mark').length");
  check(marks > 0, 'search snippets must highlight the query with <mark>');
  await sleep(250);
  const shotPath = await shot('e2e-l3-search');
  const hit = JSON.parse(
    await waitFor(
      'a search hit to open',
      "(function(){var hit=document.querySelector('#searchResults .search-hit');" +
        "if (!hit) return null;hit.click();" +
        'return JSON.stringify({sessionId:hit.getAttribute("data-session-id"),seq:hit.getAttribute("data-seq")});})()',
      10000,
      100
    )
  );
  await waitFor(
    'search to clear after opening a hit',
    '(function(){var input=document.getElementById("searchInput");' +
      'var results=document.getElementById("searchResults");' +
      'return (input && input.value === "" && results && results.hidden) ? "cleared" : null;})()',
    10000,
    100
  );
  const probeAfter = JSON.parse(await ev(PROBE));
  check(probeAfter.flowChars > 0, 'the opened session must render its conversation');
  return { query, marks, hit, shotPath };
}

/* ---------------------------------------------------------------- delete -- */

async function scenarioDelete() {
  let probe = JSON.parse(await ev(PROBE));
  if (probe.sessions === 0) {
    await sendPrompt(PROMPT);
    await waitFor('turn to start', RUNNING_EXPR, 30000, 100);
    await waitTurnSettled(probe.flowChars);
  }
  const sessions = JSON.parse(await ev("window.__TAURI__.core.invoke('session_list').then(JSON.stringify)"));
  check(sessions.length > 0, 'a session must exist before the delete scenario');
  const id = sessions[0].id;

  const unknown = await ev(
    "window.__TAURI__.core.invoke('session_delete',{sessionId:'session-00000000-0000-4000-8000-000000000000'})" +
      ".then(function(){return 'resolved';},function(err){return String(err);})"
  );
  check(/unknown session|no session/.test(unknown), 'deleting an unknown session must fail: ' + unknown);

  /* A live writer lock must block deletion instead of corrupting the log. */
  const lockPath = join(DATA_DIR, 'sessions', id + '.jsonl.lock');
  writeFileSync(lockPath, '');
  const locked = await ev(
    "window.__TAURI__.core.invoke('session_delete',{sessionId:" + JSON.stringify(id) + '})' +
      ".then(function(){return 'resolved';},function(err){return String(err);})"
  );
  rmSync(lockPath, { force: true });
  check(/is being written/.test(locked), 'a locked session must not be deleted: ' + locked);

  const clicked = await ev(
    '(function(){var button=document.querySelector(\'#sessionList .session-item [data-act="delete"]\');' +
      "if (!button) return 'missing';button.click();return 'clicked';})()"
  );
  check(clicked === 'clicked', 'delete button must exist on a session item');
  await waitFor('delete confirmation', "!!(document.getElementById('confirmDialog') || {}).open", 5000, 100);
  const confirmText = await ev("(document.getElementById('confirmText') || {}).textContent || ''");
  check(confirmText.length > 0, 'the confirmation must describe what gets deleted');
  const ok = await ev(clickExpr('#confirmOk'));
  check(ok === 'clicked', 'the delete confirmation must be accepted');
  await waitFor('session list to empty', "document.querySelectorAll('#sessionList .session-item').length === 0", 15000, 200);
  const after = JSON.parse(await ev(PROBE));
  check(after.sessions === 0, 'the deleted session must leave the sidebar');
  check(after.flowChars === 0, 'deleting the open session must reset the flow');
  let remaining = [];
  try {
    remaining = readdirSync(join(DATA_DIR, 'sessions'));
  } catch (err) {
    remaining = [];
  }
  check(remaining.indexOf(id + '.jsonl') < 0, 'the session file must be gone from disk');
  return { deleted: id, confirmText };
}

/* -------------------------------------------------------------- settings -- */

async function scenarioSettings() {
  const open = await ev(clickExpr('#settingsBtn'));
  check(open === 'clicked', 'settings button must open the dialog');
  await waitFor('settings dialog', "!!(document.getElementById('settingsDialog') || {}).open", 5000, 100);
  const original = await ev("(document.getElementById('setModelInput') || {}).value");
  check(typeof original === 'string', 'the model field must be an editable input');
  const changed = 'fake-chat-e2e';
  await ev(inputExpr('#setModelInput', changed));
  await sleep(200);
  const shotPath = await shot('e2e-d2-settings');
  const saved = await ev(clickExpr('#settingsSave'));
  check(saved === 'clicked', 'save button must be clickable');
  await waitFor('settings dialog to close', "!(document.getElementById('settingsDialog') || {}).open", 10000, 100);
  const view = await waitFor(
    'settings_get to report the new model',
    "window.__TAURI__.core.invoke('settings_get').then(function(view){" +
      'return view && view.model === ' + JSON.stringify(changed) + ' ? view : null;})',
    15000,
    200
  );
  check(view.model === changed, 'settings_get must report the saved model');
  /* Restore whatever the data directory had before the test. */
  await ev(clickExpr('#settingsBtn'));
  await waitFor('settings dialog to reopen', "!!(document.getElementById('settingsDialog') || {}).open", 5000, 100);
  await ev(inputExpr('#setModelInput', original));
  await ev(clickExpr('#settingsSave'));
  await waitFor('settings dialog to close again', "!(document.getElementById('settingsDialog') || {}).open", 10000, 100);
  const restored = await waitFor(
    'settings_get to report the original model',
    "window.__TAURI__.core.invoke('settings_get').then(function(view){" +
      'return view && view.model === ' + JSON.stringify(original) + ' ? view : null;})',
    15000,
    200
  );
  /* Sandbox level: it must round-trip through settings.json and the dialog. */
  await ev(clickExpr('#settingsBtn'));
  await waitFor('settings dialog for the sandbox', "!!(document.getElementById('settingsDialog') || {}).open", 5000, 100);
  const originalSandbox = await ev("(document.getElementById('setSandboxSelect')||{}).value");
  check(typeof originalSandbox === 'string' && originalSandbox.length > 0, 'the sandbox select must have a value');
  const readOnly = 'read-only';
  await ev(
    '(function(){var select=document.getElementById("setSandboxSelect");' +
      'if(!select) return "missing";' +
      'select.value=' + JSON.stringify(readOnly) + ';' +
      "select.dispatchEvent(new Event('change',{bubbles:true}));" +
      'return select.value;})()'
  );
  await sleep(200);
  await ev(clickExpr('#settingsSave'));
  await waitFor('settings dialog to close after the sandbox change', "!(document.getElementById('settingsDialog') || {}).open", 10000, 100);
  const sandboxView = await waitFor(
    'settings_get to report the read-only sandbox',
    "window.__TAURI__.core.invoke('settings_get').then(function(view){" +
      "return view && view.sandbox === " + JSON.stringify(readOnly) +
      " ? view : null;})",
    15000,
    200
  );
  check(sandboxView.sandbox === readOnly, 'settings_get must report the saved sandbox, got ' + sandboxView.sandbox);
  check(typeof sandboxView.asyncAgents === 'boolean', 'settings_get must report asyncAgents as a boolean');
  const storedSettings = JSON.parse(readFileSync(join(DATA_DIR, 'settings.json'), 'utf8'));
  check(storedSettings.sandbox === readOnly, 'settings.json must persist the sandbox level');
  /* Reopen: the dialog must echo what was saved. */
  await ev(clickExpr('#settingsBtn'));
  await waitFor('settings dialog to reopen for the sandbox echo', "!!(document.getElementById('settingsDialog') || {}).open", 5000, 100);
  const echoed = await ev("(document.getElementById('setSandboxSelect')||{}).value");
  check(echoed === readOnly, 'the dialog must echo the saved sandbox, got ' + echoed);
  const asyncEchoed = await ev("(document.getElementById('setAsyncAgentsInput')||{}).checked");
  check(typeof asyncEchoed === 'boolean', 'the async delegation checkbox must be present');
  /* Restore. */
  await ev(
    '(function(){var select=document.getElementById("setSandboxSelect");' +
      'if(!select) return "missing";' +
      'select.value=' + JSON.stringify(originalSandbox) + ';' +
      "select.dispatchEvent(new Event('change',{bubbles:true}));" +
      'return select.value;})()'
  );
  await ev(clickExpr('#settingsSave'));
  await waitFor('settings dialog to close after the sandbox restore', "!(document.getElementById('settingsDialog') || {}).open", 10000, 100);
  const sandboxRestored = await waitFor(
    'settings_get to report the original sandbox',
    "window.__TAURI__.core.invoke('settings_get').then(function(view){" +
      'return view && view.sandbox === ' + JSON.stringify(originalSandbox) + ' ? view : null;})',
    15000,
    200
  );
  return {
    original,
    changed,
    savedModel: view.model,
    restored: restored.model,
    sandbox: { original: originalSandbox, saved: sandboxView.sandbox, echoed, asyncEchoed, restored: sandboxRestored.sandbox },
    shotPath
  };
}

/* ----------------------------------------------------------------- usage -- */

async function scenarioUsage() {
  const open = await ev(clickExpr('#settingsBtn'));
  check(open === 'clicked', 'settings button must open the dialog for the usage block');
  await waitFor('settings dialog', "!!(document.getElementById('settingsDialog') || {}).open", 5000, 100);
  const usage = JSON.parse(
    await waitFor(
      'usage summary to render',
      '(function(){var totals=document.getElementById("usageTotals");' +
        'var days=document.getElementById("usageDays");' +
        'if (!totals || !totals.innerText.trim()) return null;' +
        'return JSON.stringify({totals:totals.innerText.replace(/\\n+/g," | "),' +
        'days:days ? days.innerText.replace(/\\n+/g," | ") : "",' +
        'state:(document.getElementById("usageState")||{}).textContent});})()',
      15000,
      150
    )
  );
  await sleep(250);
  const shotPath = await shot('e2e-s4-usage');
  await ev(clickExpr('#settingsCancel'));
  await waitFor('settings dialog to close after usage', "!(document.getElementById('settingsDialog') || {}).open", 5000, 100);
  return { usage, shotPath };
}

/* -------------------------------------------------------------- scenario -- */

async function scenarioTasks() {
  const before = JSON.parse(await ev(PROBE));
  await sendPrompt('请更新任务清单 zeta-todos');
  const done = await waitTurnSettled(before.flowChars, 120000);
  /* The panel defaults to open; make sure it is, without assuming the state. */
  const opened = await ev(
    '(function(){var panel=document.getElementById("taskPanel");' +
      'if(!panel) return "missing";' +
      'if(panel.dataset.open !== "true"){document.getElementById("taskPanelToggle").click();}' +
      'return panel.dataset.open;})()'
  );
  check(opened === 'true', 'the task panel must be open, got ' + opened);
  const panel = JSON.parse(
    await waitFor(
      'task panel rows',
      '(function(){var panel=document.getElementById("taskPanel");' +
        'var rows=document.querySelectorAll("#todosList .task-todo");' +
        'if(!panel || panel.hidden || rows.length < 3) return null;' +
        'var live=document.querySelectorAll("#todosList .task-todo[data-status=\\"in_progress\\"]").length;' +
        'return JSON.stringify({rows:rows.length,live:live,' +
        'count:(document.getElementById("taskPanelCount")||{}).textContent});})()',
      20000,
      150
    )
  );
  await sleep(250);
  const shotPath = await shot('e2e-task-panel');
  check(!done.error, 'the todo turn must not error: ' + JSON.stringify(done));
  check(panel.rows >= 3, 'the panel must list every todo, got ' + panel.rows);
  return { done, panel, shotPath };
}


/* ----------------------------------------------------------------- team -- */

async function scenarioTeam() {
  const before = JSON.parse(await ev(PROBE));
  await sendPrompt('请用团队并行处理这两个子任务');
  const done = await waitTurnSettled(before.flowChars, 180000);
  /* The inspector can be collapsed; the tree must still be reachable. */
  await ev(
    '(function(){var panel=document.getElementById("inspector");' +
      'if(panel && panel.dataset.open !== "true"){document.getElementById("inspectorToggle").click();}' +
      'return "ok";})()'
  );
  const tree = JSON.parse(
    await waitFor(
      'subagent rows in the inspector',
      '(function(){var rows=document.querySelectorAll("#inspectSubagentsList .inspector-subagent");' +
        'if(rows.length < 2) return null;' +
        'var states=Array.prototype.map.call(rows,function(r){return r.dataset.state;});' +
        'var titles=Array.prototype.map.call(rows,function(r){return r.querySelector(".inspector-subagent-title").textContent;});' +
        'return JSON.stringify({rows:rows.length,states:states,titles:titles,' +
        'count:(document.querySelector("#inspectSubagents .inspector-count")||{}).textContent});})()',
      30000,
      150
    )
  );
  await sleep(250);
  const shotPath = await shot('e2e-team');
  check(!done.error, 'the team turn must not error: ' + JSON.stringify(done));
  check(tree.rows >= 2, 'both subagents must be listed, got ' + tree.rows);
  /* Clicking a row opens the child session, which is hidden from the sidebar. */
  const opened = await ev(
    '(function(){var row=document.querySelector("#inspectSubagentsList .inspector-subagent-row");' +
      'if(!row) return "missing";row.click();return "clicked";})()'
  );
  check(opened === 'clicked', 'the subagent row must be clickable, got ' + opened);
  const child = JSON.parse(
    await waitFor(
      'the child session to render',
      '(function(){var title=(document.getElementById("sessionTitle")||{}).textContent;' +
        'var text=(document.getElementById("flow")||{innerText:""}).innerText;' +
        'if(!title || title.indexOf("子任务") < 0) return null;' +
        'if(text.length < 10) return null;' +
        'return JSON.stringify({title:title,flowChars:text.length});})()',
      30000,
      150
    )
  );
  await sleep(250);
  const shotChild = await shot('e2e-team-child');
  return { done, tree, child, shotPath, shotChild };
}

/* ------------------------------------------------------------ workspace -- */

/* 一轮里改了文件：最后一轮下面必须出现「工作区改动」卡片，点开能看到 git 补丁。
   假 provider 的提示词分支会把 e2e-workspace-probe.txt 写出来（未跟踪文件走 --no-index 兜底）。 */
async function scenarioWorkspace() {
  /* 工作区快照的根是会话创建时的 cwd，所以先开一个新会话：这样 cwd 等于进程 cwd
     （跑 e2e 时用 -WorkingDirectory 指向仓库），不依赖数据目录里残留的旧会话。 */
  const fresh = await ev(
    "(function(){var b=document.getElementById('newSessionBtn');if(!b)return 'missing';b.click();return 'clicked';})()"
  );
  check(fresh === 'clicked', 'the workspace scenario needs a fresh session');
  await waitFor(
    'a new draft session',
    "document.getElementById('sessionTitle').textContent === '新会话'",
    15000,
    100
  );
  const before = JSON.parse(await ev(PROBE));
  await sendPrompt('请改文件验证工作区 diff zeta');
  await waitFor('turn to start', RUNNING_EXPR, 30000, 100);
  await waitTurnSettled(before.flowChars);
  const card = await waitFor(
    'the workspace card',
    "!!document.querySelector('section[aria-label=\"工作区改动\"]')",
    30000,
    120
  );
  const rows = await ev(
    "document.querySelectorAll('section[aria-label=\"工作区改动\"] li').length"
  );
  await ev(
    "(function(){var b=document.querySelector('section[aria-label=\"工作区改动\"] li button');" +
      'if(b) b.click();return !!b;})()'
  );
  const diffChars = await waitFor(
    'the diff body',
    "(function(){var li=document.querySelector('section[aria-label=\"工作区改动\"] li[data-open=\"true\"]');" +
      "var pre=li && li.querySelector('pre');return pre ? pre.textContent.length : 0;})()",
    30000,
    150
  );
  await sleep(300);
  const shotPath = await shot('e2e-workspace');
  check(Number(rows) > 0, 'the workspace card must list the changed file, got ' + rows);
  check(Number(diffChars) > 0, 'the diff must render, got ' + diffChars + ' chars');
  return { rows, diffChars, card, shotPath };
}

/* -------------------------------------------------------------- parallel -- */

// 多会话：第一个还在跑时切到新会话提交第二个。两轮必须同时在跑，且各自开到
// 自己的会话文件；侧栏给出运行脉冲，检查器「运行中」列出两行。
async function scenarioParallel() {
  const before = JSON.parse(await ev(PROBE));
  await ev(clickExpr('#newSessionBtn'));
  await sleep(250);
  await sendPrompt('并行任务甲 zeta');
  await waitFor('first turn to start', RUNNING_EXPR, 20000, 100);
  await ev(clickExpr('#newSessionBtn'));
  await sleep(250);
  await sendPrompt('并行任务乙 zeta');
  /* 第一个 turn 还在跑时全局状态本来就是 running，不能拿 pill 当"第二个已开跑"的判据
     （那样会立刻返回，runs 还没变成 2）。直接等检查器的运行中列表出现两行。 */
  await waitFor(
    'the second turn to start',
    "document.querySelectorAll('#inspectRunsList > *').length >= 2",
    20000,
    100
  );
  const peak = JSON.parse(
    await ev(
      'JSON.stringify({runs: document.querySelectorAll(\'#inspectRunsList > *\').length,' +
        ' pulse: document.querySelectorAll(\'#sessionList .session-item[data-running="true"]\').length,' +
        ' sessions: document.querySelectorAll(\'#sessionList .session-item\').length})'
    )
  );
  check(peak.runs >= 2, 'two turns must be running at once, saw ' + peak.runs);
  check(peak.pulse >= 1, 'the sidebar must pulse for a running session, saw ' + peak.pulse);
  await waitFor(
    'both turns to settle',
    "(function(){var pill=document.getElementById('statusPill');" +
      "var runs=document.querySelectorAll('#inspectRunsList > *').length;" +
      "var sessions=document.querySelectorAll('#sessionList .session-item').length;" +
      "if(pill&&pill.dataset.state==='running') return null;" +
      'if(runs!==0) return null;' +
      'if(sessions < ' + (Number(before.sessions) + 2) + ') return null;' +
      "var error=document.getElementById('errorBar');" +
      "if(error&&!error.hidden) return JSON.stringify({error:document.getElementById('errorBarText').textContent});" +
      'return JSON.stringify({runs:runs,sessions:sessions});})()',
    120000,
    250
  );
  const after = JSON.parse(await ev(PROBE));
  await sleep(300);
  const shotPath = await shot('e2e-parallel');
  check(!after.error, 'the parallel turns must not end in an error: ' + JSON.stringify(after));
  check(after.sessions >= Number(before.sessions) + 2, 'both turns must create a session');
  return { peak, before, after, shotPath };
}

const runners = {
  normal: scenarioNormal,
  approval: scenarioApproval,
  abort: scenarioAbort,
  rename: scenarioRename,
  search: scenarioSearch,
  delete: scenarioDelete,
  settings: scenarioSettings,
  usage: scenarioUsage,
  tasks: scenarioTasks,
  team: scenarioTeam,
  question: scenarioQuestion,
  workspace: scenarioWorkspace,
  parallel: scenarioParallel,
};

const results = {};
for (const name of SCENARIOS) {
  const runner = runners[name];
  if (!runner) throw new Error('unknown scenario: ' + name);
  results[name] = await runner();
}

await sleep(300);
const tail = await ev(FLOW + '.slice(-500)');
const pageErrors = cdp.events
  .filter(
    (e) =>
      e.method === 'Runtime.exceptionThrown' ||
      (e.method === 'Log.entryAdded' && e.params.entry.level === 'error') ||
      (e.method === 'Runtime.consoleAPICalled' && e.params.type === 'error')
  )
  .map((e) => JSON.stringify(e.params).slice(0, 400));

console.log(
  JSON.stringify({ scenarios: SCENARIOS, out: OUT, prompt: PROMPT, tail, results, pageErrors }, null, 2)
);
cdp.ws.close();
if (pageErrors.length) process.exitCode = 2;
