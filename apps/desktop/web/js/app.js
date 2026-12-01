/* DeepRusting — wiring.
 * Boots the bridge + store, binds every input surface, keeps the DOM layer
 * dumb. No branch on window.__TAURI__ lives here: the bridge hides that.
 */
(function (global) {
  'use strict';

  var DR = global.DR;
  var THEME_KEY = 'dr.theme';
  var COLLAPSE_KEY = 'dr.collapsed';

  var store = null;
  var bridge = null;
  var refs = null;
  var input = null;

  function messageOf(err) {
    if (!err) return '未知错误';
    if (typeof err === 'string') return err;
    if (err.message) return err.message;
    try {
      return JSON.stringify(err);
    } catch (e) {
      return String(err);
    }
  }

  function readFlag(key, fallback) {
    try {
      var value = global.localStorage.getItem(key);
      return value == null ? fallback : value;
    } catch (err) {
      return fallback;
    }
  }

  function writeFlag(key, value) {
    try {
      global.localStorage.setItem(key, value);
    } catch (err) {
      /* file:// may refuse storage; the UI still works without persistence */
    }
  }

  /* ------------------------------------------------------------- theme -- */

  function applyTheme(theme) {
    var dark = theme !== 'light';
    if (dark) global.document.body.setAttribute('data-ds-dark-theme', '');
    else global.document.body.removeAttribute('data-ds-dark-theme');

    var segments = global.document.querySelectorAll('.segment[data-theme]');
    for (var i = 0; i < segments.length; i += 1) {
      var active = segments[i].getAttribute('data-theme') === (dark ? 'dark' : 'light');
      segments[i].setAttribute('aria-pressed', active ? 'true' : 'false');
    }
    writeFlag(THEME_KEY, dark ? 'dark' : 'light');
  }

  function toggleSidebar(force) {
    var collapsed = typeof force === 'boolean' ? force : !store.get().collapsed;
    store.dispatch({ type: 'ui/collapsed', collapsed: collapsed });
    DR.render.setCollapsed(collapsed);
    writeFlag(COLLAPSE_KEY, collapsed ? '1' : '0');
  }

  /* -------------------------------------------------------------- data -- */

  function openSession(sessionId, options) {
    if (!sessionId) return Promise.resolve(null);
    var opts = options || {};
    DR.render.resetFlow();
    return bridge
      .sessionLoad(sessionId)
      .then(function (load) {
        if (!load || !load.id) {
          if (!opts.silent) DR.render.toast('会话不存在或已损坏', 'error');
          return null;
        }
        store.dispatch({ type: 'session/select', load: load });
        DR.render.scrollToBottom();
        return load;
      })
      .catch(function (err) {
        if (!opts.silent) DR.render.toast('载入会话失败：' + messageOf(err), 'error');
        return null;
      });
  }

  function newSession() {
    var state = store.get();
    if (state.run) {
      DR.render.toast('本轮还在运行，先停止再新建会话', 'warn');
      return Promise.resolve(null);
    }
    return bridge
      .newSession()
      .then(function (session) {
        DR.render.resetFlow();
        store.dispatch({ type: 'session/draft', session: session });
        DR.render.refreshChrome ? DR.render.refreshChrome() : null;
        DR.render.focusInput();
        return session;
      })
      .catch(function (err) {
        DR.render.toast('新建会话失败：' + messageOf(err), 'error');
        return null;
      });
  }

  function refreshSessions() {
    return bridge
      .sessionList()
      .then(function (sessions) {
        store.dispatch({ type: 'sessions/set', sessions: sessions });
        var current = store.get().session;
        if (!current) return;
        var match = null;
        sessions.forEach(function (session) {
          if (session.id === current.id) match = session;
        });
        if (match) {
          store.dispatch({ type: 'session/adopt', sessionId: match.id, title: match.title });
        }
      })
      .catch(function () {
        /* a refresh failure must never break the conversation */
      });
  }

  /* -------------------------------------------------------------- turn -- */

  function adoptRunResult(result) {
    if (!result || !result.sessionId) return;
    var current = store.get().session;
    if (!current) return;
    if (current.id !== result.sessionId || current.draft) {
      store.dispatch({ type: 'session/adopt', sessionId: result.sessionId, title: current.title });
    }
  }

  function handleTurnEvent(event) {
    if (!event || typeof event.type !== 'string') return;
    store.dispatch({ type: 'run/event', event: event });
    if (event.type === 'turn_finished') {
      refreshSessions();
    }
    DR.render.touchComposer(store.get());
    if (event.type === 'text_delta' || event.type === 'turn_started') {
      DR.render.scrollToBottom();
    }
  }

  function send() {
    var state = store.get();
    if (state.run) return;
    if (!state.ready) {
      /* A turn submitted before boot() finishes would race the initial
       * session/select (which resets the flow) and lose its blocks. */
      DR.render.toast('正在载入会话，请稍候…', 'info');
      return;
    }
    var prompt = input.value.trim();
    if (!prompt) {
      DR.render.toast('先写点什么再发送', 'info');
      return;
    }
    if (!state.session) {
      newSession().then(function (session) {
        if (session) send();
      });
      return;
    }

    /* A draft (or no session at all) is not a real session id: let Rust create
     * the log and adopt the id it returns. Sending "draft-…" to turn_submit
     * fails SessionId parsing, which is exactly how the empty-state bug showed up. */
    var sessionId = state.session && !state.session.draft ? state.session.id : null;
    input.value = '';
    DR.render.autoGrow(input);
    store.dispatch({ type: 'run/start', prompt: prompt, sessionId: sessionId });
    DR.render.touchComposer(store.get());
    DR.render.scrollToBottom();

    var settled = false;
    bridge
      .turnSubmit(sessionId, prompt, handleTurnEvent)
      .then(function (result) {
        settled = true;
        adoptRunResult(result);
        refreshSessions();
      })
      .catch(function (err) {
        if (settled) return;
        store.dispatch({ type: 'run/fail', message: messageOf(err) });
        DR.render.touchComposer(store.get());
      });
  }

  function abortTurn() {
    if (!store.get().run) return;
    store.dispatch({ type: 'run/aborting' });
    DR.render.touchComposer(store.get());
    bridge.turnAbort().catch(function (err) {
      DR.render.toast('停止失败：' + messageOf(err), 'error');
    });
  }

  /* ------------------------------------------------------------- utils -- */

  function copyText(text) {
    var nav = global.navigator;
    if (nav && nav.clipboard && typeof nav.clipboard.writeText === 'function') {
      return nav.clipboard.writeText(text).catch(function () {
        return legacyCopy(text);
      });
    }
    return Promise.resolve(legacyCopy(text));
  }

  function legacyCopy(text) {
    var area = global.document.createElement('textarea');
    area.value = text;
    area.setAttribute('readonly', '');
    area.style.position = 'fixed';
    area.style.top = '-1000px';
    area.style.opacity = '0';
    global.document.body.appendChild(area);
    area.select();
    var ok = false;
    try {
      ok = global.document.execCommand('copy');
    } catch (err) {
      ok = false;
    }
    global.document.body.removeChild(area);
    return ok;
  }

  function toggleAttr(node, name) {
    var next = node.getAttribute(name) === 'true' ? 'false' : 'true';
    node.setAttribute(name, next);
    return next;
  }

  /* ------------------------------------------------------------ events -- */

  function bindComposer() {
    input.addEventListener('keydown', function (event) {
      if (event.key !== 'Enter' || event.shiftKey) return;
      if (event.isComposing || event.keyCode === 229) return;
      event.preventDefault();
      send();
    });

    input.addEventListener('input', function () {
      DR.render.autoGrow(input);
      DR.render.touchComposer(store.get());
    });

    refs.sendBtn.addEventListener('click', function () {
      if (store.get().run) abortTurn();
      else send();
    });
  }

  function bindFlow() {
    refs.flow.addEventListener('click', function (event) {
      var target = event.target;
      if (!target || typeof target.closest !== 'function') return;

      var copy = target.closest('.code-copy');
      if (copy) {
        event.preventDefault();
        var code = copy.getAttribute('data-code') || '';
        copyText(code).then(function (ok) {
          copy.setAttribute('data-copied', 'true');
          DR.render.toast(ok === false ? '复制失败，请手动选择' : '代码已复制', ok === false ? 'warn' : 'info');
          global.setTimeout(function () {
            copy.removeAttribute('data-copied');
          }, 1400);
        });
        return;
      }

      var reasoningHead = target.closest('.reasoning-head');
      if (reasoningHead) {
        var reasoning = reasoningHead.closest('.reasoning');
        var opened = toggleAttr(reasoning, 'data-open');
        reasoningHead.setAttribute('aria-expanded', opened);
        return;
      }

      var toolHead = target.closest('.tool-head');
      if (toolHead) {
        var card = toolHead.closest('.tool-card');
        if (!card) return;
        card.__userToggled = true;
        var open = toggleAttr(card, 'data-open');
        toolHead.setAttribute('aria-expanded', open);
      }
    });
  }

  function bindSidebar() {
    refs.sessionList.addEventListener('click', function (event) {
      var target = event.target;
      if (!target || typeof target.closest !== 'function') return;
      var item = target.closest('.session-item');
      if (!item) return;
      var action = target.closest('[data-act]');
      if (action) {
        event.stopPropagation();
        if (action.getAttribute('data-act') === 'delete') {
          DR.render.toast('删除会话还没接上 Rust 侧，先做视觉占位', 'info');
        } else {
          DR.render.toast('更多操作还没接上 Rust 侧', 'info');
        }
        return;
      }
      if (item.getAttribute('data-id')) openSession(item.getAttribute('data-id'));
    });

    refs.sessionList.addEventListener('keydown', function (event) {
      if (event.key !== 'Enter' && event.key !== ' ') return;
      var item = event.target.closest ? event.target.closest('.session-item') : null;
      if (!item || event.target !== item) return;
      event.preventDefault();
      if (item.getAttribute('data-id')) openSession(item.getAttribute('data-id'));
    });

    refs.newSessionBtn.addEventListener('click', function () {
      newSession();
    });

    refs.sidebarCollapse.addEventListener('click', function () {
      toggleSidebar(true);
    });

    refs.sidebarExpand.addEventListener('click', function () {
      toggleSidebar(false);
    });
  }

  function bindHero() {
    refs.hero.addEventListener('click', function (event) {
      var card = event.target.closest ? event.target.closest('.hero-card') : null;
      if (!card) return;
      var prompt = card.getAttribute('data-prompt') || '';
      input.value = prompt;
      DR.render.autoGrow(input);
      DR.render.touchComposer(store.get());
      DR.render.focusInput();
    });
  }

  function bindSettings() {
    refs.settingsBtn.addEventListener('click', function () {
      DR.render.fillSettings(store.get().settings);
      if (typeof refs.settingsDialog.showModal === 'function') {
        refs.settingsDialog.showModal();
      } else {
        refs.settingsDialog.setAttribute('open', '');
      }
    });

    refs.settingsClose.addEventListener('click', function () {
      if (typeof refs.settingsDialog.close === 'function') refs.settingsDialog.close();
      else refs.settingsDialog.removeAttribute('open');
    });

    refs.settingsDialog.addEventListener('click', function (event) {
      if (event.target !== refs.settingsDialog) return;
      if (typeof refs.settingsDialog.close === 'function') refs.settingsDialog.close();
    });

    var segments = global.document.querySelectorAll('.segment[data-theme]');
    for (var i = 0; i < segments.length; i += 1) {
      segments[i].addEventListener('click', function (event) {
        applyTheme(event.currentTarget.getAttribute('data-theme'));
      });
    }

    refs.errorBarClose.addEventListener('click', function () {
      store.dispatch({ type: 'error/dismiss' });
    });
  }

  function bindShortcuts() {
    global.document.addEventListener('keydown', function (event) {
      var mod = event.metaKey || event.ctrlKey;
      if (mod && !event.shiftKey && !event.altKey) {
        var key = String(event.key).toLowerCase();
        if (key === 'k') {
          event.preventDefault();
          newSession();
          return;
        }
        if (key === 'b') {
          event.preventDefault();
          toggleSidebar();
          return;
        }
      }
      if (event.key === 'Escape') {
        if (refs.settingsDialog.open) return;
        if (store.get().run) {
          event.preventDefault();
          abortTurn();
        }
      }
    });
  }

  /* -------------------------------------------------------------- boot -- */

  function boot() {
    store = DR.state.createStore();
    bridge = DR.createBridge();
    DR.render.attach(store);
    refs = DR.render.refs();
    input = refs.promptInput;

    var label = bridge.kind === 'mock' ? 'Mock' : 'Tauri';
    store.dispatch({ type: 'boot/mode', mode: bridge.kind, label: label });
    DR.render.setMode(label);
    applyTheme(readFlag(THEME_KEY, 'dark'));
    if (readFlag(COLLAPSE_KEY, '0') === '1') {
      store.dispatch({ type: 'ui/collapsed', collapsed: true });
      DR.render.setCollapsed(true);
    }

    refs.settingsNote.textContent =
      bridge.kind === 'mock'
        ? '当前是 file:// 预览模式：会话与事件都由内置 Mock 生成，不会读写磁盘。在 Tauri 里打开会自动切换到本地 IPC。'
        : '这里显示的是本轮实际生效的值（settings_get）；标了「环境变量」的来自进程环境，改配置文件不会覆盖它。';

    bindComposer();
    bindFlow();
    bindSidebar();
    bindHero();
    bindSettings();
    bindShortcuts();
    DR.render.autoGrow(input);
    DR.render.touchComposer(store.get());

    Promise.all([
      bridge.settingsGet().catch(function () {
        return null;
      }),
      bridge.sessionList().catch(function () {
        return [];
      })
    ])
      .then(function (results) {
        var settings = results[0];
        var sessions = results[1];
        store.dispatch({ type: 'boot/settings', settings: settings });
        DR.render.fillSettings(settings);
        store.dispatch({ type: 'sessions/set', sessions: sessions });
        store.dispatch({ type: 'boot/ready' });

        var initial = bridge.pickInitialSession(sessions);
        if (initial) return openSession(initial, { silent: true });
        return newSession();
      })
      .catch(function (err) {
        DR.render.toast('初始化失败：' + messageOf(err), 'error');
        DR.render.setMode(label);
        return newSession();
      });
  }

  if (global.document.readyState === 'loading') {
    global.document.addEventListener('DOMContentLoaded', boot);
  } else {
    boot();
  }
})(window);
