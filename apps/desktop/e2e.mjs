import { writeFileSync } from 'node:fs';

const PORT = Number(process.env.CDP_PORT || 9222);
const PROMPT = process.argv[2] || 'list the files in this directory, then summarize in one line';
const OUT = process.argv[3] || 'D:/Code/deeprusting/apps/desktop/e2e';
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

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

async function ev(expr) {
  const out = await cdp.send('Runtime.evaluate', { expression: expr, returnByValue: true, awaitPromise: true });
  if (out.exceptionDetails) throw new Error('evaluate failed: ' + JSON.stringify(out.exceptionDetails.text || out.exceptionDetails));
  return out.result.value;
}

async function shot(name) {
  const out = await cdp.send('Page.captureScreenshot', { format: 'png' });
  const path = OUT + '-' + name + '.png';
  writeFileSync(path, Buffer.from(out.data, 'base64'));
  return path;
}

const probe = 'JSON.stringify({mode: (document.getElementById("modeBadge")||{}).textContent, title: (document.getElementById("sessionTitle")||{}).textContent, model: (document.getElementById("modelChip")||{}).textContent, status: (document.getElementById("statusLabel")||{}).textContent, state: (document.getElementById("statusPill")||{dataset:{}}).dataset.state, tokens: (document.getElementById("tokenCount")||{}).textContent, error: (document.getElementById("errorBar") && !document.getElementById("errorBar").hidden) ? document.getElementById("errorBarText").textContent : null, flowChars: (document.getElementById("flow")||{innerText:""}).innerText.length, sessions: document.querySelectorAll("#sessionList .session-item").length})';

const before = JSON.parse(await ev(probe));
await shot('1-boot');

const setPrompt = '(function(){var t=document.getElementById("promptInput");var d=Object.getOwnPropertyDescriptor(window.HTMLTextAreaElement.prototype,"value");d.set.call(t,' + JSON.stringify(PROMPT) + ');t.dispatchEvent(new Event("input",{bubbles:true}));t.focus();return t.value;})()';
const typed = await ev(setPrompt);
await shot('2-typed');
const clicked = await ev('(function(){var b=document.getElementById("sendBtn");if(!b) return "no-button";if(b.disabled) return "disabled";b.click();return "clicked";})()');

let mid = null;
let done = null;
const started = Date.now();
for (let i = 0; i < 240; i += 1) {
  await sleep(500);
  const now = JSON.parse(await ev(probe));
  if (!mid && now.state === 'running') {
    mid = now;
    await shot('3-running');
  }
  if (now.state !== 'running' && (now.flowChars > before.flowChars || now.error)) {
    done = now;
    break;
  }
}
await sleep(1200);
done = done || JSON.parse(await ev(probe));
await shot('4-done');

const settingsDialogOpen = await ev('(function(){document.getElementById("settingsBtn").click();var d=document.getElementById("settingsDialog");return !!(d && d.open);})()');
await sleep(400);
const settings = JSON.parse(await ev('JSON.stringify({dir:(document.getElementById("setDataDir")||{}).textContent, baseUrl:(document.getElementById("setBaseUrl")||{}).textContent, model:(document.getElementById("setModel")||{}).textContent, apiKey:(document.getElementById("setApiKey")||{}).textContent, note:(document.getElementById("settingsNote")||{}).textContent})'));
await shot('5-settings');
await ev('(function(){var c=document.getElementById("settingsClose");if(c) c.click();return true;})()');

const tail = await ev('(document.getElementById("flow")||{innerText:""}).innerText.slice(-700)');
const errors = cdp.events
  .filter((e) => e.method === 'Runtime.exceptionThrown' || (e.method === 'Log.entryAdded' && e.params.entry.level === 'error') || (e.method === 'Runtime.consoleAPICalled' && e.params.type === 'error'))
  .map((e) => JSON.stringify(e.params).slice(0, 400));

const report = { prompt: PROMPT, typed, clicked, elapsedMs: Date.now() - started, before, mid, done, settingsDialogOpen, settings, tail, errors };
console.log(JSON.stringify(report, null, 2));
cdp.ws.close();
