# DeepRusting Desktop (Tauri v2)

The desktop window is a thin Tauri shell around the React front end in `ui/`
(Vite 8 + React 19 + TypeScript, assets bundled into `ui/dist`). This directory
is an **independent Cargo workspace** (its own
`Cargo.toml`/`Cargo.lock` and `target/`), so always build it from inside
`apps/desktop`; `cargo build -p drust-desktop` from the repository root does
not apply here.

## Build and run

```powershell
cd apps/desktop/ui
npm install            # already installed here; node_modules is not committed
npm run build          # tsc -b && vite build -> ui/dist

cd ..
cargo build            # debug binary: target/debug/drust-desktop.exe
cargo clippy --offline --all-targets -- -D warnings
```

`frontendDist` in `tauri.conf.json` points at **`ui/dist`**, which Tauri
**embeds at compile time**. Editing `ui/src/**` alone does not change the
window: run `npm run build`, then `cargo build` (touch `src/lib.rs` or
`cargo clean -p drust-desktop` if the binary was not rebuilt). On Windows,
stop a running `drust-desktop.exe` first or the linker cannot replace it
("failed to remove file ...").

`npm run typecheck` / `npm run dev` (Vite on port 5273) are available for
front-end work; the dev server talks to the same bridge mock in a browser.

Data directory: `DRUST_HOME` when set, otherwise the platform default used by
`drust_session`. Settings live in `<data_dir>/settings.json` and are editable
from the in-app settings dialog. Values supplied through `DRUST_BASE_URL`,
`DRUST_MODEL` and `DRUST_API_KEY` win over the settings file; the dialog marks
those rows with a "环境变量" badge, and saving the dialog does not overwrite the
environment.

Tauri commands (all `Result<_, String>`): `settings_get`, `settings_set`,
`session_list`, `session_load`, `session_delete`, `session_rename`,
`usage_summary`, `session_search`, `turn_submit` (streams through a
`Channel`), `turn_abort`, `turn_status`, `approval_decide`, and the window
chrome `window_control`, `window_is_maximized`, `window_start_drag`.

## Window and look

The window is frameless and transparent (`decorations: false`,
`transparent: true`, `theme: "Dark"`, `backgroundColor: "#07080A"`). The page
draws its own 12 px rounded shell with a 1 px border, so the desktop shows
through the corners; `html.window-maximized` removes the radius when
maximized. Dragging uses `data-tauri-drag-region` on the topbar plus
`window_start_drag`; double-clicking an empty part of the topbar toggles
maximize; the minimize/maximize/close buttons are drawn in HTML and call
`window_control` / `window_is_maximized`.

The visual language follows SglyBot: monochrome dark surfaces (`#0a0b0d` base,
`surface-1/2/3` steps), 1 px low-contrast borders, 13 px Inter, a 204 px
sidebar with a 10 px uppercase `WORKSPACE` label, a 48 px topbar and a 30 px
status bar. `ui/src/styles/tokens.css` is a self-contained `--dr-*` palette
(the DSH `--dsw-alias-*` layer is gone); light mode mirrors the same variables.

Typography is one ladder, not ad-hoc sizes. `ui/src/styles/fonts.css` bundles the latin
subset of **Inter Variable** and **JetBrains Mono Variable** (copied out of the
`@fontsource-variable` packages by `npm run fonts`; ~90 KB instead of ~700 KB of all
subsets). Those files are latin-only, so CJK falls through to **Noto Sans SC**, which
ships with Windows and is listed *before* `Microsoft YaHei UI` — YaHei used to win for
latin text too, and its numerals are what made the UI look inconsistent. `base.css`
defines the ladder (`--dr-fs-micro` 9.5 → `--dr-fs-display` 19, plus `--dr-ws-caps` /
`--dr-ws-tight`) and every `font-size` in `app.css` references it; digits are
`tabular-nums` everywhere so counters in the status bar and inspector line up.

`icons/` holds the monoline mark (A variant: ring with a 26° gap at the top
right, one slash from bottom-left to top-right) as `mark.svg` for the in-app
20 px logo, plus tile versions `icon.svg` / `icon.png` (1024²), the sized PNGs
and a 7-frame `icon.ico` (16/24/32/48/64/128/256). Run
`python icons/build-icons.py` to regenerate every artifact from one geometry.

Approvals: with 「执行命令前需要确认」 enabled (default) the loop runs with
`ApprovalPolicy::Ask` and a `TauriApprover`. A tool that declares
`requires_approval` (currently `shell`) emits `approval-requested`; the dialog
answers through `approval_decide`. Esc, the 300 s timeout and a lost front end
all mean **deny** — fail-closed. This needs `capabilities/default.json`
(`core:event:default`), otherwise the webview cannot subscribe to the event.

