/** 预览模式（Mock bridge）的端到端检查：在真实浏览器里打开 `?mock=chat`，
 * 验证界面能启动、假会话能渲染、能发一轮消息、设置里的插件页与定时任务面板都在。
 * 与 e2e.mjs 的分工：那个驱动 Tauri 窗口（真 IPC），这个只测浏览器里的 Mock 分支。
 * 用法：先 `npm run preview -- --port 5181 --strictPort`，再 `node mock-e2e.mjs`。
 */
import { spawn } from "node:child_process";
import { existsSync, mkdirSync, writeFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const DEFAULT_URL = "http://localhost:5181/?mock=chat";
const DEBUG_PORT = 9333;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

const args = process.argv.slice(2);
function argOf(name, fallback) {
  const index = args.indexOf(name);
  return index >= 0 && args[index + 1] ? args[index + 1] : fallback;
}
const url = argOf("--url", DEFAULT_URL);
const outDir = argOf("--out", ".mock-shots");

const EDGE_CANDIDATES = [
  "C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe",
  "C:\\Program Files\\Microsoft\\Edge\\Application\\msedge.exe",
];
const edge = EDGE_CANDIDATES.find((path) => existsSync(path));
if (!edge) {
  console.error("mock-e2e: microsoft edge not found");
  process.exit(2);
}

async function findTarget(attempts = 80) {
  for (let i = 0; i < attempts; i += 1) {
    try {
      const res = await fetch("http://127.0.0.1:" + DEBUG_PORT + "/json/list");
      if (res.ok) {
        const targets = await res.json();
        const page = targets.find((item) => item.type === "page");
        if (page) return page;
      }
    } catch {
      /* 浏览器还没起来。 */
    }
    await sleep(250);
  }
  throw new Error("no page target on port " + DEBUG_PORT);
}

mkdirSync(outDir, { recursive: true });
const profile = join(tmpdir(), "drust-mock-e2e-" + process.pid);
const browser = spawn(edge, [
  "--headless=new",
  "--disable-gpu",
  "--no-first-run",
  "--no-default-browser-check",
  "--remote-debugging-port=" + DEBUG_PORT,
  "--user-data-dir=" + profile,
  "about:blank",
], { stdio: "ignore" });

const errors = [];
let ws;
try {
  const target = await findTarget();
  ws = new WebSocket(target.webSocketDebuggerUrl);
  let nextId = 0;
  const pending = new Map();
  ws.onmessage = (event) => {
    const message = JSON.parse(event.data);
    if (message.id && pending.has(message.id)) {
      pending.get(message.id)(message);
      pending.delete(message.id);
    } else if (message.method === "Runtime.exceptionThrown") {
      const detail = message.params && message.params.exceptionDetails;
      errors.push("exception: " + (detail && detail.text ? detail.text : "unknown"));
    } else if (message.method === "Log.entryAdded") {
      const entry = message.params && message.params.entry;
      if (entry && entry.level === "error") errors.push("log: " + entry.text + " (" + (entry.url || "no url") + ")");
    }
  };
  await new Promise((resolve) => (ws.onopen = resolve));
  const call = (method, params) =>
    new Promise((resolve) => {
      const id = ++nextId;
      pending.set(id, resolve);
      ws.send(JSON.stringify({ id, method, params: params || {} }));
    });
  const evaluate = async (expression) => {
    const result = await call("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true });
    if (result.result && result.result.exceptionDetails) {
      throw new Error("evaluate failed: " + JSON.stringify(result.result.exceptionDetails));
    }
    return result.result && result.result.result ? result.result.result.value : null;
  };
  const shot = async (name) => {
    const image = await call("Page.captureScreenshot", { format: "png" });
    writeFileSync(join(outDir, name + ".png"), Buffer.from(image.result.data, "base64"));
  };

  await call("Runtime.enable");
  await call("Log.enable");
  await call("Page.enable");
  await call("Page.navigate", { url });
  let ready = false;
  for (let i = 0; i < 60; i += 1) {
    ready = await evaluate("!!document.querySelector('#promptInput')").catch(() => false);
    if (ready) break;
    await sleep(250);
  }
  if (!ready) throw new Error("page did not render (is the preview server on " + url + "?)");

  const boot = await evaluate(`(() => ({
    mode: (document.querySelector('#modeBadge') || {}).textContent || '',
    sessions: document.querySelectorAll('#sessionList .session-item').length,
    flowChars: (document.querySelector('#flow') || { innerText: '' }).innerText.length,
  }))()`);
  await shot("mock-boot");

  const send = await evaluate(`(async () => {
    const box = document.querySelector('#promptInput');
    const setter = Object.getOwnPropertyDescriptor(window.HTMLTextAreaElement.prototype, 'value').set;
    setter.call(box, '用一句话说明 mock 分支会做什么');
    box.dispatchEvent(new Event('input', { bubbles: true }));
    document.querySelector('#sendBtn').click();
    const before = document.querySelector('#flow').innerText.length;
    for (let i = 0; i < 40; i += 1) {
      await new Promise((r) => setTimeout(r, 250));
      const state = document.querySelector('#statusPill').dataset.state;
      const now = document.querySelector('#flow').innerText.length;
      if (now > before && state !== 'running') return { before, after: now, state };
    }
    return { before, after: document.querySelector('#flow').innerText.length, state: document.querySelector('#statusPill').dataset.state };
  })()`);
  await shot("mock-turn");

  const settings = await evaluate(`(async () => {
    document.querySelector('#settingsBtn').click();
    await new Promise((r) => setTimeout(r, 1200));
    const section = document.querySelector('#settingsPlugins');
    if (section) section.scrollIntoView({ block: 'center' });
    await new Promise((r) => setTimeout(r, 200));
    return {
      plugins: document.querySelectorAll('.plugin-row').length,
      pluginState: (document.querySelector('#pluginsState') || {}).textContent || '',
      schedules: !!document.querySelector('#scheduleSection'),
      usage: !!document.querySelector('#usageTotals'),
    };
  })()`);
  await shot("mock-settings");

  const report = { url, boot, send, settings, errors };
  writeFileSync(join(outDir, "mock-e2e.json"), JSON.stringify(report, null, 2));
  console.log(JSON.stringify(report, null, 2));
  const ok =
    String(boot.mode).includes("Mock") &&
    boot.flowChars > 0 &&
    send.after > send.before &&
    settings.plugins > 0 &&
    settings.schedules &&
    errors.length === 0;
  process.exitCode = ok ? 0 : 1;
} catch (error) {
  console.error("mock-e2e failed:", error && error.message ? error.message : error);
  process.exitCode = 1;
} finally {
  if (ws) ws.close();
  browser.kill();
  await sleep(300);
  try { rmSync(profile, { recursive: true, force: true }); } catch { /* 临时目录删不掉不影响结果。 */ }
}
