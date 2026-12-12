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
  var searchTimer = 0;
  var lastSettings = null;
  var confirmAction = null;
  var committingRename = false;
  var taskPanelOpen = true;
  var approvalQueue = [];
  var activeApproval = null;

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
    paintThemeToggle(dark);
    writeFlag(THEME_KEY, dark ? 'dark' : 'light');
  }

  /* The topbar toggle mirrors the same theme state as the settings segment;
   * its glyph is the affordance for what the next click will do. */
  function paintThemeToggle(dark) {
    var btn = global.document.getElementById('themeToggle');
    if (!btn) return;
    btn.title = dark ? '切换到浅色' : '切换到深色';
    btn.setAttribute('aria-label', btn.title);
    var use = btn.querySelector('use');
    if (use) use.setAttribute('href', dark ? '#i-sun' : '#i-moon');
  }

  /* ------------------------------------------------------ window chrome -- */

  /* A frameless window has no OS title bar, so the topbar plays that role:
   * it drags, it maximises on double click, and the three buttons on the right
   * call narrow Rust commands instead of exposing a general window API. */
  function bindWindowChrome() {
    var doc = global.document;
    var topbar = doc.querySelector('.topbar');
    var minBtn = doc.getElementById('winMin');
    var maxBtn = doc.getElementById('winMax');
    var closeBtn = doc.getElementById('winClose');
    var themeBtn = doc.getElementById('themeToggle');
    if (!topbar) return;

    if (bridge.kind !== 'mock') doc.documentElement.dataset.shell = 'window';

    function control(action) {
      if (!bridge || typeof bridge.windowControl !== 'function') return;
      bridge.windowControl(action).catch(function () {});
    }

    function toggleMaximize() {
      control('toggle-maximize');
      global.setTimeout(syncMaximized, 60);
    }

    function syncMaximized() {
      if (!bridge || typeof bridge.windowIsMaximized !== 'function') return;
      bridge.windowIsMaximized().then(function (maximized) {
        doc.documentElement.classList.toggle('window-maximized', !!maximized);
        if (maxBtn) {
          var use = maxBtn.querySelector('use');
          if (use) use.setAttribute('href', maximized ? '#i-win-restore' : '#i-win-max');
          maxBtn.title = maximized ? '还原' : '最大化';
        }
      });
    }

    if (minBtn) minBtn.addEventListener('click', function () { control('minimize'); });
    if (maxBtn) maxBtn.addEventListener('click', toggleMaximize);
    if (closeBtn) closeBtn.addEventListener('click', function () { control('close'); });
    if (themeBtn) {
      themeBtn.addEventListener('click', function () {
        applyTheme(global.document.body.hasAttribute('data-ds-dark-theme') ? 'light' : 'dark');
      });
    }

    /* Buttons and chips inside the bar keep their own clicks; everything else
     * (empty bar areas, the brand) starts a native drag. */
    topbar.addEventListener('mousedown', function (event) {
      if (event.button !== 0) return;
      if (event.target.closest('button, .chip, input, select, textarea')) return;
      if (bridge && typeof bridge.windowStartDrag === 'function') bridge.windowStartDrag();
    });

    topbar.addEventListener('dblclick', function (event) {
      if (event.target.closest('button, .chip, input, select, textarea')) return;
      toggleMaximize();
    });

    var resizeTimer = 0;
    global.addEventListener('resize', function () {
      global.clearTimeout(resizeTimer);
      resizeTimer = global.setTimeout(syncMaximized, 120);
    });
    syncMaximized();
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

  /* ------------------------------------------------------------ search -- */

  function clearSearch() {
    if (searchTimer) {
      global.clearTimeout(searchTimer);
      searchTimer = 0;
    }
    if (refs && refs.searchInput) refs.searchInput.value = '';
    store.dispatch({ type: 'search/query', query: '' });
  }

  function runSearch(query) {
    var text = String(query || '').trim();
    if (!text) {
      clearSearch();
      return;
    }
    bridge
      .sessionSearch(text, 20)
      .then(function (results) {
        store.dispatch({ type: 'search/result', query: text, results: results || { query: text, hits: [] } });
      })
      .catch(function (err) {
        store.dispatch({ type: 'search/error', query: text, message: '搜索失败：' + messageOf(err) });
      });
  }

  function onSearchInput() {
    var raw = refs.searchInput.value;
    var text = raw.trim();
    store.dispatch({ type: 'search/query', query: raw });
    if (searchTimer) {
      global.clearTimeout(searchTimer);
      searchTimer = 0;
    }
    if (!text) {
      store.dispatch({ type: 'search/query', query: '' });
      return;
    }
    searchTimer = global.setTimeout(function () {
      searchTimer = 0;
      runSearch(text);
    }, 250);
  }

  /* --------------------------------------------------- sidebar actions -- */

  function openModal(dialog) {
    if (!dialog) return;
    if (typeof dialog.showModal === 'function') {
      if (!dialog.open) dialog.showModal();
    } else {
      dialog.setAttribute('open', '');
    }
  }

  function closeModal(dialog) {
    if (!dialog) return;
    if (typeof dialog.close === 'function') {
      if (dialog.open) dialog.close();
    } else {
      dialog.removeAttribute('open');
    }
  }

  /* ----------------------------------------------------------- approval -- */

  /* A shell tool call is blocked in Rust until this window answers. Requests
   * are serialized: the backend can emit several at once, but the user should
   * only ever face one dialog. Every exit path (allow, deny, close, backdrop,
   * Escape) resolves exactly once; anything unanswered is refused by the
   * backend timeout, which keeps the whole flow fail-closed. */
  function showNextApproval() {
    activeApproval = approvalQueue.length ? approvalQueue.shift() : null;
    if (!activeApproval) return;
    DR.render.fillApproval(activeApproval);
    openModal(refs.approvalDialog);
    /* showModal() focuses the first focusable child, which is the close button;
     * focus the deny button instead so Enter is also fail-closed. */
    if (refs.approvalDeny) refs.approvalDeny.focus();
  }

  function handleApprovalRequest(payload) {
    if (!payload || !payload.approvalId) return;
    approvalQueue.push(payload);
    if (!activeApproval) showNextApproval();
  }

  function resolveApproval(allowed) {
    var request = activeApproval;
    activeApproval = null;
    closeModal(refs.approvalDialog);
    if (request) {
      bridge
        .decideApproval(request.approvalId, allowed)
        .then(function (found) {
          if (!found) DR.render.toast('确认已超时，调用按拒绝处理', 'warn');
        })
        .catch(function (err) {
          DR.render.toast('确认失败：' + messageOf(err), 'error');
        });
    }
    showNextApproval();
  }

  /* --------------------------------------------------------- task panel -- */

  function applyTaskPanelOpen() {
    refs.taskPanel.dataset.open = taskPanelOpen ? 'true' : 'false';
    refs.taskPanelToggle.setAttribute('aria-expanded', taskPanelOpen ? 'true' : 'false');
  }

  function bindTaskPanel() {
    refs.taskPanelToggle.addEventListener('click', function () {
      taskPanelOpen = !taskPanelOpen;
      applyTaskPanelOpen();
    });
    applyTaskPanelOpen();
  }

  function cancelRename() {
    store.dispatch({ type: 'ui/rename', id: null });
  }

  function commitRename(editor) {
    var item = editor.closest ? editor.closest('.session-item') : null;
    var sessionId = item ? item.getAttribute('data-id') : '';
    var title = editor.value.trim();
    if (!sessionId) {
      cancelRename();
      return;
    }
    if (!title) {
      DR.render.toast('标题不能为空', 'warn');
      editor.focus();
      return;
    }
    committingRename = true;
    cancelRename();
    bridge
      .sessionRename(sessionId, title)
      .then(function () {
        var current = store.get().session;
        if (current && current.id === sessionId) store.dispatch({ type: 'session/title', title: title });
        DR.render.toast('已重命名', 'info');
        return refreshSessions();
      })
      .catch(function (err) {
        DR.render.toast('重命名失败：' + messageOf(err), 'error');
      })
      .then(function () {
        committingRename = false;
      });
  }

  function deleteSession(sessionId) {
    return bridge
      .sessionDelete(sessionId)
      .then(function () {
        var current = store.get().session;
        DR.render.toast('会话已删除', 'info');
        /* Deleting the open session leaves the window with nothing to show:
         * behave exactly like "new session" so the empty state comes back. The
         * sidebar still lists the deleted row until it is refreshed. */
        if (current && current.id === sessionId) return newSession().then(refreshSessions);
        return refreshSessions();
      })
      .catch(function (err) {
        DR.render.toast('删除失败：' + messageOf(err), 'error');
      });
  }

  function confirmDelete(sessionId) {
    var title = '';
    store.get().sessions.forEach(function (session) {
      if (session.id === sessionId) title = session.title || '';
    });
    DR.render.fillConfirm({
      title: '删除会话',
      text: (title ? '确定删除「' + title + '」吗？' : '确定删除这个会话吗？') + '会话文件会被永久删除，无法恢复。',
      okLabel: '删除'
    });
    confirmAction = function () {
      deleteSession(sessionId);
    };
    openModal(refs.confirmDialog);
  }

  /* ------------------------------------------------------------ turn -- */

  function adoptRunResult(result) {
    if (!result || !result.sessionId) return;
    var current = store.get().session;
    if (!current) return;
    if (current.id !== result.sessionId || current.draft) {
      store.dispatch({ type: 'session/adopt', sessionId: result.sessionId, title: current.title });
    }
  }

  /* The task panel reads the projections block of session_load. Re-read just
   * that block after a turn so newly created todos / deliverables show up
   * without reloading the transcript (and possibly racing the live turn).
   * Call it only once the turn resolved: the first turn of a new window adopts
   * the real session id in .then(), and a draft id cannot be loaded. */
  function refreshProjections() {
    var current = store.get().session;
    if (!current || current.draft) return;
    var id = current.id;
    global.setTimeout(function () {
      var live = store.get().session;
      if (!live || live.id !== id) return;
      bridge
        .sessionLoad(id)
        .then(function (load) {
          var now = store.get().session;
          if (load && load.id === id && now && now.id === id) {
            store.dispatch({ type: 'session/projections', load: load });
          }
        })
        .catch(function () {});
    }, 200);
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
        refreshProjections();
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
      send();
    });

    refs.stopBtn.addEventListener('click', function () {
      abortTurn();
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
      if (target.closest('.session-rename-input')) return;
      /* Clicking anywhere else in the list abandons an inline rename. */
      if (store.get().renaming) cancelRename();
      var action = target.closest('[data-act]');
      if (action) {
        event.stopPropagation();
        var act = action.getAttribute('data-act');
        var id = item.getAttribute('data-id');
        if (!id) return;
        if (act === 'rename') store.dispatch({ type: 'ui/rename', id: id });
        else if (act === 'delete') confirmDelete(id);
        return;
      }
      if (item.getAttribute('data-id')) {
        clearSearch();
        openSession(item.getAttribute('data-id'));
      }
    });

    refs.sessionList.addEventListener('keydown', function (event) {
      var editor = event.target.closest ? event.target.closest('.session-rename-input') : null;
      if (editor) {
        if (event.key === 'Enter') {
          event.preventDefault();
          commitRename(editor);
        } else if (event.key === 'Escape') {
          event.preventDefault();
          event.stopPropagation();
          cancelRename();
        }
        return;
      }
      if (event.key !== 'Enter' && event.key !== ' ') return;
      var item = event.target.closest ? event.target.closest('.session-item') : null;
      if (!item || event.target !== item) return;
      event.preventDefault();
      if (item.getAttribute('data-id')) {
        clearSearch();
        openSession(item.getAttribute('data-id'));
      }
    });

    refs.searchInput.addEventListener('input', function () {
      onSearchInput();
    });

    refs.searchInput.addEventListener('keydown', function (event) {
      if (event.key !== 'Escape') return;
      event.stopPropagation();
      clearSearch();
      refs.searchInput.blur();
    });

    refs.searchResults.addEventListener('click', function (event) {
      var target = event.target;
      var hit = target && target.closest ? target.closest('.search-hit') : null;
      if (!hit) return;
      var sessionId = hit.getAttribute('data-session-id');
      if (!sessionId) return;
      clearSearch();
      openSession(sessionId).then(function (load) {
        if (load) DR.render.scrollToBottom();
      });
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

  /* ---------------------------------------------------------- settings -- */

  function openSettings() {
    lastSettings = store.get().settings || null;
    DR.render.fillSettings(lastSettings);
    DR.render.fillUsage(null, '正在读取…');
    openModal(refs.settingsDialog);
    /* The usage block is refreshed on every open: it is cheap (one jsonl scan)
     * and a stale number in a settings panel is worse than a short spinner. */
    bridge
      .usageSummary()
      .then(function (summary) {
        DR.render.fillUsage(summary);
      })
      .catch(function (err) {
        DR.render.fillUsage(null, '用量读取失败：' + messageOf(err));
      });
  }

  function closeSettings() {
    closeModal(refs.settingsDialog);
  }

  function collectSettingsPatch() {
    var prev = lastSettings || {};
    var patch = {};
    var baseUrl = refs.setBaseUrlInput.value.trim();
    var model = refs.setModelInput.value.trim();
    var system = refs.setSystemInput.value.trim();
    var apiKey = refs.setApiKeyInput.value;
    /* Env-provided values are only sent when the user actually edits them:
     * opening and saving the dialog must not pin a value that still belongs
     * to the process environment. */
    if (!(prev.baseUrlFromEnv && baseUrl === (prev.baseUrl || ''))) patch.baseUrl = baseUrl;
    if (!(prev.modelFromEnv && model === (prev.model || ''))) patch.model = model;
    if (system !== (prev.system || '')) patch.system = system;
    if (apiKey) patch.apiKey = apiKey;
    /* askShell defaults to on, so compare against the default rather than an
     * undefined field to avoid pinning it on every save. */
    var askShell = !!refs.setAskShellInput.checked;
    if (askShell !== (prev.askShell !== false)) patch.askShell = askShell;
    return patch;
  }

  function saveSettings() {
    if (!bridge || typeof bridge.settingsSet !== 'function') return;
    var patch = collectSettingsPatch();
    refs.settingsSave.disabled = true;
    bridge
      .settingsSet(patch)
      .then(function (view) {
        lastSettings = view || null;
        store.dispatch({ type: 'boot/settings', settings: view });
        DR.render.fillSettings(view);
        closeSettings();
        DR.render.toast('设置已保存并生效', 'info');
        return refreshSessions();
      })
      .catch(function (err) {
        DR.render.toast('保存失败：' + messageOf(err), 'error');
      })
      .then(function () {
        refs.settingsSave.disabled = false;
      });
  }

  function bindSettings() {
    refs.settingsBtn.addEventListener('click', function () {
      openSettings();
    });

    refs.settingsClose.addEventListener('click', function () {
      closeSettings();
    });

    refs.settingsCancel.addEventListener('click', function () {
      closeSettings();
    });

    refs.settingsSave.addEventListener('click', function () {
      saveSettings();
    });

    refs.settingsDialog.addEventListener('click', function (event) {
      if (event.target !== refs.settingsDialog) return;
      closeSettings();
    });

    refs.confirmOk.addEventListener('click', function () {
      var run = confirmAction;
      confirmAction = null;
      closeModal(refs.confirmDialog);
      if (run) run();
    });

    refs.confirmCancel.addEventListener('click', function () {
      confirmAction = null;
      closeModal(refs.confirmDialog);
    });

    refs.confirmClose.addEventListener('click', function () {
      confirmAction = null;
      closeModal(refs.confirmDialog);
    });

    refs.confirmDialog.addEventListener('click', function (event) {
      if (event.target !== refs.confirmDialog) return;
      confirmAction = null;
      closeModal(refs.confirmDialog);
    });

    var segments = global.document.querySelectorAll('.segment[data-theme]');
    for (var i = 0; i < segments.length; i += 1) {
      segments[i].addEventListener('click', function (event) {
        applyTheme(event.currentTarget.getAttribute('data-theme'));
      });
    }

    refs.setAskShellInput.addEventListener('change', function () {
      var on = refs.setAskShellInput.checked;
      refs.setAskShellCheck.dataset.on = on ? 'true' : 'false';
      refs.setAskShellValue.textContent = on ? '开启' : '关闭';
    });

    refs.approvalAllow.addEventListener('click', function () {
      resolveApproval(true);
    });

    refs.approvalDeny.addEventListener('click', function () {
      resolveApproval(false);
    });

    refs.approvalClose.addEventListener('click', function () {
      resolveApproval(false);
    });

    refs.approvalDialog.addEventListener('click', function (event) {
      if (event.target !== refs.approvalDialog) return;
      resolveApproval(false);
    });

    /* Escape inside a modal dialog fires "cancel"; treat it as deny like the
     * explicit button, never as "no answer". */
    refs.approvalDialog.addEventListener('cancel', function (event) {
      event.preventDefault();
      resolveApproval(false);
    });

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
        if (refs.confirmDialog.open || refs.settingsDialog.open) return;
        if (refs.approvalDialog && refs.approvalDialog.open) {
          /* The dialog's own "cancel" listener turns this into a deny. */
          return;
        }
        if (store.get().renaming) {
          event.preventDefault();
          cancelRename();
          return;
        }
        if (global.document.activeElement === refs.searchInput && store.get().searchQuery) {
          event.preventDefault();
          clearSearch();
          refs.searchInput.blur();
          return;
        }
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
    bindTaskPanel();
    bindShortcuts();
    bindWindowChrome();
    DR.render.autoGrow(input);
    DR.render.touchComposer(store.get());

    /* Subscribe before the first session loads so an early approval request
     * cannot be dropped while boot is still awaiting settings. */
    bridge.onApprovalRequested(handleApprovalRequest);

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
        lastSettings = settings || null;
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