Task panel: the composer footer renders the `todos` and `deliverables`
projections from `session_load` (`projections` map); it hides itself when both
are empty and refreshes after every turn.

## The transcript

The conversation is grouped by **turn** (`ui/src/components/transcript/{Flow,Turn,Step}.tsx`).
`Flow` splits the block list at every user message; anything before the first user message
renders as a preamble. Each turn has a clickable `.turn-head` showing its state
(`正在处理` / `已中止` / `已处理 N 步`), the number of tool calls, the turn duration and the
token usage; clicking it collapses the turn (`.turn-body` goes to zero height, the chevron
rotates -90°). Turns start expanded — the e2e harness waits for `#flow`'s `innerText` to grow,
so auto-collapsing would break it.

Inside a turn every block is one step: a `<li class="step">` with a numbered rail on the left.
An assistant step renders reasoning (collapsed by default, with its duration) → tool cards
(a single call renders directly, two or more get a `工具调用 ×N` header) → markdown → usage
pills. Standalone tool/system/compaction blocks each take a step too, and a failed tool step
marks its number red (`data-step-state="warn"`).

When the inspector is visible the transcript reserves a gutter for it:
`.app[data-inspector-visible='true'] .scroll { padding-right: 316px }` plus
`.flow { width: auto; box-sizing: border-box }`. The second rule is required because `.flow`
is a content-box element with `width: 100%`, which otherwise ignores the padding and slides
under the floating card.

## The inspector panel

A floating panel on the right of the conversation (`#inspector`, 300 px,
`position: absolute` so it never narrows the transcript). It is toggled by the
panel button in the topbar or **Ctrl+J**, and the choice is remembered in
`localStorage["dr.inspector"]`.

It **only appears when it has something to say**: `open && (hasEnv || hasSession
|| hasJobs || hasSubagents)`, and each of its four sections is rendered
conditionally. Every section is a collapsible row (`<button class="inspector-heading">`
with a chevron, a right-aligned value and a count badge); all four start expanded:

* **环境** — header shows the working directory (click it to copy), body has
  model, endpoint, data directory, execution mode (`shell 调用需确认` when
  approval is on) and shell (`Tauri` / `Mock`).
* **会话** — turn status, session id, message count, tool calls, last context
  usage (`输入 … · 输出 …`, `—` when unknown), todo progress.
* **子智能体** — one row per `projections.tasks` entry (title, short session id,
  `运行中` / `已完成` / `失败` / `已取消`, plus the handoff note and result);
  the count badge is the number of delegation rows in this run. Clicking a row
  opens that child session in the transcript; children never show up in the
  sidebar, so this is the way back into the delegation tree.
* **后台任务** — tools still running (spinner, live duration) and the four most
  recent finished calls with state (`完成` / `失败 N ms`).

The panel is capped so it never covers the composer:
`max-height: calc(100% - topbar - statusbar - 140px)`, and the body scrolls.
The first three sections come from the same in-memory blocks as the transcript,
so the panel never issues its own IPC calls; clicking a value copies it. The
子智能体 section reads the `tasks` projection from the last `session_load`.

## The task panel

Above the composer there is exactly one compact panel (`#taskPanel`), and it
carries only two things:

* **待办** — the `todos` projection, one row per item with a three-state mark
  (`completed` / `in_progress` / `pending`) and a `完成数/总数` meta.
* **目标** — the `goal` projection when the log has one: the objective text plus
  `进行中 · 第 N 轮` (or `已暂停` / `受阻` / `已完成`).

Deliverables and subagents deliberately live in the inspector instead, so the
input area stays a text field rather than a dashboard. The panel hides itself
when both lists are empty.

## The page without Tauri

The built bundle in `ui/dist` is a plain static page (`base: "./"`) and can be
opened directly with `file://`. In that mode the bridge falls back to an
in-memory mock store; use
`file:///.../apps/desktop/ui/dist/index.html?mock=chat` to start with sample
messages. The mock implements every command the Tauri bridge exposes, so the
stop button, settings editing, rename/delete, usage summary and search all work
offline.

## Local fake provider

`fake-provider.mjs` is a dependency-free OpenAI-compatible SSE server used by
the e2e run when no real endpoint is available:

```powershell
node fake-provider.mjs --port 8123 --delay-ms 800 --tools
```

* `--delay-ms` spaces the streamed frames so the stop button can be tested
  mid-turn.
