/* DeepRusting — DOM layer.
 * Owns every element under the shell: sidebar list, conversation flow, live
 * turn, composer chrome, dialogs. app.js only dispatches state and binds input.
 */
(function (global) {
  'use strict';

  var DR = (global.DR = global.DR || {});
  var SVG_NS = 'http://www.w3.org/2000/svg';
  var document = global.document;

  var refs = null;
  var els = {};          /* block id -> block element */
  var live = null;       /* incremental cache for the running turn */
  var flowSessionId = null;
  var sidebarSig = '';
  var pendingFrame = 0;
  var pendingTimer = 0;
  var activeStore = null;
  var stick = true;
  var markdownRender = function (source) {
    if (DR.markdown && DR.markdown.render) return DR.markdown.render(source);
    return escapeHtml(source).replace(/\n/g, '<br>');
  };

  function escapeHtml(source) {
    return String(source == null ? '' : source)
      .replace(/&/g, '&amp;')
      .replace(/</g, '&lt;')
      .replace(/>/g, '&gt;')
      .replace(/"/g, '&quot;')
      .replace(/'/g, '&#39;');
  }

  function el(tag, className, text) {
    var node = document.createElement(tag);
    if (className) node.className = className;
    if (text != null) node.textContent = text;
    return node;
  }

  function icon(name, extraClass) {
    var svg = document.createElementNS(SVG_NS, 'svg');
    svg.setAttribute('class', 'icon' + (extraClass ? ' ' + extraClass : ''));
    svg.setAttribute('aria-hidden', 'true');
    var use = document.createElementNS(SVG_NS, 'use');
    use.setAttribute('href', '#i-' + name);
    svg.appendChild(use);
    return svg;
  }

  function caret() {
    return el('span', 'caret');
  }

  function formatTokens(count) {
    var n = Number(count) || 0;
    if (n < 1000) return String(n);
    return (n / 1000).toFixed(1).replace(/\.0$/, '') + 'k';
  }

  function formatDuration(ms) {
    var n = Number(ms) || 0;
    if (n < 1000) return Math.round(n) + 'ms';
    return (n / 1000).toFixed(1).replace(/\.0$/, '') + 's';
  }

  function relativeTime(millis) {
    var diff = Date.now() - (Number(millis) || 0);
    if (diff < 60000) return '刚刚';
    if (diff < 3600000) return Math.max(1, Math.round(diff / 60000)) + ' 分钟前';
    if (diff < 86400000) return Math.round(diff / 3600000) + ' 小时前';
    if (diff < 604800000) return Math.round(diff / 86400000) + ' 天前';
    var date = new Date(millis);
    return date.getMonth() + 1 + ' 月 ' + date.getDate() + ' 日';
  }

  function summarizeArguments(raw) {
    if (!raw) return '';
    var text = String(raw);
    try {
      var value = JSON.parse(text);
      if (value && typeof value === 'object' && !Array.isArray(value)) {
        var keys = ['path', 'file', 'filePath', 'pathPattern', 'cmd', 'command', 'pattern', 'query', 'url', 'name', 'prompt'];
        for (var i = 0; i < keys.length; i += 1) {
          var candidate = value[keys[i]];
          if (typeof candidate === 'string' && candidate) return candidate;
        }
        return JSON.stringify(value);
      }
    } catch (err) {
      /* fall through to the raw one-liner */
    }
    return text.replace(/\s+/g, ' ').slice(0, 88);
  }

  function prettyArguments(raw) {
    if (!raw) return '(无参数)';
    try {
      return JSON.stringify(JSON.parse(String(raw)), null, 2);
    } catch (err) {
      return String(raw);
    }
  }

  /* ----------------------------------------------------------- tool card -- */

  function buildToolCard(tool) {
    var card = el('div', 'tool-card');
    card.__tool = { callId: tool.callId };

    var head = el('button', 'tool-head');
    head.type = 'button';
    head.appendChild(el('span', 'tool-glyph')).appendChild(icon('tool'));
    head.appendChild(el('span', 'tool-name', tool.name || 'tool'));
    head.appendChild(el('span', 'tool-arg-summary'));
    var status = el('span', 'tool-status');
    head.appendChild(status);
    var chevron = el('span', 'tool-chevron');
    chevron.appendChild(icon('chevron'));
    head.appendChild(chevron);

    var body = el('div', 'tool-body');
    var inner = el('div', 'tool-body-inner');
    var argsSection = el('div', 'tool-section');
    var argsLabel = el('div', 'tool-section-label', '参数');
    var argsPre = el('pre', 'tool-pre');
    argsSection.appendChild(argsLabel);
    argsSection.appendChild(argsPre);

    var resultSection = el('div', 'tool-section tool-result');
    var resultLabel = el('div', 'tool-section-label', '结果');
    var resultPre = el('pre', 'tool-pre');
    var resultEmpty = el('span', 'tool-empty', '没有输出');
    resultSection.appendChild(resultLabel);
    resultSection.appendChild(resultPre);
    resultSection.appendChild(resultEmpty);

    inner.appendChild(argsSection);
    inner.appendChild(resultSection);
    body.appendChild(inner);
    card.appendChild(head);
    card.appendChild(body);

    card.__parts = {
      head: head,
      summary: head.querySelector('.tool-arg-summary'),
      status: status,
      argsPre: argsPre,
      resultSection: resultSection,
      resultLabel: resultLabel,
      resultPre: resultPre,
      resultEmpty: resultEmpty
    };
    paintToolCard(card, tool);
    return card;
  }

  function paintToolCard(card, tool) {
    var parts = card.__parts;
    if (!parts) return;
    var state = tool.status === 'running' ? 'running' : tool.isError ? 'error' : 'done';
    card.dataset.state = state;

    var summary = summarizeArguments(tool.arguments);
    parts.summary.textContent = summary;
    parts.summary.title = summary;

    parts.status.textContent = '';
    if (state === 'running') {
      parts.status.appendChild(el('span', 'spinner'));
      parts.status.appendChild(document.createTextNode('运行中'));
    } else if (state === 'error') {
      parts.status.appendChild(icon('alert'));
      parts.status.appendChild(document.createTextNode('失败'));
    } else {
      parts.status.appendChild(icon('check'));
      parts.status.appendChild(
        document.createTextNode(tool.durationMs != null ? formatDuration(tool.durationMs) : '完成')
      );
    }

    var argsText = prettyArguments(tool.arguments);
    if (parts.argsPre.textContent !== argsText) parts.argsPre.textContent = argsText;

    var resultText =
      tool.content != null ? String(tool.content) : tool.text != null ? String(tool.text) : '';
    parts.resultSection.dataset.error = state === 'error' ? 'true' : 'false';
    parts.resultLabel.textContent = state === 'error' ? '错误' : '结果';
    if (parts.resultPre.textContent !== resultText) parts.resultPre.textContent = resultText;
    parts.resultSection.dataset.empty = resultText ? 'false' : 'true';
    parts.resultEmpty.hidden = !!resultText;
    parts.resultPre.hidden = !resultText;

    var expanded = card.dataset.open === 'true';
    parts.head.setAttribute('aria-expanded', expanded ? 'true' : 'false');

    if (!card.__userToggled && state === 'error' && card.dataset.open !== 'true') {
      card.dataset.open = 'true';
      parts.head.setAttribute('aria-expanded', 'true');
    }
  }

  function toolGroup(tools) {
    var group = el('div', 'tool-group');
    tools.forEach(function (tool) {
      group.appendChild(buildToolCard(tool));
    });
    return group;
  }

  /* -------------------------------------------------------- message bits -- */

  function reasoningRow(text, seconds) {
    var wrap = el('div', 'reasoning');
    wrap.dataset.open = 'false';
    var head = el('button', 'reasoning-head');
    head.type = 'button';
    head.setAttribute('aria-expanded', 'false');
    head.appendChild(icon('brain'));
    head.appendChild(document.createTextNode(seconds > 0 ? '思考了 ' + seconds + ' 秒' : '思考过程'));
    var chevron = el('span', 'reasoning-chevron');
    chevron.appendChild(icon('chevron'));
    head.appendChild(chevron);
    var body = el('div', 'reasoning-body');
    var inner = el('div', 'reasoning-body-inner');
    var bodyText = el('div', 'reasoning-text', String(text || ''));
    inner.appendChild(bodyText);
    body.appendChild(inner);
    wrap.appendChild(head);
    wrap.appendChild(body);
    return wrap;
  }

  function usageStrip(usage, durationMs) {
    var row = el('div', 'msg-usage');
    var parts = [
      '输入 ' + formatTokens(usage.inputTokens),
      '输出 ' + formatTokens(usage.outputTokens)
    ];
    if (durationMs != null) parts.push(formatDuration(durationMs));
    parts.forEach(function (text) {
      row.appendChild(el('span', 'usage-pill', text));
    });
    return row;
  }

  function assistantBody(block) {
    var body = el('div', 'msg-assistant');
    if (block.reasoning) {
      body.appendChild(reasoningRow(block.reasoning, block.reasoningSeconds || 0));
    }
    if (block.tools && block.tools.length) {
      body.appendChild(toolGroup(block.tools));
    }
    if (block.text) {
      var md = el('div', 'md');
      md.innerHTML = markdownRender(block.text);
      body.appendChild(md);
    }
    if (block.usage) {
      body.appendChild(usageStrip(block.usage, block.durationMs));
    }
    return body;
  }

  function buildBlock(block) {
    var wrapper = el('div', 'blk');
    if (block.kind === 'user') {
      wrapper.classList.add('blk-user');
      wrapper.appendChild(el('div', 'msg-user', block.text));
    } else if (block.kind === 'assistant') {
      wrapper.classList.add('blk-assistant');
      wrapper.appendChild(assistantBody(block));
    } else if (block.kind === 'tool') {
      wrapper.classList.add('blk-assistant');
      wrapper.appendChild(toolGroup([block]));
    } else if (block.kind === 'system') {
      wrapper.classList.add('blk-system');
      wrapper.appendChild(el('div', 'msg-system', block.text));
    } else if (block.kind === 'compaction') {
      var row = el('div', 'blk-compaction');
      row.appendChild(
        el(
          'span',
          'compaction-text',
          '上下文已压缩（覆盖 ' + (block.covered || 0) + ' 条，摘要 ' + formatTokens(block.summaryTokens) + ' tokens）'
        )
      );
      wrapper.appendChild(row);
    }
    return wrapper;
  }

  function blockSignature(block) {
    if (block.kind === 'assistant') {
      return [
        block.text,
        block.reasoning,
        block.tools ? block.tools.length : 0,
        block.usage ? block.usage.inputTokens + '/' + block.usage.outputTokens : '-',
        block.durationMs || 0
      ].join('\u0001');
    }
    return String(block.text || '');
  }

  function paintBlock(node, block) {
    var signature = blockSignature(block);
    if (node.__sig === signature) return;
    node.__sig = signature;
    var fresh = buildBlock(block);
    node.className = fresh.className;
    node.dataset.kind = block.kind;
    node.replaceChildren();
    while (fresh.firstChild) node.appendChild(fresh.firstChild);
  }

  /* --------------------------------------------------------- live turn -- */

  function resetLive() {
    if (live && live.root && live.root.parentNode) live.root.parentNode.removeChild(live.root);
    live = null;
  }

  function ensureLive() {
    if (live) return live;
    var root = el('div', 'blk blk-assistant');
    var body = el('div', 'msg-assistant');
    var wrap = el('div', 'live');
    var reasoning = el('div', 'live-reasoning');
    reasoning.appendChild(icon('brain'));
    reasoning.appendChild(el('span', 'live-reasoning-text', '思考中…'));
    var segments = el('div', 'live-segments');
    var status = el('div', 'live-status');
    var dots = el('span', 'dots');
    dots.appendChild(el('i'));
    dots.appendChild(el('i'));
    dots.appendChild(el('i'));
    status.appendChild(dots);
    status.appendChild(el('span', 'live-status-text', '正在生成'));
    wrap.appendChild(reasoning);
    wrap.appendChild(segments);
    wrap.appendChild(status);
    body.appendChild(wrap);
    root.appendChild(body);
    refs.flow.appendChild(root);
    live = {
      root: root,
      reasoning: reasoning,
      segments: segments,
      status: status,
      statusText: status.querySelector('.live-status-text'),
      segmentNodes: {},
      toolCards: {},
      lastTextKey: ''
    };
    return live;
  }

  function paintLive(run, status) {
    if (!run) {
      resetLive();
      return;
    }
    var view = ensureLive();
    var reasoningText = run.reasoning || '';
    var hasText = run.segments.some(function (segment) {
      return segment.kind === 'text' && segment.text;
    });
    view.reasoning.hidden = !reasoningText || hasText;
    var label = view.reasoning.querySelector('.live-reasoning-text');
    if (label && reasoningText) {
      label.textContent = '思考中… ' + formatTokens(Math.round(reasoningText.length / 2)) + ' 字';
    }

    run.segments.forEach(function (segment, index) {
      var key = index + ':' + segment.kind;
      if (segment.kind === 'tool') {
        var card = view.toolCards[segment.callId];
        if (!card) {
          var tool = run.tools[segment.callId];
          if (!tool) return;
          card = buildToolCard(tool);
          view.toolCards[segment.callId] = card;
          view.segments.appendChild(card);
        } else {
          var updated = run.tools[segment.callId];
          if (updated) paintToolCard(card, updated);
        }
        return;
      }
      var node = view.segmentNodes[key];
      if (!node) {
        node = el('div', 'live-text');
        view.segmentNodes[key] = node;
        view.segments.appendChild(node);
      }
      if (node.textContent !== segment.text) node.textContent = segment.text;
    });

    /* keep the breathing caret at the tail of the newest text segment */
    var caretNode = view.caret;
    if (!caretNode) {
      caretNode = view.caret = caret();
      view.segments.appendChild(caretNode);
    } else {
      view.segments.appendChild(caretNode);
    }

    var statusLabel = '正在生成';
    if (status === 'aborting') statusLabel = '正在停止';
    else if (run.segments.length && run.segments[run.segments.length - 1].kind === 'tool') {
      statusLabel = '正在执行工具';
    } else if (!hasText && reasoningText) {
      statusLabel = '正在思考';
    }
    if (view.statusText.textContent !== statusLabel) view.statusText.textContent = statusLabel;
    view.status.dataset.state = status === 'aborting' ? 'aborting' : 'running';
  }

  /* ------------------------------------------------------------ sidebar -- */

  function paintSidebar(state) {
    /* While an inline rename is open the list must not be rebuilt under the
     * editor: a background session refresh would drop the focused input. */
    if (state.renaming) {
      var editing = refs.sessionList.querySelector('.session-rename-input');
      var editingItem = editing ? editing.closest('.session-item') : null;
      if (editingItem && editingItem.getAttribute('data-id') === state.renaming) return;
    }
    var signature = state.sessions
      .map(function (session) {
        return session.id + '\u0001' + (session.title || '') + '\u0001' + session.messageCount;
      })
      .join('\u0002');
    var selected = state.session ? state.session.id : '';
    signature += '\u0003' + selected + '\u0004' + (state.renaming || '');

    if (signature !== sidebarSig) {
      sidebarSig = signature;
      var list = refs.sessionList;
      list.replaceChildren();
      state.sessions.forEach(function (session) {
        var item = el('div', 'session-item');
        item.setAttribute('role', 'listitem');
        item.dataset.id = session.id;
        item.tabIndex = 0;
        item.title = session.title || '新会话';
        if (session.id === selected) item.setAttribute('aria-current', 'true');

        if (state.renaming === session.id) {
          item.classList.add('is-renaming');
          var editor = el('input', 'session-rename-input');
          editor.type = 'text';
          editor.value = session.title || '';
          editor.maxLength = 60;
          editor.setAttribute('aria-label', '会话标题');
          editor.autocomplete = 'off';
          editor.spellcheck = false;
          item.appendChild(editor);
        } else {
          item.appendChild(el('span', 'session-item-title', session.title || '未命名会话'));
          item.appendChild(el('span', 'session-item-time', relativeTime(DR.state.toMillis(session.createdAt))));

          var actions = el('span', 'session-item-actions');
          var rename = el('button', 'mini-btn');
          rename.type = 'button';
          rename.dataset.act = 'rename';
          rename.setAttribute('aria-label', '重命名会话');
          rename.title = '重命名会话';
          rename.appendChild(icon('pencil'));
          var remove = el('button', 'mini-btn');
          remove.type = 'button';
          remove.dataset.act = 'delete';
          remove.setAttribute('aria-label', '删除会话');
          remove.title = '删除会话';
          remove.appendChild(icon('trash'));
          actions.appendChild(rename);
          actions.appendChild(remove);
          item.appendChild(actions);
        }
        list.appendChild(item);
      });

      if (state.renaming) {
        var input = list.querySelector('.session-rename-input');
        if (input && document.activeElement !== input) {
          input.focus();
          input.select();
        }
      }
    }
  }

  /* -------------------------------------------------------------- shell -- */

  function paintTopbar(state) {
    var title = state.session && state.session.title ? state.session.title : '新会话';
    if (refs.sessionTitle.textContent !== title) refs.sessionTitle.textContent = title;
    var model = state.settings && state.settings.model ? state.settings.model : 'deepseek-chat';
    if (refs.modelChip.textContent !== model) refs.modelChip.textContent = model;
    var cwd = state.session && state.session.cwd ? state.session.cwd : '';
    if (refs.cwdText.textContent !== cwd) refs.cwdText.textContent = cwd;
    refs.cwdText.title = cwd;
    refs.metaSep.hidden = !cwd;
    refs.cwdText.hidden = !cwd;
    refs.metaLabel.hidden = !cwd;

    var status = state.status;
    var label = '空闲';
    if (status === 'running') label = '运行中';
    else if (status === 'done') label = '已完成';
    else if (status === 'error') label = '出错';
    if (state.run && state.run.status === 'aborting') label = '正在停止';
    if (refs.statusPill.dataset.state !== status) refs.statusPill.dataset.state = status;
    if (refs.statusLabel.textContent !== label) refs.statusLabel.textContent = label;
  }

  /* The status bar is derived, not tracked: every number here is a projection
   * of state the renderer already holds, so it can never drift from the flow. */
  function paintStatusbar(state) {
    var blocks = Array.isArray(state.blocks) ? state.blocks : [];
    var tools = 0;
    var tokens = 0;
    blocks.forEach(function (block) {
      if (block.kind === 'tool') tools += 1;
      if (block.tools && block.tools.length) tools += block.tools.length;
      if (block.usage) {
        tokens += (block.usage.inputTokens || 0) + (block.usage.outputTokens || 0);
      }
    });
    if (tokens === 0 && state.lastUsage) {
      tokens = (state.lastUsage.inputTokens || 0) + (state.lastUsage.outputTokens || 0);
    }
    var cwd = state.session && state.session.cwd ? state.session.cwd : '';

    if (refs.statMessages.textContent !== String(blocks.length)) refs.statMessages.textContent = String(blocks.length);
    if (refs.statTools.textContent !== String(tools)) refs.statTools.textContent = String(tools);
    if (refs.statTokens.textContent !== formatTokens(tokens)) refs.statTokens.textContent = formatTokens(tokens);
    if (refs.statCwd.textContent !== (cwd || '—')) refs.statCwd.textContent = cwd || '—';
    refs.statCwd.title = cwd;
    if (refs.engineDot.dataset.state !== state.status) refs.engineDot.dataset.state = state.status;
  }

  function paintComposer(state) {
    var running = !!state.run;
    /* Two buttons instead of one shape-shifting one: the stop button only
     * exists while a turn runs, so clicking send twice can never abort by
     * accident. */
    refs.stopBtn.hidden = !running;
    refs.sendBtn.disabled = !refs.promptInput.value.trim();

    var tokens = DR.state.estimateTokens(refs.promptInput.value);
    var parts = [];
    if (running) {
      var streamed = 0;
      state.run.segments.forEach(function (segment) {
        if (segment.kind === 'text') streamed += segment.text.length;
      });
      parts.push('本轮 ≈ ' + formatTokens(DR.state.estimateTokens(new Array(streamed + 1).join('x'))) + ' tokens');
    } else if (tokens > 0) {
      parts.push('≈ ' + formatTokens(tokens) + ' tokens');
    } else if (state.lastUsage) {
      parts.push('上一轮 ' + formatTokens(state.lastUsage.inputTokens + state.lastUsage.outputTokens) + ' tokens');
    } else {
      parts.push('0 tokens');
    }
    if (state.settings && state.settings.model) parts.push(state.settings.model);
    var text = parts.join(' · ');
    if (refs.tokenCount.textContent !== text) refs.tokenCount.textContent = text;
  }

  function addUsageTerm(list, label, value) {
    var row = el('div', 'usage-term');
    row.appendChild(el('dt', 'usage-term-label', label));
    row.appendChild(el('dd', 'usage-term-value', value));
    list.appendChild(row);
  }

  function appendHighlighted(node, text, query) {
    var source = String(text || '');
    var needle = String(query || '');
    if (!needle) {
      node.appendChild(document.createTextNode(source));
      return;
    }
    var lower = source.toLowerCase();
    var target = needle.toLowerCase();
    var at = 0;
    while (at < source.length) {
      var hit = lower.indexOf(target, at);
      if (hit < 0) break;
      if (hit > at) node.appendChild(document.createTextNode(source.slice(at, hit)));
      var mark = document.createElement('mark');
      mark.textContent = source.slice(hit, hit + needle.length);
      node.appendChild(mark);
      at = hit + needle.length;
    }
    if (at < source.length) node.appendChild(document.createTextNode(source.slice(at)));
  }

  function roleLabel(role) {
    if (role === 'user') return '你';
    if (role === 'assistant') return '助手';
    if (role === 'tool') return '工具';
    if (role === 'system') return '系统';
    return role || '';
  }

  var searchSig = '';

  function paintSearch(state) {
    var raw = typeof state.searchQuery === 'string' ? state.searchQuery : '';
    var query = raw.trim();
    if (refs.searchInput.value !== raw) refs.searchInput.value = raw;

    var active = query !== '';
    refs.sessionList.hidden = active;
    refs.sessionGroupLabel.hidden = active;
    refs.searchResults.hidden = !active;
    refs.searchEmpty.hidden = !active;
    refs.sessionEmpty.hidden = active || state.sessions.length > 0;
    if (!active) {
      refs.searchResults.replaceChildren();
      refs.searchEmpty.textContent = '';
      searchSig = '';
      return;
    }

    var results = state.searchResults;
    var hits = results && Array.isArray(results.hits) ? results.hits : [];
    var sig = [
      raw,
      state.searchLoading ? '1' : '0',
      state.searchError || '',
      hits.length
    ]
      .concat(
        hits.map(function (hit) {
          return hit.session_id + '@' + hit.seq;
        })
      )
      .join('\u0001');
    if (sig === searchSig) return;
    searchSig = sig;

    refs.searchResults.replaceChildren();
    hits.forEach(function (hit) {
      var item = el('button', 'search-hit');
      item.type = 'button';
      item.dataset.sessionId = hit.session_id;
      item.dataset.seq = String(hit.seq || 0);

      var head = el('span', 'search-hit-head');
      head.appendChild(el('span', 'search-hit-title', hit.title || '未命名会话'));
      head.appendChild(el('span', 'search-hit-role', roleLabel(hit.role)));
      item.appendChild(head);

      var snippet = el('span', 'search-hit-snippet');
      appendHighlighted(snippet, hit.snippet || '', query);
      item.appendChild(snippet);
      refs.searchResults.appendChild(item);
    });

    if (hits.length === 0) {
      refs.searchEmpty.textContent = state.searchLoading
        ? '搜索中…'
        : state.searchError || '没有找到匹配的会话';
    } else {
      refs.searchEmpty.textContent = state.searchLoading ? '搜索中…' : '共 ' + hits.length + ' 条匹配';
    }
  }

  function paintErrorBar(state) {
    var bar = state.errorBar;
    refs.errorBar.hidden = !bar;
    if (!bar) return;
    refs.errorBar.dataset.tone = bar.tone || 'error';
    refs.errorBarTitle.textContent = bar.title || '本轮执行失败';
    refs.errorBarText.textContent = bar.text || '';
  }

  /* The task panel consumes the session projections the backend already
   * computes (todos / deliverables): it renders nothing at all when both are
   * empty, so a session that never used those tools looks exactly as before. */
  function fillTaskPanel(projections) {
    if (!refs || !refs.taskPanel) return;
    var source = projections || {};
    var todos =
      source.todos && Object.prototype.toString.call(source.todos.items) === '[object Array]'
        ? source.todos.items
        : [];
    var files =
      source.deliverables &&
      Object.prototype.toString.call(source.deliverables.files) === '[object Array]'
        ? source.deliverables.files
        : [];

    var visible = todos.length + files.length > 0;
    refs.taskPanel.hidden = !visible;
    if (!visible) {
      refs.todosList.replaceChildren();
      refs.deliverablesList.replaceChildren();
      return;
    }

    refs.todosSection.hidden = todos.length === 0;
    refs.todosList.replaceChildren();
    var completed = 0;
    todos.forEach(function (item) {
      var value = item || {};
      var status = value.status === 'completed' || value.status === 'in_progress' ? value.status : 'pending';
      if (status === 'completed') completed += 1;
      var row = el('li', 'task-todo');
      row.dataset.status = status;
      var mark = el('span', 'task-todo-mark');
      if (status === 'completed') mark.appendChild(icon('check'));
      row.appendChild(mark);
      row.appendChild(el('span', 'task-todo-text', String(value.content || '')));
      refs.todosList.appendChild(row);
    });
    refs.todosMeta.textContent = todos.length ? completed + '/' + todos.length : '';

    refs.deliverablesSection.hidden = files.length === 0;
    refs.deliverablesList.replaceChildren();
    files.forEach(function (file) {
      var value = file || {};
      var row = el('li', 'task-file');
      row.appendChild(el('span', 'task-file-path', String(value.path || '')));
      if (value.description) row.appendChild(el('span', 'task-file-desc', String(value.description)));
      refs.deliverablesList.appendChild(row);
    });
    refs.deliverablesMeta.textContent = files.length ? files.length + ' 个' : '';

    var parts = [];
    if (todos.length) parts.push('待办 ' + completed + '/' + todos.length);
    if (files.length) parts.push('文件 ' + files.length);
    refs.taskPanelCount.textContent = parts.join(' · ');
  }

  function paintTaskPanel(state) {
    fillTaskPanel(state.projections);
  }

  function scrollIfStuck(force) {
    var box = refs.scroll;
    var distance = box.scrollHeight - box.scrollTop - box.clientHeight;
    if (force || stick || distance < 120) {
      box.scrollTop = box.scrollHeight;
    }
  }

  function paintFlow(state, forceScroll) {
    if (state.session && state.session.id !== flowSessionId) {
      flowSessionId = state.session.id;
      els = {};
      resetLive();
      refs.flow.replaceChildren();
    }
    if (!state.session) {
      flowSessionId = null;
      els = {};
      resetLive();
      refs.flow.replaceChildren();
    }

    var seen = {};
    state.blocks.forEach(function (block) {
      seen[block.id] = true;
      var node = els[block.id];
      if (!node) {
        node = el('div', 'blk');
        node.dataset.kind = block.kind;
        els[block.id] = node;
        refs.flow.appendChild(node);
        paintBlock(node, block);
      } else {
        paintBlock(node, block);
      }
    });

    Object.keys(els).forEach(function (id) {
      if (seen[id]) return;
      var node = els[id];
      if (node && node.parentNode) node.parentNode.removeChild(node);
      delete els[id];
    });

    paintLive(state.run, state.run ? state.run.status : '');
    refs.flowTail.hidden = !state.run && state.blocks.length === 0;

    var idle = !state.run && state.blocks.length === 0;
    refs.hero.hidden = !idle;

    scrollIfStuck(forceScroll);
  }

  function paint(state) {
    paintTopbar(state);
    paintStatusbar(state);
    paintSidebar(state);
    paintSearch(state);
    paintFlow(state, false);
    paintComposer(state);
    paintErrorBar(state);
    paintTaskPanel(state);
  }

  /* Coalesce paints on the next frame, but never starve when frames are
   * throttled (hidden window, background tab, some headless contexts): a
   * 32 ms timer guarantees the DOM catches up even if rAF never fires. */
  function schedulePaint() {
    if (pendingFrame || pendingTimer) return;
    var flushed = false;
    function flush() {
      if (flushed) return;
      flushed = true;
      if (pendingFrame) {
        global.cancelAnimationFrame(pendingFrame);
        pendingFrame = 0;
      }
      if (pendingTimer) {
        global.clearTimeout(pendingTimer);
        pendingTimer = 0;
      }
      paint(activeStore.get());
    }
    if (typeof global.requestAnimationFrame === 'function') {
      pendingFrame = global.requestAnimationFrame(flush);
    }
    pendingTimer = global.setTimeout(flush, 32);
  }

  /* --------------------------------------------------------------- api -- */

  function attach(store) {
    refs = {
      app: document.getElementById('app'),
      sidebar: document.getElementById('sidebar'),
      sidebarCollapse: document.getElementById('sidebarCollapse'),
      sidebarExpand: document.getElementById('sidebarExpand'),
      newSessionBtn: document.getElementById('newSessionBtn'),
      sessionList: document.getElementById('sessionList'),
      sessionEmpty: document.getElementById('sessionEmpty'),
      sessionGroupLabel: document.getElementById('sessionGroupLabel'),
      searchInput: document.getElementById('searchInput'),
      searchResults: document.getElementById('searchResults'),
      searchEmpty: document.getElementById('searchEmpty'),
      settingsBtn: document.getElementById('settingsBtn'),
      modeBadge: document.getElementById('modeBadge'),
      versionBadge: document.getElementById('versionBadge'),
      sessionTitle: document.getElementById('sessionTitle'),
      modelChip: document.getElementById('modelChip'),
      cwdText: document.getElementById('cwdText'),
      metaSep: document.querySelector('.meta-sep'),
      metaLabel: document.getElementById('metaLabel'),
      statusPill: document.getElementById('statusPill'),
      statusLabel: document.getElementById('statusLabel'),
      statMessages: document.getElementById('statMessages'),
      statTools: document.getElementById('statTools'),
      statTokens: document.getElementById('statTokens'),
      statCwd: document.getElementById('statCwd'),
      engineDot: document.getElementById('engineDot'),
      scroll: document.getElementById('scroll'),
      hero: document.getElementById('hero'),
      flow: document.getElementById('flow'),
      flowTail: document.getElementById('flowTail'),
      errorBar: document.getElementById('errorBar'),
      errorBarTitle: document.getElementById('errorBarTitle'),
      errorBarText: document.getElementById('errorBarText'),
      errorBarClose: document.getElementById('errorBarClose'),
      composer: document.getElementById('composer'),
      promptInput: document.getElementById('promptInput'),
      tokenCount: document.getElementById('tokenCount'),
      stopBtn: document.getElementById('stopBtn'),
      sendBtn: document.getElementById('sendBtn'),
      toast: document.getElementById('toast'),
      settingsDialog: document.getElementById('settingsDialog'),
      settingsClose: document.getElementById('settingsClose'),
      setDataDir: document.getElementById('setDataDir'),
      setBaseUrlInput: document.getElementById('setBaseUrlInput'),
      setModelInput: document.getElementById('setModelInput'),
      setSystemInput: document.getElementById('setSystemInput'),
      setApiKeyInput: document.getElementById('setApiKeyInput'),
      setApiKey: document.getElementById('setApiKey'),
      setSystem: document.getElementById('setSystem'),
      setBaseUrlEnvBadge: document.getElementById('setBaseUrlEnvBadge'),
      setModelEnvBadge: document.getElementById('setModelEnvBadge'),
      setBaseUrlHint: document.getElementById('setBaseUrlHint'),
      setModelHint: document.getElementById('setModelHint'),
      settingsCancel: document.getElementById('settingsCancel'),
      settingsSave: document.getElementById('settingsSave'),
      settingsUsage: document.getElementById('settingsUsage'),
      usageState: document.getElementById('usageState'),
      usageTotals: document.getElementById('usageTotals'),
      usageDays: document.getElementById('usageDays'),
      confirmDialog: document.getElementById('confirmDialog'),
      confirmTitle: document.getElementById('confirmTitle'),
      confirmText: document.getElementById('confirmText'),
      confirmOk: document.getElementById('confirmOk'),
      confirmCancel: document.getElementById('confirmCancel'),
      confirmClose: document.getElementById('confirmClose'),
      taskPanel: document.getElementById('taskPanel'),
      taskPanelToggle: document.getElementById('taskPanelToggle'),
      taskPanelCount: document.getElementById('taskPanelCount'),
      todosSection: document.getElementById('todosSection'),
      todosList: document.getElementById('todosList'),
      todosMeta: document.getElementById('todosMeta'),
      deliverablesSection: document.getElementById('deliverablesSection'),
      deliverablesList: document.getElementById('deliverablesList'),
      deliverablesMeta: document.getElementById('deliverablesMeta'),
      setAskShellInput: document.getElementById('setAskShellInput'),
      setAskShellValue: document.getElementById('setAskShellValue'),
      setAskShellCheck: document.getElementById('setAskShellCheck'),
      approvalDialog: document.getElementById('approvalDialog'),
      approvalText: document.getElementById('approvalText'),
      approvalTool: document.getElementById('approvalTool'),
      approvalReason: document.getElementById('approvalReason'),
      approvalArgs: document.getElementById('approvalArgs'),
      approvalAllow: document.getElementById('approvalAllow'),
      approvalDeny: document.getElementById('approvalDeny'),
      approvalClose: document.getElementById('approvalClose'),
      settingsNote: document.getElementById('settingsNote')
    };

    refs.scroll.addEventListener('scroll', function () {
      var box = refs.scroll;
      stick = box.scrollHeight - box.scrollTop - box.clientHeight < 120;
    });

    activeStore = store;
    store.subscribe(function () {
      schedulePaint();
    });

    paint(store.get());
    return refs;
  }

  DR.render = {
    attach: attach,
    refs: function () {
      return refs;
    },
    paint: paint,

    resetFlow: function () {
      flowSessionId = null;
      els = {};
      sidebarSig = '';
      resetLive();
      if (refs) refs.flow.replaceChildren();
    },

    scrollToBottom: function () {
      if (!refs) return;
      stick = true;
      scrollIfStuck(true);
    },

    setMode: function (label, version) {
      if (!refs) return;
      refs.modeBadge.textContent = label;
      refs.modeBadge.title = '数据来源：' + label;
      if (version) refs.versionBadge.textContent = version;
    },

    fillSettings: function (settings) {
      if (!refs) return;
      var value = settings || {};
      refs.setDataDir.textContent = value.dataDir || '—';
      refs.setBaseUrlInput.value = value.baseUrl || '';
      refs.setModelInput.value = value.model || '';
      refs.setSystemInput.value = value.system || '';
      /* The API key is never echoed back; the box is always empty and the
       * placeholder says what saving an empty box will do. */
      refs.setApiKeyInput.value = '';
      refs.setApiKeyInput.placeholder = value.apiKeySet ? '已配置，留空则保持不变' : '未配置，输入新的 key';
      refs.setApiKey.textContent = value.apiKeySet ? '已配置' : '未配置';
      refs.setSystem.textContent = value.system ? '已设置' : '可选';
      refs.setBaseUrlEnvBadge.hidden = !value.baseUrlFromEnv;
      refs.setModelEnvBadge.hidden = !value.modelFromEnv;
      refs.setBaseUrlHint.hidden = !value.baseUrlFromEnv;
      refs.setModelHint.hidden = !value.modelFromEnv;
      var askShell = value.askShell !== false;
      refs.setAskShellInput.checked = askShell;
      refs.setAskShellCheck.dataset.on = askShell ? 'true' : 'false';
      refs.setAskShellValue.textContent = askShell ? '开启' : '关闭';
    },

    fillTaskPanel: fillTaskPanel,

    fillApproval: function (options) {
      if (!refs) return;
      var value = options || {};
      var toolName = value.toolName || '工具';
      refs.approvalText.textContent = '允许 ' + toolName + ' 执行这次调用吗？';
      refs.approvalTool.textContent = toolName;
      refs.approvalArgs.textContent = prettyArguments(value.arguments || '');
      var reason = value.reason ? String(value.reason).trim() : '';
      refs.approvalReason.hidden = !reason;
      refs.approvalReason.textContent = reason;
      /* Deny is the safe default: Escape / backdrop also deny. */
      refs.approvalDeny.focus();
    },

    fillUsage: function (summary, message) {
      if (!refs) return;
      refs.usageTotals.replaceChildren();
      refs.usageDays.replaceChildren();
      if (!summary || !summary.totals) {
        refs.usageState.textContent = message || '暂无用量数据';
        return;
      }
      var totals = summary.totals;
      var cost = Number(totals.cost_usd || 0);
      var costText = '$' + cost.toFixed(cost >= 1 ? 2 : 4);
      addUsageTerm(refs.usageTotals, '运行次数', formatTokens(totals.runs || 0));
      addUsageTerm(refs.usageTotals, '输入 tokens', formatTokens(totals.input_tokens || 0));
      addUsageTerm(refs.usageTotals, '输出 tokens', formatTokens(totals.output_tokens || 0));
      addUsageTerm(refs.usageTotals, '累计成本', costText);

      var days = Array.isArray(summary.by_day) ? summary.by_day.slice(-3).reverse() : [];
      days.forEach(function (day) {
        var row = el('li', 'usage-day');
        row.appendChild(el('span', 'usage-day-date', String(day.date || '')));
        row.appendChild(
          el(
            'span',
            'usage-day-numbers',
            formatTokens(day.runs || 0) + ' 次 · ' + formatTokens((day.input_tokens || 0) + (day.output_tokens || 0)) + ' tokens'
          )
        );
        row.appendChild(el('span', 'usage-day-cost', '$' + Number(day.cost_usd || 0).toFixed(4)));
        refs.usageDays.appendChild(row);
      });
      refs.usageState.textContent = days.length ? '最近 ' + days.length + ' 天' : '最近 3 天无记录';
    },

    fillConfirm: function (options) {
      if (!refs) return;
      var value = options || {};
      refs.confirmTitle.textContent = value.title || '确认';
      refs.confirmText.textContent = value.text || '';
      refs.confirmOk.textContent = value.okLabel || '确定';
    },

    toast: function (message, tone) {
      if (!refs) return;
      refs.toast.textContent = message;
      refs.toast.dataset.tone = tone || 'info';
      refs.toast.hidden = false;
      clearTimeout(refs.toast.__timer);
      refs.toast.__timer = setTimeout(function () {
        refs.toast.hidden = true;
      }, 2200);
    },

    setError: function (bar) {
      if (!refs) return;
      refs.errorBar.hidden = !bar;
      if (!bar) return;
      refs.errorBar.dataset.tone = bar.tone || 'error';
      refs.errorBarTitle.textContent = bar.title || '出错了';
      refs.errorBarText.textContent = bar.text || '';
    },

    setBusy: function (busy) {
      if (!refs) return;
      refs.app.dataset.busy = busy ? 'true' : 'false';
    },

    focusInput: function () {
      if (!refs) return;
      refs.promptInput.focus();
      autoGrow(refs.promptInput);
    },

    autoGrow: autoGrow,

    touchComposer: function (state) {
      if (!refs) return;
      paintComposer(state);
    },

    setCollapsed: function (collapsed) {
      if (!refs) return;
      refs.app.dataset.collapsed = collapsed ? 'true' : 'false';
      refs.sidebarExpand.hidden = !collapsed;
    }
  };

  function autoGrow(textarea) {
    if (!textarea) return;
    textarea.style.height = 'auto';
    var next = Math.min(336, Math.max(36, textarea.scrollHeight));
    textarea.style.height = next + 'px';
  }
})(window);
