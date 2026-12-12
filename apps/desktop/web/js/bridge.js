/* DeepRusting — bridge layer.
 * One interface, two implementations:
 *   - tauri: window.__TAURI__.core.invoke / Channel (real desktop runtime)
 *   - mock:  in-memory sessions + timer-driven event stream (file:// preview)
 * app.js talks only to this interface, never to window.__TAURI__ itself.
 *
 * Interface:
 *   kind                 'tauri' | 'mock'
 *   label                human readable source name
 *   settingsGet()        -> { dataDir, baseUrl, model, apiKeySet }
 *   sessionList()        -> [{ id, title, createdAt, messageCount, lastSeq }]
 *   sessionLoad(id)      -> { id, title, cwd, createdAt, lastSeq, messages,
 *                             compactions? }   (compactions is mock-only sugar)
 *   newSession()         -> draft session object (id starts with 'draft-')
 *   pickInitialSession(sessions) -> id | null
 *   turnSubmit(sessionId, prompt, onEvent) -> Promise<{sessionId, runId, status, finalText}>
 *   turnAbort()          -> Promise<{aborted: boolean}>
 *   settingsSet(patch)   -> Promise<settingsView>  (only provided keys change)
 *   sessionDelete(id)    -> Promise<boolean>
 *   sessionRename(id, title) -> Promise<boolean>
 *   usageSummary()       -> Promise<UsageSummary>  (snake_case, telemetry shape)
 *   sessionSearch(query, limit) -> Promise<SearchResults> (snake_case)
 *   decideApproval(approvalId, allowed) -> Promise<boolean> (true = a pending
 *                       request was resolved; false = it already timed out)
 *   onApprovalRequested(handler) -> Promise<unlistenFn>; handler receives
 *                       { approvalId, toolName, arguments, reason }
 *
 * Approval is fail-closed: if nobody answers before the backend timeout the
 * tool call is refused. The mock bridge therefore auto-denies (there is no
 * real shell tool to approve in the preview), and app.js simply never shows
 * the dialog there.
 */
