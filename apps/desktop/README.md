# DeepRusting Desktop (Tauri v2)

The desktop window is a thin Tauri shell around the zero-build static page in
`web/`. This directory is an **independent Cargo workspace** (its own
`Cargo.toml`/`Cargo.lock` and `target/`), so always build it from inside
`apps/desktop`; `cargo build -p drust-desktop` from the repository root does
not apply here.

## Build and run

```powershell
cd apps/desktop
cargo build            # debug binary: target/debug/drust-desktop.exe
cargo clippy --offline --all-targets -- -D warnings
```

The page in `web/` is **embedded at compile time** (`frontendDist = "web"`
in `tauri.conf.json`). Editing CSS/JS alone does not trigger a rebuild: touch
`src/lib.rs` (or `cargo clean -p drust-desktop`) before `cargo build` when
you need the new assets inside the window. On Windows, stop a running
`drust-desktop.exe` first or the linker cannot replace it ("failed to remove
file ...").

Data directory: `DRUST_HOME` when set, otherwise the platform default used by
`drust_session`. Settings live in `<data_dir>/settings.json` and are editable
from the in-app settings dialog. Values supplied through `DRUST_BASE_URL`,
`DRUST_MODEL` and `DRUST_API_KEY` win over the settings file; the dialog marks
those rows with a "环境变量" badge, and saving the dialog does not overwrite the
environment.

Tauri commands (all `Result<_, String>`): `settings_get`, `settings_set`,
`session_list`, `session_load`, `session_delete`, `session_rename`,
`usage_summary`, `session_search`, `turn_submit` (streams through a
`Channel`), `turn_abort`, `turn_status`, `approval_decide`.

Approvals: with 「执行命令前需要确认」 enabled (default) the loop runs with
`ApprovalPolicy::Ask` and a `TauriApprover`. A tool that declares
`requires_approval` (currently `shell`) emits `approval-requested`; the dialog
answers through `approval_decide`. Esc, the 300 s timeout and a lost front end
all mean **deny** — fail-closed. This needs `capabilities/default.json`
(`core:event:default`), otherwise the webview cannot subscribe to the event.

Task panel: the composer footer renders the `todos` and `deliverables`
projections from `session_load` (`projections` map); it hides itself when both
are empty and refreshes after every turn.

## The page without Tauri

`web/` is a plain static page and can be opened directly with `file://`. In
that mode `bridge.js` falls back to an in-memory mock store; use
`file:///.../apps/desktop/web/index.html?mock=chat` to start with sample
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
  follow-up (a request whose last message is `role: "tool"`) with text.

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

Scenarios: `normal`, `abort`, `rename`, `search`, `delete`, `settings`, `usage`
(approval and task-panel screenshots were captured with dedicated throwaway
providers; `e2e.mjs` itself covers the seven above)
(default: all except `delete`, which wipes the session it just created).
Assertions worth knowing:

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

Each run writes `e2e-normal.png`, `e2e-d1-abort.png`, `e2e-d3-rename.png`,
`e2e-l3-search.png`, `e2e-d2-settings.png` and `e2e-s4-usage.png` into
`--out` (default `apps/desktop/shots`). The checked-in `shots/e2e-*.png` were
captured from the release binary with exactly these scenarios (plus
`e2e-approval*.png` and `e2e-task-panel.png` from dedicated throwaway providers).
Additional flags: `--port` (CDP
port, default 9222), `--prompt`, `--data-dir` (default `$env:DRUST_HOME` or
`apps/desktop/.e2e-data`; used to read the persisted event log).

Clean up afterwards: stop `drust-desktop` and the provider, then remove
`.e2e-data` and `app-e2e.log`.
