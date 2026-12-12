/* DeepRusting — view state.
 * A tiny reducer store: app.js dispatches, render.js reads. All IPC event
 * shapes are normalised here, so the DOM layer never sees wire formats.
 */
(function (global) {
  'use strict';

  var DR = (global.DR = global.DR || {});

  function toMillis(value) {
    var n = Number(value) || 0;
    if (!n) return Date.now();
    return n < 100000000000 ? n * 1000 : n;
  }

  function estimateTokens(text) {
    var source = String(text || '');
    var cjk = (source.match(/[\u3400-\u9fff\u3000-\u303f\uff00-\uffef]/g) || []).length;
    return Math.round(cjk + (source.length - cjk) / 4);
  }

  function estimateReasoningSeconds(text) {
    var chars = String(text || '').length;
    if (!chars) return 0;
    return Math.max(1, Math.min(120, Math.round(chars / 26)));
  }

  function textOf(segments) {
    var out = '';
    for (var i = 0; i < segments.length; i += 1) {
      if (segments[i].kind === 'text') out += segments[i].text;
    }
    return out;
  }

  function appendDelta(segments, text) {
    var next = segments.slice();
    var last = next[next.length - 1];
    if (last && last.kind === 'text') {
      next[next.length - 1] = { kind: 'text', text: last.text + text };
    } else {
      next.push({ kind: 'text', text: text });
    }
    return next;
  }

  function toolBlock(tool) {
    return {
      kind: 'tool',
      callId: tool.callId,
      name: tool.name,
      arguments: tool.arguments,
      text: tool.content == null ? '' : tool.content,
      isError: !!tool.isError,
      durationMs: tool.durationMs == null ? null : tool.durationMs,
      status: tool.status || 'done'
    };
  }

  /* Build committed blocks from a session_load payload. */
  function blocksFrom(messages, compactions) {
    var list = Array.isArray(messages) ? messages : [];
    var blocks = [];
    var byId = {};
    var seqIndex = {};

    list.forEach(function (message, index) {
      var seq = message.seq;
      if (seq != null) seqIndex[seq] = index;

      if (message.role === 'assistant') {
        var tools = (message.toolCalls || []).map(function (call) {
          return {
            callId: call.id,
            name: call.name,
            arguments: call.arguments,
            content: null,
            isError: false,
            durationMs: null,
            status: 'done'
          };
        });
        var block = {
          kind: 'assistant',
          id: 'b' + index,
          text: message.text || '',
          reasoning: message.reasoning || '',
          reasoningSeconds: estimateReasoningSeconds(message.reasoning),
          tools: tools,
          usage: message.usage || null,
          durationMs: message.durationMs != null ? message.durationMs : null,
          createdAt: toMillis(message.createdAt)
        };
        tools.forEach(function (tool) {
          byId[tool.callId] = block;
        });
        blocks.push(block);
        return;
      }

      if (message.role === 'tool') {
        var owner = message.toolCallId ? byId[message.toolCallId] : null;
        if (owner) {
          owner.tools = owner.tools.map(function (tool) {
            if (tool.callId !== message.toolCallId) return tool;
            return {
              callId: tool.callId,
              name: tool.name,
              arguments: tool.arguments,
              content: message.text || '',
              isError: !!message.isError,
              durationMs: null,
              status: message.isError ? 'error' : 'done'
            };
          });
          return;
        }
        blocks.push({
          kind: 'tool',
          callId: message.toolCallId || '',
          name: message.name || 'tool',
          arguments: '',
          text: message.text || '',
          isError: !!message.isError,
          durationMs: null,
          status: message.isError ? 'error' : 'done'
        });
        return;
      }

      if (message.role === 'user') {
        blocks.push({
          kind: 'user',
          id: 'b' + index,
          text: message.text || '',
          createdAt: toMillis(message.createdAt)
        });
        return;
      }

      blocks.push({
        kind: 'system',
        id: 'b' + index,
        role: message.role,
        text: message.text || '',
        createdAt: toMillis(message.createdAt)
      });
    });

    (Array.isArray(compactions) ? compactions : []).forEach(function (marker, index) {
      var block = {
        kind: 'compaction',
        id: 'c' + index,
        covered: marker.covered,
        summaryTokens: marker.summaryTokens
      };
      var at = seqIndex[marker.afterSeq];
      if (at == null) {
        blocks.push(block);
        return;
      }
      var insertAt = 0;
      for (var i = 0; i < blocks.length; i += 1) {
        if (blocks[i].id === 'b' + at) {
          insertAt = i + 1;
          break;
        }
      }
      blocks.splice(insertAt, 0, block);
    });

    return blocks;
  }

  function initialState() {
    return {
      ready: false,
      mode: 'mock',
      label: 'Mock',
      settings: null,
      sessions: [],
      session: null,
      sessionLoaded: false,
      blocks: [],
      run: null,
      status: 'idle',
      errorBar: null,
      collapsed: false,
      lastUsage: null,
      projections: {},
      renaming: null,
      searchQuery: '',
      searchLoading: false,
      searchResults: null,
      searchError: ''
    };
  }

  function withState(state, patch) {
    return Object.assign({}, state, patch);
  }

  function withRun(state, patch) {
    if (!state.run) return state;
    return withState(state, { run: Object.assign({}, state.run, patch) });
  }

  function newRun(runId, startedAt) {
    return {
      runId: runId,
      startedAt: startedAt,
      status: 'running',
      reasoning: '',
      firstTextAt: 0,
      segments: [],
      tools: {},
      toolOrder: [],
      flushed: {},
      usage: null,
      committed: false
    };
  }

  function pushUserBlock(state, text) {
    var block = {
      kind: 'user',
      id: 'u' + state.blocks.length + '-' + Date.now(),
      text: text,
      createdAt: Date.now()
    };
    return state.blocks.concat([block]);
  }

  /* Unflushed tool segments become committed tool blocks. */
  function flushTools(state, run) {
    if (!run) return state;
    var blocks = state.blocks;
    var flushed = Object.assign({}, run.flushed);
    var changed = false;
    run.segments.forEach(function (segment) {
      if (segment.kind !== 'tool' || flushed[segment.callId]) return;
      var tool = run.tools[segment.callId];
      if (!tool) return;
      flushed[segment.callId] = true;
      blocks = blocks.concat([toolBlock(tool)]);
      changed = true;
    });
    if (!changed) return state;
    return withState(state, {
      blocks: blocks,
      run: Object.assign({}, run, { flushed: flushed })
    });
  }

  function commitAssistant(state) {
    var run = state.run;
    if (!run) return state;
    var next = flushTools(state, run);
    var text = textOf(next.run.segments);
    if (!text && !next.run.reasoning) return next;
    var now = Date.now();
    var seconds = next.run.firstTextAt
      ? Math.max(1, Math.round((next.run.firstTextAt - next.run.startedAt) / 1000))
      : estimateReasoningSeconds(next.run.reasoning);
    var blocks = next.blocks.concat([
      {
        kind: 'assistant',
        id: 'a' + now,
        text: text,
        reasoning: next.run.reasoning,
        reasoningSeconds: seconds,
        tools: [],
        createdAt: now
      }
    ]);
    return withState(next, {
      blocks: blocks,
      run: Object.assign({}, next.run, { segments: [], committed: true })
    });
  }

  function finishRun(state, event) {
    var run = state.run;
    if (!run) return state;
    var reason = event.reason || { kind: 'completed' };
    var status = event.status || (reason.kind === 'completed' ? 'completed' : reason.kind);
    var next = run.segments.some(function (segment) {
      return segment.kind === 'tool';
    })
      ? flushTools(state, run)
      : state;

    if (!next.run.committed && textOf(next.run.segments)) {
      next = commitAssistant(next);
    }

    var durationMs = Math.max(0, Date.now() - next.run.startedAt);
    var blocks = next.blocks.slice();
    if (next.run.usage) {
      for (var i = blocks.length - 1; i >= 0; i -= 1) {
        if (blocks[i].kind === 'assistant') {
          blocks[i] = Object.assign({}, blocks[i], {
            usage: next.run.usage,
            durationMs: durationMs
          });
          break;
        }
      }
    }

    var patch = {
      blocks: blocks,
      run: null,
      status: status === 'completed' ? 'done' : 'error',
      lastUsage: next.run.usage || next.lastUsage
    };

    if (reason.kind === 'error') {
      patch.errorBar = {
        tone: 'error',
        title: '本轮执行失败',
        text: reason.message || event.finalText || '未知错误'
      };
    } else if (reason.kind === 'blocked') {
      patch.errorBar = {
        tone: 'warn',
        title: '本轮被拦截',
        text: reason.message || '请求未通过安全策略。'
      };
    } else if (reason.kind === 'max_steps') {
      patch.errorBar = {
        tone: 'warn',
        title: '达到步数上限',
        text: '已到 ' + reason.limit + ' 步上限，本轮结束。可以继续发一条消息让它接着做。'
      };
    } else if (reason.kind === 'max_tokens') {
      patch.errorBar = {
        tone: 'warn',
        title: '达到 token 上限',
        text: '本轮 token 预算（' + reason.limit + '）已用尽，结果可能不完整。'
      };
    } else if (reason.kind === 'aborted') {
      /* The turn is over, so the window is idle again; one system line records
       * why so the transcript does not just stop mid-sentence. */
      patch.status = 'idle';
      patch.blocks = blocks.concat([
        { kind: 'system', id: 'stop-' + Date.now(), text: '已停止（用户中止本轮）' }
      ]);
    }
    return withState(next, patch);
  }

  function handleTurnEvent(state, event) {
    if (!event || typeof event.type !== 'string') return state;

    switch (event.type) {
      case 'turn_started': {
        if (!state.run) return withState(state, { status: 'running' });
        return withRun(state, { runId: event.runId || state.run.runId });
      }

      case 'text_delta': {
        if (!state.run || typeof event.text !== 'string' || !event.text) return state;
        var run = state.run;
        return withRun(state, {
          segments: appendDelta(run.segments, event.text),
          firstTextAt: run.firstTextAt || Date.now()
        });
      }

      case 'reasoning_delta': {
        if (!state.run || typeof event.text !== 'string') return state;
        return withRun(state, {
          reasoning: state.run.reasoning + event.text,
          firstTextAt: state.run.firstTextAt || Date.now()
        });
      }

      case 'assistant_message': {
        var message = event.message || {};
        if (!state.run) return state;
        var committed = commitAssistant(state);
        if (committed === state) return state;
        var blocks = committed.blocks.slice();
        for (var i = blocks.length - 1; i >= 0; i -= 1) {
          if (blocks[i].kind === 'assistant' && !blocks[i].committed) {
            blocks[i] = Object.assign({}, blocks[i], {
              text: message.text || blocks[i].text,
              reasoning: message.reasoning || blocks[i].reasoning
            });
            break;
          }
        }
        return withState(committed, { blocks: blocks });
      }

      case 'tool_call_started': {
        if (!state.run) return state;
        var callId = event.callId;
        if (!callId) return state;
        var tools = Object.assign({}, state.run.tools);
        tools[callId] = {
          callId: callId,
          name: event.name || 'tool',
          arguments: event.arguments || '',
          content: null,
          isError: false,
          durationMs: null,
          status: 'running'
        };
        return withRun(state, {
          tools: tools,
          toolOrder: state.run.toolOrder.concat([callId]),
          segments: state.run.segments.concat([{ kind: 'tool', callId: callId }])
        });
      }

      case 'tool_finished': {
        if (!state.run) return state;
        var running = state.run.tools[event.callId];
        if (!running) return state;
        var done = {
          callId: event.callId,
          name: event.name || running.name,
          arguments: running.arguments,
          content: event.content == null ? '' : event.content,
          isError: !!event.isError,
          durationMs: event.durationMs == null ? null : event.durationMs,
          status: event.isError ? 'error' : 'done'
        };
        var updatedTools = Object.assign({}, state.run.tools);
        updatedTools[event.callId] = done;
        return withRun(state, { tools: updatedTools });
      }

      case 'usage': {
        if (!state.run) return state;
        return withRun(state, {
          usage: {
            inputTokens: Number(event.inputTokens) || 0,
            outputTokens: Number(event.outputTokens) || 0
          }
        });
      }

      case 'compacted': {
        var marker = {
          kind: 'compaction',
          id: event.id || 'c' + Date.now(),
          covered: Number(event.covered) || 0,
          summaryTokens: Number(event.summaryTokens) || 0
        };
        return withState(state, { blocks: state.blocks.concat([marker]) });
      }

      case 'turn_finished':
        return finishRun(state, event);

      case 'error': {
        return withState(state, {
          errorBar: {
            tone: 'error',
            title: '运行出错',
            text: event.message || '未知错误'
          },
          status: 'error'
        });
      }

      default:
        return state;
    }
  }

  function reduce(state, action) {
    switch (action.type) {
      case 'boot/mode':
        return withState(state, { mode: action.mode, label: action.label });

      case 'boot/settings':
        return withState(state, { settings: action.settings || null });

      case 'boot/ready':
        return withState(state, { ready: true });

      case 'sessions/set':
        return withState(state, { sessions: Array.isArray(action.sessions) ? action.sessions : [] });

      case 'session/select': {
        var load = action.load || {};
        return withState(state, {
          session: {
            id: load.id || action.sessionId,
            title: load.title || null,
            cwd: load.cwd || '',
            createdAt: toMillis(load.createdAt),
            lastSeq: load.lastSeq || 0,
            draft: !!load.draft
          },
          blocks: blocksFrom(load.messages, load.compactions),
          projections: load.projections || {},
          sessionLoaded: true,
          run: null,
          status: 'idle',
          errorBar: null
        });
      }

      case 'session/draft': {
        var draft = action.session || {};
        return withState(state, {
          session: {
            id: draft.id,
            title: null,
            cwd: draft.cwd || '',
            createdAt: toMillis(draft.createdAt),
            lastSeq: 0,
            draft: true
          },
          blocks: [],
          projections: {},
          sessionLoaded: true,
          run: null,
          status: 'idle',
          errorBar: null
        });
      }

      case 'session/projections':
        var loaded = action.load || {};
        return withState(state, {
          projections: loaded.projections || {},
          /* A session created in this window starts as a draft with no cwd;
           * the first projection reload is where its real cwd arrives. */
          session:
            state.session && !state.session.cwd && loaded.cwd
              ? Object.assign({}, state.session, { cwd: loaded.cwd })
              : state.session
        });

      case 'session/title':
        if (!state.session) return state;
        return withState(state, {
          session: Object.assign({}, state.session, { title: action.title || null })
        });

      case 'session/adopt': {
        if (!state.session) return state;
        return withState(state, {
          session: Object.assign({}, state.session, {
            id: action.sessionId || state.session.id,
            title: action.title || state.session.title,
            draft: false
          })
        });
      }

      case 'run/start': {
        var text = action.prompt || '';
        return withState(state, {
          blocks: pushUserBlock(state, text),
          run: newRun(action.runId || '', Date.now()),
          status: 'running',
          errorBar: null
        });
      }

      case 'run/event':
        return handleTurnEvent(state, action.event);

      case 'run/aborting':
        if (!state.run) return state;
        return withRun(state, { status: 'aborting' });

      case 'run/fail': {
        return withState(state, {
          run: null,
          status: 'error',
          errorBar: {
            tone: 'error',
            title: '无法发起本轮请求',
            text: action.message || '未知错误'
          }
        });
      }

      case 'error/dismiss':
        return withState(state, { errorBar: null });

      case 'ui/collapsed':
        return withState(state, { collapsed: !!action.collapsed });

      case 'ui/rename':
        return withState(state, { renaming: action.id || null });

      case 'search/query': {
        var query = typeof action.query === 'string' ? action.query : '';
        return withState(state, {
          searchQuery: query,
          searchLoading: !!action.loading && query !== '',
          searchError: '',
          searchResults: query ? state.searchResults : null
        });
      }

      case 'search/result': {
        if (action.query !== state.searchQuery) return state;
        var payload = action.results;
        var hits = Array.isArray(payload) ? payload : payload && Array.isArray(payload.hits) ? payload.hits : [];
        return withState(state, {
          searchLoading: false,
          searchError: '',
          searchResults: { query: action.query, hits: hits }
        });
      }

      case 'search/error': {
        if (action.query !== state.searchQuery) return state;
        return withState(state, {
          searchLoading: false,
          searchError: action.message || '搜索失败',
          searchResults: []
        });
      }

      default:
        return state;
    }
  }

  DR.state = {
    initialState: initialState,
    reduce: reduce,
    blocksFrom: blocksFrom,
    toMillis: toMillis,
    estimateTokens: estimateTokens,
    estimateReasoningSeconds: estimateReasoningSeconds,
    toolBlock: toolBlock,

    createStore: function () {
      var state = initialState();
      var listeners = [];

      return {
        get: function () {
          return state;
        },
        dispatch: function (action) {
          var next = reduce(state, action || {});
          if (next === state) return state;
          state = next;
          listeners.forEach(function (fn) {
            fn(state);
          });
          return state;
        },
        subscribe: function (fn) {
          listeners.push(fn);
          return function () {
            listeners = listeners.filter(function (item) {
              return item !== fn;
            });
          };
        }
      };
    }
  };
})(window);