* `--tools` answers the first step with a `list_dir` tool call and the
  follow-up (a request whose last message is `role: "tool"`) with text. The
  prompt chooses the tool: "任务清单/todo" returns a `todo_write` call with
  three todos, "审批/命令/shell" returns a `shell` call (an approval
  prompt), "团队/team" returns a `team` call with two subagent tasks, and
  anything else a `list_dir` call. Each subagent gets its own child session
  and the parent turn writes `task.state` / `task.handoff` /
  `task.handoff.result` for every one of them.

  It is optional: the loop polls the cancel token every `CANCEL_POLL` (100 ms)
  while waiting for provider events, so a stalled text-only turn stops too, and
  any text that already arrived is still recorded (`finish_reason = "aborted"`).
* `GET /v1/models` answers with a `fake-chat` model, so the app can probe it.

Point the app at it with `<data_dir>/settings.json` (write UTF-8 **without a
BOM**; PowerShell 5.1's `Set-Content -Encoding utf8` adds one and the app will
ignore the file):

```json
{"baseUrl":"http://127.0.0.1:8123/v1","model":"fake-chat"}
```

## End-to-end checks over CDP

Synthetic mouse/keyboard input does not reach a WebView2, so `e2e.mjs` drives
the real DOM through the Chrome DevTools Protocol. Steps:

```powershell
# 1. provider
node fake-provider.mjs --port 8123 --delay-ms 800 --tools     # separate shell

# 2. throwaway data directory (UTF-8, no BOM)
$dir = "$PWD\.e2e-data"
New-Item -ItemType Directory -Force $dir | Out-Null
[System.IO.File]::WriteAllText("$dir\settings.json",
  '{"baseUrl":"http://127.0.0.1:8123/v1","model":"fake-chat"}',
  (New-Object System.Text.UTF8Encoding($false)))

# 3. app with CDP enabled
$env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS = '--remote-debugging-port=9222'
$env:DRUST_HOME = $dir
Start-Process target\debug\drust-desktop.exe -RedirectStandardError app-e2e.log

# 4. checks (all scenarios, screenshots into ./shots)
node e2e.mjs
node e2e.mjs --scenario normal,abort --out D:/tmp/shots
```

Scenarios: `normal`, `approval`, `abort`, `rename`, `search`, `delete`,
`settings`, `usage`, `tasks` (default: all except `delete`, which wipes the
session it just created).
Assertions worth knowing:

* `approval` waits for `#approvalDialog.open` on a `shell` call, screenshots
  it, denies it, and requires the turn to finish anyway with the rejection
  recorded.
* `abort` sends a prompt, waits about 800 ms, clicks `#stopBtn`, requires the
  UI to leave the running state and show "已停止", then reads the persisted
  session log and requires the `run.finished` event to be
  `{"status":"cancelled","reason":{"kind":"aborted","by":"user"}}`. It then
  sends a second turn to prove the single-turn slot was released.
* `settings` changes the model in the dialog, calls `settings_get` through the
  Tauri IPC to confirm the new value was applied, then restores the original
  model.
* `search` types a query, waits for `#searchResults .search-hit`, checks the
  `<mark>` highlighting, and opens the first hit.
* `delete` first requires an unknown id to fail with "unknown session" and a
  live `<id>.jsonl.lock` to fail with "session is being written", then deletes
  the open session through the sidebar action + confirmation dialog and
  requires the sidebar, the conversation area and the file on disk to be gone.
* `usage` waits for the accumulated usage block in the settings dialog.
* `tasks` sends a prompt that produces `todo_write`, opens the task panel
  (`#taskPanel[data-open="true"]`) and requires at least three todos across
  the three states.

Each run writes `e2e-normal.png`, `e2e-approval.png`, `e2e-approval-deny.png`,
`e2e-d1-abort.png`, `e2e-d3-rename.png`, `e2e-l3-search.png`,
`e2e-d2-settings.png`, `e2e-s4-usage.png`, `e2e-task-panel.png`, `e2e-team.png`
and `e2e-team-child.png` into `--out` (default `apps/desktop/shots`). The
`team` scenario drives a real `team` tool call, asserts that both subagent rows
appear in the inspector, and clicks one to open the child session.
`e2e-turns.png` is captured separately (collapse the first turn by hand). The
checked-in `shots/e2e-*.png` were captured from the release binary with exactly
these scenarios.
Additional flags: `--port` (CDP
port, default 9222), `--prompt`, `--data-dir` (default `$env:DRUST_HOME` or
`apps/desktop/.e2e-data`; used to read the persisted event log).

Clean up afterwards: stop `drust-desktop` and the provider, then remove
`.e2e-data` and `app-e2e.log`.