(function (global) {
  'use strict';

  var DR = (global.DR = global.DR || {});
  var BT3 = String.fromCharCode(96, 96, 96);
  var BT1 = String.fromCharCode(96);

  function q(text) {
    return BT1 + text + BT1;
  }

  function fence(lang, body) {
    if (Object.prototype.toString.call(body) === '[object Array]') body = body.join('\n');
    return BT3 + lang + '\n' + body + '\n' + BT3;
  }

  /* ------------------------------------------------------------ tauri -- */

  function createTauriBridge(invoke, Channel) {
    return {
      kind: 'tauri',
      label: 'Tauri IPC',

      settingsGet: function () {
        return invoke('settings_get');
      },

      sessionList: function () {
        return invoke('session_list').then(function (list) {
          return Array.isArray(list) ? list : [];
        });
      },

      sessionLoad: function (sessionId) {
        return invoke('session_load', { sessionId: sessionId });
      },

      newSession: function () {
        return Promise.resolve(draftSession('draft-' + Date.now()));
      },

      pickInitialSession: function (sessions) {
        return sessions && sessions.length ? sessions[0].id : null;
      },

      turnSubmit: function (sessionId, prompt, onEvent) {
        var channel = new Channel();
        channel.onmessage = function (event) {
          if (!event || typeof event.type !== 'string') return;
          onEvent(event);
        };
        return invoke('turn_submit', { sessionId: sessionId, prompt: prompt, onEvent: channel })
          .then(function (result) {
            return result || {};
          });
      },

      turnAbort: function () {
        return invoke('turn_abort').then(function (result) {
          return { aborted: !!(result && result.aborted !== false) };
        });
      },

      settingsSet: function (patch) {
        var args = {};
        if (patch.baseUrl !== undefined) args.baseUrl = patch.baseUrl;
        if (patch.model !== undefined) args.model = patch.model;
        if (patch.apiKey !== undefined) args.apiKey = patch.apiKey;
        if (patch.system !== undefined) args.system = patch.system;
        if (patch.askShell !== undefined) args.askShell = patch.askShell;
        return invoke('settings_set', args);
      },

      decideApproval: function (approvalId, allowed) {
        return invoke('approval_decide', { approvalId: approvalId, allowed: !!allowed }).then(
          function (found) {
            return !!found;
          }
        );
      },

      onApprovalRequested: function (handler) {
        var tauri = global.__TAURI__;
        if (!tauri || !tauri.event || typeof tauri.event.listen !== 'function') {
          return Promise.resolve(function () {});
        }
        return tauri.event
          .listen('approval-requested', function (event) {
            if (!event || !event.payload) return;
            handler(event.payload);
          })
          .catch(function () {
            return function () {};
          });
      },

      sessionDelete: function (sessionId) {
        return invoke('session_delete', { sessionId: sessionId });
      },

      sessionRename: function (sessionId, title) {
        return invoke('session_rename', { sessionId: sessionId, title: title });
      },

      usageSummary: function () {
        return invoke('usage_summary');
      },

      sessionSearch: function (query, limit) {
        var args = { query: query };
        if (limit != null) args.limit = limit;
        return invoke('session_search', args);
      },

      windowControl: function (action) {
        return invoke('window_control', { action: action });
      },

      windowIsMaximized: function () {
        return invoke('window_is_maximized').catch(function () {
          return false;
        });
      },

      windowStartDrag: function () {
        return invoke('window_start_drag').catch(function () {});
      }
    };
  }

  function draftSession(id) {
    return {
      id: id || 'draft-' + Date.now(),
      title: null,
      cwd: '',
      createdAt: Math.floor(Date.now() / 1000),
      messageCount: 0,
      lastSeq: 0,
      draft: true
    };
  }

  /* ------------------------------------------------------------- mock -- */

  function mockNowSeconds() {
    return Math.floor(Date.now() / 1000);
  }

  function buildMockStore() {
    var base = mockNowSeconds();
    var sessions = [];
    var messages = {};

    function record(id, list) {
      messages[id] = list;
      var last = list.length ? list[list.length - 1] : null;
      sessions.push({
        id: id,
        title: list.length ? list[0].text.slice(0, 24) : null,
        createdAt: list.length ? list[0].createdAt : base - 3600,
        messageCount: list.length,
        lastSeq: last ? last.seq : 0,
        cwd: 'D:/Code/deeprusting'
      });
    }

    var empty = [];
    record('mock-empty', empty);
    sessions[0].title = null;
    sessions[0].createdAt = base - 120;

    var chat = [
      {
        role: 'user',
        text: '我在 apps/desktop/src/commands.rs 里加了 ' + q('session_list') + '，前端 invoke 一直报 command not found。是我漏了什么？',
        createdAt: base - 26 * 3600
      },
      {
        role: 'assistant',
        reasoning: '先按常见顺序排查：注册、命名转换、初始化开关。不要一上来就怀疑路由层。',
        text: [
          '先排查三件事：命令是否注册进 ' + q('invoke_handler') + '、参数名是否和前端一致、以及页面里是否真的拿到了 ' + q('core.invoke') + '。',
          '',
          '按这个顺序看：',
          '',
          '1. **注册**：' + q('tauri::generate_handler!') + ' 里必须出现命令名，拼错一个字母就只会得到 not found。',
          '2. **命名**：Tauri 默认做 camelCase 转换，' + q('sessionId') + ' 对应 Rust 侧的 ' + q('session_id') + '。',
          '3. **初始化**：' + q('tauri.conf.json') + ' 需要 ' + q('withGlobalTauri: true') + '，否则 ' + q('window.__TAURI__') + ' 是 undefined。',
          '',
          '一个能跑通的最小写法：',
          '',
          fence('rust', [
            '#[tauri::command]',
            'async fn session_list(state: State<\u0027_, AppState>) -> Result<Vec<SessionSummary>, String> {',
            '    state.sessions.list().map_err(|e| e.to_string())',
            '}'
          ]),
          '',
          '把它加进 ' + q('generate_handler!') + '，重启 dev 进程即可。'
        ].join('\n'),
        createdAt: base - 26 * 3600 + 20,
        usage: { inputTokens: 1180, outputTokens: 342 },
        durationMs: 4400
      },
      {
        role: 'user',
        text: '那 ' + q('Channel') + ' 的事件顺序呢？会不会和 ' + q('turn_submit') + ' 的返回值打架？',
        createdAt: base - 25 * 3600
      },
      {
        role: 'assistant',
        text: '先看一眼现在的实现，再回答顺序问题。',
        toolCalls: [
          {
            id: 'call-read-1',
            name: 'read_file',
            arguments: '{"path":"apps/desktop/src/commands.rs","offset":1,"limit":40}'
          },
          {
            id: 'call-grep-1',
            name: 'grep',
            arguments: '{"pattern":"Channel<","path":"crates/"}'
          }
        ],
        createdAt: base - 25 * 3600 + 12
      },
      {
        role: 'tool',
        toolCallId: 'call-read-1',
        text: [
          '  1  use tauri::ipc::Channel;',
          '  2  use tauri::State;',
          '  3',
          '  4  #[tauri::command]',
          '  5  pub async fn turn_submit(',
          '  6      state: State<\u0027_, AppState>,',
          '  7      session_id: String,',
          '  8      prompt: String,',
          '  9      on_event: Channel<TurnEvent>,',
          ' 10  ) -> Result<TurnResult, String> {',
          ' 11      state.agent.run(session_id, prompt, on_event).await',
          ' 12  }'
        ].join('\n'),
        isError: false,
        createdAt: base - 25 * 3600 + 14
      },
      {
        role: 'tool',
        toolCallId: 'call-grep-1',
        text: 'crates/deeprusting-core/src/agent/event.rs:42: pub fn channel(&self) -> Channel<TurnEvent> {\ncrates/deeprusting-core/src/agent/event.rs:58: type EventSink = Channel<TurnEvent>;',
        isError: false,
        createdAt: base - 25 * 3600 + 15
      },
      {
        role: 'assistant',
        reasoning: '确认了 channel 是单向有界队列，turn_submit 的 future 在回合结束时才 resolve，两者不冲突。',
        text: [
          '不会打架，但要按事件流建模：',
          '',
          '- ' + q('turn_started') + ' 一定先到，' + q('turn_finished') + ' 一定最后到，中间的事件顺序就是模型产出的顺序。',
          '- ' + q('turn_submit') + ' 返回的 Promise 在回合结束后才 resolve，它的 ' + q('finalText') + ' 是兜底用的，不是用来驱动 UI 的。',
          '- 只以事件为准更新界面，Promise 只用来处理传输层异常。',
          '',
          '所以建议是：**事件流负责渲染，返回值负责收尾**。'
        ].join('\n'),
        createdAt: base - 25 * 3600 + 40,
        usage: { inputTokens: 2043, outputTokens: 168 },
        durationMs: 2900
      },
      {
        role: 'user',
        text: '继续。顺便把 abort 的交互也补上。',
        createdAt: base - 24 * 3600
      },
      {
        role: 'assistant',
        reasoning: '中止要两边配合：前端进入 aborting 并禁用输入，后端在被取消时补发 turn_finished，否则前端会一直转圈。',
        text: [
          '中止要从两个方向同时做，否则会留下半截流：',
          '',
          '1. 前端：发送按钮切成「停止」，调用 ' + q('turn_abort') + '，本地进入 aborting 状态，直到收到 ' + q('turn_finished') + ' 且 ' + q("reason.kind === 'aborted'") + ' 才复位。',
          '2. Rust：' + q('turn_abort') + ' 里把本次 run 的取消令牌置位，流循环在下一个 ' + q('select!') + ' 分支退出，并补发一条 ' + q('turn_finished') + '。',
          '',
          fence('js', [
            'async function submit(prompt) {',
            '  const ch = new Channel();',
            '  ch.onmessage = (ev) => handleTurnEvent(ev);',
            '  return invoke("turn_submit", { sessionId, prompt, onEvent: ch });',
            '}'
          ]),
          '',
          '注意 ' + q('onEvent') + ' 必须是真正的 ' + q('Channel') + ' 实例，传函数会被序列化失败。'
        ].join('\n'),
        createdAt: base - 24 * 3600 + 30,
        usage: { inputTokens: 2410, outputTokens: 296 },
        durationMs: 3600
      }
    ];

    chat.forEach(function (message, index) {
      message.seq = index + 1;
    });
    record('mock-chat', chat);
    sessions[1].title = 'Tauri 命令没有被调用';

    return {
      sessions: sessions,
      messages: messages,
      compactions: {
        'mock-chat': [{ id: 'cmp-1', covered: 9, summaryTokens: 1843, afterSeq: 6 }]
      }
    };
  }

  function createMockBridge() {
    var store = buildMockStore();
    var active = null;
    var runCounter = 0;
    var seqCounter = 1000;

    /* mock settings mirror the shape of the Rust SettingsView, including the
     * "came from the environment" flags so the preview shows the same UI. */
    var settings = {
      dataDir: 'C:\\Users\\you\\.deeprusting',
      baseUrl: 'https://api.deepseek.com',
      model: 'deepseek-chat',
      apiKeySet: true,
      system: '',
      askShell: true,
      baseUrlFromEnv: false,
      modelFromEnv: false
    };

    function settingsCopy() {
      return {
        dataDir: settings.dataDir,
        baseUrl: settings.baseUrl,
        model: settings.model,
        apiKeySet: settings.apiKeySet,
        system: settings.system,
        askShell: settings.askShell,
        baseUrlFromEnv: settings.baseUrlFromEnv,
        modelFromEnv: settings.modelFromEnv
      };
    }

    function mockSnippet(text, query) {
      var lower = String(text || '').toLowerCase();
      var at = lower.indexOf(query.toLowerCase());
      if (at < 0) return String(text || '').slice(0, 90);
      var from = Math.max(0, at - 40);
      var to = Math.min(text.length, at + query.length + 40);
      return (from > 0 ? '…' : '') + text.slice(from, to) + (to < text.length ? '…' : '');
    }

    function mockDay(offsetDays) {
      var date = new Date(Date.now() - offsetDays * 86400000);
      return date.toISOString().slice(0, 10);
    }

    function findSession(id) {
      for (var i = 0; i < store.sessions.length; i += 1) {
        if (store.sessions[i].id === id) return store.sessions[i];
      }
      return null;
    }

    function ensureSession(id) {
      var found = findSession(id);
      if (found) return found;
      var session = draftSession(id);
      session.cwd = 'D:/Code/deeprusting';
      store.sessions.unshift(session);
      if (!store.messages[id]) store.messages[id] = [];
      return session;
    }

    function pushMessage(sessionId, message) {
      var session = ensureSession(sessionId);
      var list = store.messages[sessionId] || (store.messages[sessionId] = []);
      seqCounter += 1;
      message.seq = seqCounter;
      list.push(message);
      session.messageCount = list.length;
      session.lastSeq = seqCounter;
      if (!session.title) {
        var firstUser = null;
        for (var i = 0; i < list.length; i += 1) {
          if (list[i].role === 'user') {
            firstUser = list[i];
            break;
          }
        }
        if (firstUser) session.title = firstUser.text.slice(0, 24);
      }
      return session;
    }

    function chunks(text, size) {
      var out = [];
      var chars = String(text).split('');
      var step = size || 4;
      for (var i = 0; i < chars.length; i += step) {
        out.push(chars.slice(i, i + step).join(''));
      }
      return out;
    }

    function buildReply(prompt) {
      var trimmed = String(prompt || '').replace(/\s+/g, ' ').trim();
      var short = trimmed.length > 24 ? trimmed.slice(0, 24) + '……' : trimmed;
      return {
        reasoning:
          '用户的问题是关于「' + short + '」。先确认上下文在哪一层，能读文件就先读一个最小片段，然后再给结论；不需要读太多，减少来回。',
        intro:
          '收到。关于「' + short + '」，我会先定位再动手，避免改到不该改的地方。',
        tool: {
          name: 'read_file',
          arguments: '{"path":"crates/deeprusting-core/src/agent/turn.rs","offset":1,"limit":36}',
          content: [
            '  1  pub struct TurnRunner {',
            '  2      session: Arc<Session>,',
            '  3      cancel: CancellationToken,',
            '  4  }',
            '  5',
            '  6  impl TurnRunner {',
            '  7      pub async fn run(&self, prompt: String) -> Result<TurnOutput> {',
            '  8          let mut stream = self.session.messages(prompt).await?;',
            '  9          while let Some(delta) = stream.next().await {',
            ' 10              self.emit(delta)?;',
            ' 11          }',
            ' 12          Ok(stream.finish())',
            ' 13      }',
            ' 14  }'
          ].join('\n'),
          isError: false,
          durationMs: 412
        },
        outro: [
          '',
          '看完了，结论有三条：',
          '',
          '- 事件推送应该在 ' + q('emit') + ' 里做一次，不要在 UI 层再补一遍，否则会出现重复气泡。',
          '- 取消令牌要在每次 ' + q('run') + ' 开始时新建，不能复用上一轮的。',
          '- 失败时优先补 ' + q('turn_finished') + '，让前端从运行态退出，再展示错误条。',
          '',
          '需要我直接把这三处改动写进 ' + q('turn.rs') + ' 吗？'
        ].join('\n')
      };
    }

    function submit(sessionId, prompt, onEvent) {
      runCounter += 1;
      if (!sessionId) sessionId = 'mock-session-' + runCounter;
      var session = ensureSession(sessionId);
      var runId = 'mock-run-' + runCounter;
      var callId = 'mock-call-' + runCounter;
      var reply = buildReply(prompt);
      var shouldFail = /失败|报错|error/i.test(String(prompt || ''));
      var timers = [];
      var cancelled = false;
      var done = false;
      var text = '';
      var reasoning = '';
      var resolveFinish = null;
      var promise = new Promise(function (resolve) {
        resolveFinish = resolve;
      });

      function emit(event) {
        if (done) return;
        try {
          onEvent(event);
        } catch (err) {
          if (global.console) console.error('[mock] onEvent threw', err);
        }
      }

      function later(fn, ms) {
        timers.push(setTimeout(fn, ms));
      }

      function clearTimers() {
        timers.forEach(function (id) {
          clearTimeout(id);
        });
        timers = [];
      }

      function finalize(status, reason, finalText) {
        if (done) return;
        clearTimers();
        active = null;
        try {
          onEvent({
            type: 'turn_finished',
            status: status,
            finalText: finalText || text,
            reason: reason
          });
        } catch (err) {
          if (global.console) console.error('[mock] onEvent threw', err);
        }
        done = true;
        resolveFinish({
          sessionId: session.id,
          runId: runId,
          status: status,
          finalText: finalText || text
        });
      }

      function persist() {
        pushMessage(session.id, {
          role: 'assistant',
          text: text,
          reasoning: reasoning,
          toolCalls: [
            {
              id: callId,
              name: reply.tool.name,
              arguments: reply.tool.arguments
            }
          ],
          createdAt: mockNowSeconds()
        });
        pushMessage(session.id, {
          role: 'tool',
          toolCallId: callId,
          name: reply.tool.name,
          text: reply.tool.content,
          isError: reply.tool.isError,
          createdAt: mockNowSeconds()
        });
      }

      var steps = [];

      steps.push({ fn: function () {
        emit({ type: 'turn_started', sessionId: session.id, runId: runId });
      } });

      chunks(reply.reasoning, 9).forEach(function (part) {
        steps.push({ fn: function () {
          reasoning += part;
          emit({ type: 'reasoning_delta', text: part });
        } });
      });

      chunks(reply.intro, 4).forEach(function (part) {
        steps.push({ fn: function () {
          text += part;
          emit({ type: 'text_delta', text: part });
        } });
      });

      steps.push({ fn: function () {
        emit({ type: 'tool_call_started', callId: callId, name: reply.tool.name, arguments: reply.tool.arguments });
      }, delay: 380 });

      steps.push({ fn: function () {
        emit({
          type: 'tool_finished',
          callId: callId,
          name: reply.tool.name,
          isError: reply.tool.isError,
          content: reply.tool.content,
          durationMs: reply.tool.durationMs
        });
      }, delay: 520 });

      chunks(reply.outro, 5).forEach(function (part) {
        steps.push({ fn: function () {
          text += part;
          emit({ type: 'text_delta', text: part });
        } });
      });

      steps.push({ fn: function () {
        emit({
          type: 'assistant_message',
          message: {
            role: 'assistant',
            text: text,
            reasoning: reasoning,
            toolCalls: [{ id: callId, name: reply.tool.name, arguments: reply.tool.arguments }],
            createdAt: mockNowSeconds()
          }
        });
      } });

      steps.push({ fn: function () {
        if (shouldFail) {
          emit({ type: 'error', message: 'mock：上游返回 429（rate limited），重试 2 次后放弃。' });
        }
        emit({
          type: 'usage',
          inputTokens: Math.max(48, Math.round(String(prompt || '').length * 1.35)),
          outputTokens: Math.round(text.length * 0.72)
        });
      } });

      if (!shouldFail) {
        steps.push({ fn: function () {
          emit({
            type: 'compacted',
            id: 'mock-cmp-' + runCounter,
            covered: 6,
            summaryTokens: 742
          });
        } });
      }

      steps.push({ fn: function () {
        if (shouldFail) {
          finalize('error', { kind: 'error', message: '上游返回 429（rate limited）', code: 'rate_limited' });
          return;
        }
        persist();
        finalize('completed', { kind: 'completed' });
      } });

      function runNext() {
        if (cancelled || done) return;
        if (!steps.length) return;
        var step = steps.shift();
        step.fn();
        if (steps.length && !done) {
          later(runNext, step.delay || 20 + Math.floor(Math.random() * 22));
        }
      }

      active = {
        cancel: function () {
          if (done) return;
          cancelled = true;
          clearTimers();
          finalize('aborted', { kind: 'aborted', by: 'user' });
        }
      };

      later(runNext, 120);

      return promise;
    }

    return {
      kind: 'mock',
      label: 'Mock 数据',

      settingsGet: function () {
        return Promise.resolve(settingsCopy());
      },

      sessionList: function () {
        return Promise.resolve(
          store.sessions
            .filter(function (session) {
              return session.messageCount > 0;
            })
            .slice()
            .sort(function (a, b) {
              return b.createdAt - a.createdAt;
            })
            .map(function (session) {
              return {
                id: session.id,
                title: session.title,
                createdAt: session.createdAt,
                messageCount: session.messageCount,
                lastSeq: session.lastSeq
              };
            })
        );
      },

      sessionLoad: function (sessionId) {
        var session = findSession(sessionId);
        if (!session) return Promise.resolve(null);
        return Promise.resolve({
          id: session.id,
          title: session.title,
          cwd: session.cwd || 'D:/Code/deeprusting',
          createdAt: session.createdAt,
          lastSeq: session.lastSeq,
          messages: (store.messages[sessionId] || []).slice(),
          compactions: (store.compactions[sessionId] || []).slice(),
          /* The mock projectors produce nothing: its fake turns never call a
           * todo / deliverable tool, so the task panel stays hidden exactly
           * like a real session that never used those tools. */
          projections: {}
        });
      },

      newSession: function () {
        var session = draftSession('draft-' + Date.now());
        session.cwd = 'D:/Code/deeprusting';
        return Promise.resolve(session);
      },

      pickInitialSession: function (sessions) {
        var wantChat = false;
        try {
          wantChat = /[?&]mock=chat\b/.test(global.location.search || '');
        } catch (err) {
          wantChat = false;
        }
        var i;
        if (wantChat) {
          for (i = 0; i < sessions.length; i += 1) {
            if (sessions[i].messageCount > 0) return sessions[i].id;
          }
        }
        for (i = 0; i < sessions.length; i += 1) {
          if (sessions[i].messageCount === 0) return sessions[i].id;
        }
        /* no empty session on the list: let app.js open a local draft so the
         * hero / empty state is what a first-time preview sees. */
        return null;
      },

      turnSubmit: submit,

      turnAbort: function () {
        if (!active) return Promise.resolve({ aborted: false });
        var controller = active;
        active = null;
        controller.cancel();
        return Promise.resolve({ aborted: true });
      },

      settingsSet: function (patch) {
        patch = patch || {};
        if (typeof patch.baseUrl === 'string') {
          settings.baseUrl = patch.baseUrl.trim() || settings.baseUrl;
          settings.baseUrlFromEnv = false;
        }
        if (typeof patch.model === 'string') {
          settings.model = patch.model.trim() || settings.model;
          settings.modelFromEnv = false;
        }
        if (typeof patch.system === 'string') settings.system = patch.system;
        if (typeof patch.askShell === 'boolean') settings.askShell = patch.askShell;
        if (typeof patch.apiKey === 'string' && patch.apiKey.trim() !== '') settings.apiKeySet = true;
        return Promise.resolve(settingsCopy());
      },

      /* Fail-closed mock: no real approval round-trip exists, so a decision is
       * always reported as "no pending request" and never silently allows. */
      decideApproval: function () {
        return Promise.resolve(false);
      },

      onApprovalRequested: function () {
        return Promise.resolve(function () {});
      },

      sessionDelete: function (sessionId) {
        var index = -1;
        for (var i = 0; i < store.sessions.length; i += 1) {
          if (store.sessions[i].id === sessionId) {
            index = i;
            break;
          }
        }
        if (index < 0) return Promise.reject(new Error('unknown session'));
        store.sessions.splice(index, 1);
        delete store.messages[sessionId];
        delete store.compactions[sessionId];
        return Promise.resolve(true);
      },

      sessionRename: function (sessionId, title) {
        var trimmed = String(title == null ? '' : title).trim();
        if (!trimmed) return Promise.reject(new Error('a session title cannot be empty'));
        if (Array.from(trimmed).length > 60) {
          return Promise.reject(new Error('a session title cannot be longer than 60 characters'));
        }
        var session = findSession(sessionId);
        if (!session) return Promise.reject(new Error('unknown session'));
        session.title = trimmed;
        return Promise.resolve(true);
      },

      usageSummary: function () {
        return Promise.resolve({
          totals: { runs: 12, input_tokens: 48213, output_tokens: 6412, cost_usd: 0.8312 },
          by_session: [],
          by_day: [
            { date: mockDay(2), runs: 3, input_tokens: 12040, output_tokens: 1512, cost_usd: 0.1988 },
            { date: mockDay(1), runs: 5, input_tokens: 18890, output_tokens: 2704, cost_usd: 0.3261 },
            { date: mockDay(0), runs: 4, input_tokens: 17283, output_tokens: 2196, cost_usd: 0.3063 }
          ],
          by_model: [],
          skipped_lines: 0
        });
      },

      sessionSearch: function (query, limit) {
        var needle = String(query == null ? '' : query).trim();
        var maxHits = limit == null ? 20 : limit;
        if (!needle) return Promise.resolve({ query: '', sessions_matched: 0, hits: [], truncated: false });
        var hits = [];
        var matched = {};
        for (var i = 0; i < store.sessions.length; i += 1) {
          var session = store.sessions[i];
          var list = store.messages[session.id] || [];
          for (var j = 0; j < list.length && hits.length < maxHits + 1; j += 1) {
            var message = list[j];
            var text = String(message.text || '');
            if (text.toLowerCase().indexOf(needle.toLowerCase()) < 0) continue;
            if (!matched[session.id]) {
              matched[session.id] = true;
            }
            hits.push({
              session_id: session.id,
              title: session.title,
              seq: message.seq || j + 1,
              role: message.role,
              snippet: mockSnippet(text, needle),
              matches: 1
            });
          }
        }
        var truncated = hits.length > maxHits;
        return Promise.resolve({
          query: needle,
          sessions_matched: Object.keys(matched).length,
          hits: truncated ? hits.slice(0, maxHits) : hits,
          truncated: truncated
        });
      },

      /* The browser preview has no OS window to drive: the controls stay
       * clickable but do nothing, exactly like the real chrome would on a
       * page that is already maximised. */
      windowControl: function () {
        return Promise.resolve(false);
      },

      windowIsMaximized: function () {
        return Promise.resolve(false);
      },

      windowStartDrag: function () {
        return Promise.resolve();
      }
    };
  }

  /* ------------------------------------------------------------ export -- */

  DR.createBridge = function () {
    var tauri = global.__TAURI__;
    if (tauri && tauri.core && typeof tauri.core.invoke === 'function' && typeof tauri.core.Channel === 'function') {
      return createTauriBridge(tauri.core.invoke.bind(tauri.core), tauri.core.Channel);
    }
    return createMockBridge();
  };
})(window);
