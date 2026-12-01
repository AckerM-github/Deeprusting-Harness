/* DeepRusting — safe mini markdown renderer (no dependency, no raw HTML).
 * Escape first, then only emit tags this file builds itself, so user text can
 * never inject markup. Backticks come from String.fromCharCode(96). */
(function (global) {
  'use strict';

  var DR = (global.DR = global.DR || {});
  var PH = '\u0001';
  var BT = String.fromCharCode(96);
  var ESC = { '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' };
  var IDENT = /^[A-Za-z_$\u4e00-\u9fa5][\w$\u4e00-\u9fa5]*/;
  var KEYWORD = /^(?:as|async|await|break|case|catch|class|const|continue|crate|def|do|dyn|elif|else|enum|except|export|extern|false|fn|for|from|func|if|impl|import|in|interface|let|loop|match|mod|move|mut|new|None|null|package|pass|pub|raise|ref|return|self|Self|static|struct|super|switch|throw|trait|true|try|type|un|unsafe|use|var|void|where|while|yield)$/;
  var HASH_COMMENT = /^(?:py|python|sh|bash|shell|zsh|toml|yaml|yml|rb|ruby|r|ini|conf|dockerfile|makefile)$/;
  var FENCE_OPEN = new RegExp('^\\s{0,3}(' + BT + '{3,}|~{3,})\\s*([^\\s' + BT + ']*)\\s*$');
  var FENCE_CLOSE = new RegExp('^\\s{0,3}(?:' + BT + '{3,}|~{3,})\\s*$');
  var INLINE_CODE = new RegExp(BT + '([^' + BT + ']+)' + BT, 'g');
  var COPY_ICON =
    '<svg class="icon" aria-hidden="true" viewBox="0 0 16 16"><rect x="5.9" y="5.9" width="7.3" height="7.3" rx="1.6"/>' +
    '<path d="M10.4 5.7V4.2c0-.8-.6-1.4-1.4-1.4H4.2c-.8 0-1.4.6-1.4 1.4V9c0 .8.6 1.4 1.4 1.4h1.5"/></svg>';

  function esc(text) {
    return String(text == null ? '' : text).replace(/[&<>"]/g, function (c) { return ESC[c]; });
  }

  function span(cls, text) {
    return '<span class="tok-' + cls + '">' + esc(text) + '</span>';
  }

  /* Tiny highlighter; anything unrecognised is escaped and passed through. */
  function highlight(code, lang) {
    var hash = HASH_COMMENT.test(lang);
    var out = '';
    var i = 0;
    var n = code.length;
    var m;
    while (i < n) {
      var ch = code.charAt(i);
      var pair = code.substr(i, 2);
      if (pair === '/*') {
        var blockEnd = code.indexOf('*/', i + 2);
        blockEnd = blockEnd < 0 ? n : blockEnd + 2;
        out += span('comment', code.slice(i, blockEnd));
        i = blockEnd;
      } else if (pair === '//' || (hash && ch === '#')) {
        var lineEnd = code.indexOf('\n', i);
        lineEnd = lineEnd < 0 ? n : lineEnd;
        out += span('comment', code.slice(i, lineEnd));
        i = lineEnd;
      } else if (ch === '"' || ch === "'" || ch === BT) {
        var j = i + 1;
        while (j < n && code.charAt(j) !== ch && code.charAt(j) !== '\n') {
          j += code.charAt(j) === '\\' ? 2 : 1;
        }
        out += span('string', code.slice(i, Math.min(j + 1, n)));
        i = Math.min(j + 1, n);
      } else if (/[0-9]/.test(ch) && !/[\w$.]/.test(code.charAt(i - 1))) {
        m = /^(?:0x[\da-fA-F_]+|\d[\d_]*\.?[\d_]*(?:[eE][+-]?\d+)?)/.exec(code.slice(i));
        if (m) {
          out += span('number', m[0]);
          i += m[0].length;
        } else {
          out += esc(ch);
          i += 1;
        }
      } else if ((m = IDENT.exec(code.slice(i)))) {
        if (KEYWORD.test(m[0])) out += span('keyword', m[0]);
        else if (/^\s*\(/.test(code.slice(i + m[0].length))) out += span('function', m[0]);
        else out += esc(m[0]);
        i += m[0].length;
      } else {
        out += esc(ch);
        i += 1;
      }
    }
    return out;
  }

  function codeBlock(code, lang) {
    var label = String(lang || 'text').toLowerCase();
    return '<div class="code-block"><div class="code-head"><span class="code-lang">' + esc(label) + '</span>' +
      '<button type="button" class="code-copy" data-code="' + esc(code) +
      '" aria-label="复制代码" title="复制代码">' + COPY_ICON + '<span>复制</span></button></div>' +
      '<pre class="code-pre scroll-elevated"><code>' + highlight(code, label) + '</code></pre></div>';
  }

  function inline(raw) {
    var codes = [];
    var text = String(raw == null ? '' : raw).replace(INLINE_CODE, function (whole, code) {
      codes.push(code);
      return PH + 'C' + (codes.length - 1) + PH;
    });
    text = esc(text);
    text = text.replace(/\[([^\]]+)\]\(([^)\s]+)\)/g, function (whole, label, url) {
      return /^(?:https?:|mailto:)/i.test(url)
        ? '<a href="' + esc(url) + '" target="_blank" rel="noreferrer noopener">' + label + '</a>'
        : label;
    });
    text = text.replace(/\*\*([^*\n]+)\*\*/g, '<strong>$1</strong>');
    text = text.replace(/(^|[^*])\*([^*\n]+)\*(?=[^*]|$)/g, '$1<em>$2</em>');
    text = text.replace(/~~([^~\n]+)~~/g, '<del>$1</del>');
    return text.replace(new RegExp(PH + 'C(\\d+)' + PH, 'g'), function (whole, index) {
      return '<code>' + esc(codes[Number(index)]) + '</code>';
    });
  }

  function isBlockStart(line) {
    return FENCE_OPEN.test(line) ||
      /^\s{0,3}#{1,4}\s+/.test(line) ||
      /^\s{0,3}>\s?/.test(line) ||
      /^\s{0,3}(?:[-*+]|\d{1,3}[.)])\s+/.test(line) ||
      /^\s{0,3}(?:-{3,}|\*{3,}|_{3,})\s*$/.test(line);
  }

  function blocks(text) {
    var lines = text.split('\n');
    var out = '';
    var i = 0;
    while (i < lines.length) {
      var line = lines[i];
      var fence = FENCE_OPEN.exec(line);
      if (fence) {
        var body = [];
        i += 1;
        while (i < lines.length && !FENCE_CLOSE.test(lines[i])) {
          body.push(lines[i]);
          i += 1;
        }
        i += 1;
        out += codeBlock(body.join('\n'), fence[2]);
        continue;
      }
      if (!line.trim()) {
        i += 1;
        continue;
      }
      var heading = /^\s{0,3}(#{1,4})\s+(.*)$/.exec(line);
      if (heading) {
        out += '<h' + heading[1].length + '>' + inline(heading[2]) + '</h' + heading[1].length + '>';
        i += 1;
        continue;
      }
      if (/^\s{0,3}(?:-{3,}|\*{3,}|_{3,})\s*$/.test(line)) {
        out += '<hr/>';
        i += 1;
        continue;
      }
      if (/^\s{0,3}>\s?/.test(line)) {
        var quote = [];
        while (i < lines.length && /^\s{0,3}>\s?/.test(lines[i])) {
          quote.push(lines[i].replace(/^\s{0,3}>\s?/, ''));
          i += 1;
        }
        out += '<blockquote>' + blocks(quote.join('\n')) + '</blockquote>';
        continue;
      }
      var item = /^\s{0,3}([-*+]|\d{1,3}[.)])\s+/.exec(line);
      if (item) {
        var ordered = /\d/.test(item[1]);
        var tag = ordered ? 'ol' : 'ul';
        var items = [];
        while (i < lines.length) {
          var bullet = /^\s{0,3}(?:[-*+]|\d{1,3}[.)])\s+(.*)$/.exec(lines[i]);
          if (!bullet) {
            if (!lines[i].trim()) {
              i += 1;
              continue;
            }
            break;
          }
          var content = bullet[1];
          i += 1;
          while (i < lines.length && /^\s{2,}\S/.test(lines[i]) &&
                 !/^\s{0,3}(?:[-*+]|\d{1,3}[.)])\s+/.test(lines[i])) {
            content += ' ' + lines[i].trim();
            i += 1;
          }
          items.push('<li>' + inline(content) + '</li>');
        }
        out += '<' + tag + '>' + items.join('') + '</' + tag + '>';
        continue;
      }
      var para = [line];
      i += 1;
      while (i < lines.length && lines[i].trim() && !isBlockStart(lines[i])) {
        para.push(lines[i]);
        i += 1;
      }
      out += '<p>' + inline(para.join('\n')) + '</p>';
    }
    return out;
  }

  DR.markdown = {
    render: function (source) {
      return source ? blocks(String(source).replace(/\r\n?/g, '\n')) : '';
    },
    escape: esc
  };
})(window);
