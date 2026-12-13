/** 左侧会话栏：品牌行、新会话按钮、会话列表（含行内重命名/删除）、搜索（最近 + 全文命中）、
 * 底部设置入口；收起后换成 56px 图标轨道（rail），只留新会话/搜索/设置三个图标。
 * 所有动作都是回调，状态由 App 持有；搜索输入每次按键都上抛，防抖/丢弃过期结果在 App/store 侧。
 * 收起时内容用 aria-hidden 隐藏（display 在 CSS），DOM 保留以避免列表重建。
 */
import { useEffect, useRef } from "react";
import type { ReactNode } from "react";
import { toMillis } from "../store";
import type { SearchHit, SessionSummary } from "../types";

/** 会话栏入参；sessions 是已排序的摘要列表，搜索态与列表态互斥展示。 */
export interface SidebarProps {
  /** 会话摘要列表（App 已排序）。 */
  sessions: SessionSummary[];
  /** 当前选中的会话 id；null 表示草稿态。 */
  currentId: string | null;
  /** 正在跑一轮的会话 id（含后台会话），用于显示脉冲点。 */
  runningIds: string[];
  /** 运行时覆盖显示的行标题（定时触发显示 schedule: <id>）；缺省用会话标题。 */
  runTitles: Record<string, string>;
  /** 侧栏是否折叠。 */
  collapsed: boolean;
  /** 是否窄屏抽屉形态（<768px）：收起按钮语义变成“关闭抽屉”。 */
  narrow: boolean;
  /** 正在行内重命名的会话 id；null 表示没有。 */
  renamingId: string | null;
  /** 搜索框的值（受控）。 */
  searchQuery: string;
  /** 搜索请求是否在途。 */
  searchLoading: boolean;
  /** 搜索结果；null 表示还没发起搜索。 */
  searchResults: SearchHit[] | null;
  /** 搜索失败文案；空串表示无错误。 */
  searchError: string;
  /** 数据来源标签（tauri / mock），显示在底部。 */
  modeLabel: string;
  /** 版本号，显示在底部。 */
  version: string;
  onNew(): void;
  onSelect(id: string): void;
  onStartRename(id: string): void;
  onRename(id: string, title: string): void;
  onCancelRename(): void;
  onDelete(id: string, title: string | null): void;
  onSearch(query: string): void;
  onCollapse(): void;
  /** 从图标轨道展开侧栏（轨道里点“搜索”时先展开再聚焦）。 */
  onExpand(): void;
  onSettings(): void;
}

/** 图标占位：sprite 定义在 index.html，这里只生成 <use> 引用。 */
function Icon({ name }: { name: string }) {
  return (
    <svg className="icon" aria-hidden="true">
      <use href={"#i-" + name} />
    </svg>
  );
}

/** 会话时间 → 相对文案：1 分钟内“刚刚”，之后分钟/小时/天，超过一周显示日期。 */
function relativeTime(millis: number): string {
  const diff = Date.now() - (Number(millis) || 0);
  if (diff < 60000) return "刚刚";
  if (diff < 3600000) return Math.max(1, Math.round(diff / 60000)) + " 分钟前";
  if (diff < 86400000) return Math.round(diff / 3600000) + " 小时前";
  if (diff < 604800000) return Math.round(diff / 86400000) + " 天前";
  const date = new Date(millis);
  return date.getMonth() + 1 + " 月 " + date.getDate() + " 日";
}

/** 搜索结果条目里显示的消息角色。 */
function roleLabel(role: string): string {
  if (role === "user") return "你";
  if (role === "assistant") return "助手";
  if (role === "tool") return "工具";
  if (role === "system") return "系统";
  return role || "";
}

/* 与旧 appendHighlighted() 相同的算法：大小写不敏感的子串匹配包 <mark>，
 * 其余部分作为纯文本节点插入（React 会自动转义，不能拼 HTML 字符串）。 */
function highlight(text: string, query: string): ReactNode[] {
  const source = String(text || "");
  const needle = String(query || "");
  if (!needle) return [source];
  const nodes: ReactNode[] = [];
  const lower = source.toLowerCase();
  const target = needle.toLowerCase();
  let at = 0;
  let key = 0;
  while (at < source.length) {
    const hit = lower.indexOf(target, at);
    if (hit < 0) break;
    if (hit > at) nodes.push(source.slice(at, hit));
    nodes.push(<mark key={key}>{source.slice(hit, hit + needle.length)}</mark>);
    key += 1;
    at = hit + needle.length;
  }
  if (at < source.length) nodes.push(source.slice(at));
  return nodes;
}

/* 行内重命名输入框自己管理焦点：后台会话刷新导致行重渲染时，列表不能把焦点抢走。
 * 用 defaultValue 受控一次即可，避免每次父层刷新都覆盖用户正在输入的内容。 */
function RenameInput({
  sessionId,
  title,
  onRename,
  onCancelRename,
}: {
  sessionId: string;
  title: string | null;
  onRename(id: string, title: string): void;
  onCancelRename(): void;
}) {
  const inputRef = useRef<HTMLInputElement>(null);
  useEffect(() => {
    const input = inputRef.current;
    if (!input) return;
    input.focus();
    input.select();
  }, []);
  return (
    <input
      ref={inputRef}
      className="session-rename-input"
      type="text"
      defaultValue={title || ""}
      maxLength={60}
      aria-label="会话标题"
      autoComplete="off"
      spellCheck={false}
      onClick={(event) => event.stopPropagation()}
      onKeyDown={(event) => {
        if (event.key === "Enter") {
          event.preventDefault();
          const value = event.currentTarget.value.trim();
          if (!value) {
            event.currentTarget.focus();
            return;
          }
          onRename(sessionId, value);
        } else if (event.key === "Escape") {
          event.preventDefault();
          event.stopPropagation();
          onCancelRename();
        }
      }}
    />
  );
}

/** 会话栏；搜索框有值时用命中列表替换“最近”列表，两者不并存。 */
export function Sidebar({
  sessions,
  currentId,
  runningIds,
  runTitles,
  collapsed,
  narrow,
  renamingId,
  searchQuery,
  searchLoading,
  searchResults,
  searchError,
  modeLabel,
  version,
  onNew,
  onSelect,
  onStartRename,
  onRename,
  onCancelRename,
  onDelete,
  onSearch,
  onCollapse,
  onExpand,
  onSettings,
}: SidebarProps) {
  const query = searchQuery.trim();
  const searchActive = query !== "";
  const hits = searchResults && Array.isArray(searchResults) ? searchResults : [];

  /* 搜索态占位文案的优先级：加载中 > 错误 > 无结果 > 命中总数。 */
  let searchEmptyText = "";
  if (searchActive) {
    if (searchLoading) searchEmptyText = "搜索中…";
    else if (searchError) searchEmptyText = searchError;
    else if (hits.length === 0) searchEmptyText = "没有找到匹配的会话";
    else searchEmptyText = "共 " + hits.length + " 条匹配";
  }

  /* 轨道里的“搜索”：先展开侧栏，等 DOM 从 display:none 回来后再聚焦搜索框。 */
  const focusSearch = () => {
    onExpand();
    window.setTimeout(() => {
      const input = document.getElementById("searchInput") as HTMLInputElement | null;
      input?.focus();
    }, 0);
  };

  return (
    <aside
      className="sidebar"
      id="sidebar"
      aria-label="会话侧栏"
      data-collapsed={collapsed ? "true" : "false"}
    >
      <div className="sidebar-head">
        <div className="sidebar-brand">
          <span className="brand-mark" aria-hidden="true">
            <svg className="brand-logo" viewBox="0 0 100 100">
              <use href="#i-mark" />
            </svg>
          </span>
          <span className="sidebar-brand-name">DeepRusting</span>
          <span className="sidebar-brand-version" title={"版本 " + version}>
            {version}
          </span>
        </div>
        <button
          className="icon-btn sidebar-collapse"
          id="sidebarCollapse"
          type="button"
          aria-label={narrow ? "关闭侧栏" : "收起侧栏"}
          title={narrow ? "关闭侧栏" : "收起侧栏"}
          onClick={onCollapse}
        >
          <Icon name={narrow ? "x" : "panel"} />
        </button>
      </div>

      <div className="sidebar-content" aria-hidden={collapsed || undefined}>
        {/* 收起时整块内容留在 DOM 但被 CSS 隐藏：列表、搜索框、设置按钮的 id 都不失效。 */}

      <div className="sidebar-new">
        <button className="new-session" id="newSessionBtn" type="button" onClick={onNew}>
          <Icon name="plus" />
          <span>新会话</span>
        </button>
      </div>

      <nav className="session-scroll" id="sessionScroll" aria-label="会话列表">
        <div className="sidebar-search">
          <svg className="icon sidebar-search-icon" aria-hidden="true">
            <use href="#i-search" />
          </svg>
          <input
            className="sidebar-search-input"
            id="searchInput"
            type="search"
            placeholder="搜索会话…"
            aria-label="搜索会话"
            autoComplete="off"
            autoCapitalize="off"
            spellCheck={false}
            value={searchQuery}
            onChange={(event) => onSearch(event.currentTarget.value)}
          />
        </div>
        <p className="sidebar-section-label" id="sessionGroupLabel" hidden={searchActive}>
          最近
        </p>
        <div className="session-list" id="sessionList" role="list" hidden={searchActive}>
          {sessions.map((session) => {
            const renaming = renamingId === session.id;
            const current = currentId === session.id;
            const running = runningIds.includes(session.id);
            const runLabel = runTitles[session.id] || "";
            const label = runLabel || session.title || "新会话";
            return (
              <div
                key={session.id}
                className={renaming ? "session-item is-renaming" : "session-item"}
                role="listitem"
                data-id={session.id}
                data-running={running ? "true" : undefined}
                tabIndex={0}
                title={label}
                aria-current={current ? "true" : undefined}
                onClick={(event) => {
                  const target = event.target as HTMLElement;
                  if (!target || typeof target.closest !== "function") return;
                  if (target.closest(".session-rename-input")) return;
                  if (target.closest("[data-act]")) return;
                  /* 点击列表其他位置等同放弃行内重命名（与旧页面一致）。 */
                  if (renamingId) onCancelRename();
                  onSelect(session.id);
                }}
                onKeyDown={(event) => {
                  if (event.target !== event.currentTarget) return;
                  if (event.key !== "Enter" && event.key !== " ") return;
                  event.preventDefault();
                  if (renamingId) onCancelRename();
                  onSelect(session.id);
                }}
              >
                {renaming ? (
                  <RenameInput
                    sessionId={session.id}
                    title={session.title}
                    onRename={onRename}
                    onCancelRename={onCancelRename}
                  />
                ) : (
                  <>
                    <span className="session-item-title">{runLabel || session.title || "未命名会话"}</span>
                    {running ? <span className="session-run-dot" aria-hidden="true" /> : null}
                    <span className="session-item-time">
                      {relativeTime(toMillis(session.createdAt))}
                    </span>
                    <span className="session-item-actions">
                      <button
                        className="mini-btn"
                        type="button"
                        data-act="rename"
                        aria-label="重命名会话"
                        title="重命名会话"
                        onClick={(event) => {
                          event.stopPropagation();
                          onStartRename(session.id);
                        }}
                      >
                        <Icon name="pencil" />
                      </button>
                      <button
                        className="mini-btn"
                        type="button"
                        data-act="delete"
                        aria-label="删除会话"
                        title="删除会话"
                        onClick={(event) => {
                          event.stopPropagation();
                          onDelete(session.id, session.title);
                        }}
                      >
                        <Icon name="trash" />
                      </button>
                    </span>
                  </>
                )}
              </div>
            );
          })}
        </div>
        <p className="session-empty" id="sessionEmpty" hidden={searchActive || sessions.length > 0}>
          还没有会话
        </p>
        <div className="search-results" id="searchResults" role="list" hidden={!searchActive}>
          {searchActive
            ? hits.map((hit) => (
                <button
                  key={hit.session_id + "@" + hit.seq}
                  className="search-hit"
                  type="button"
                  data-session-id={hit.session_id}
                  data-seq={String(hit.seq || 0)}
                  onClick={() => onSelect(hit.session_id)}
                >
                  <span className="search-hit-head">
                    <span className="search-hit-title">{hit.title || "未命名会话"}</span>
                    <span className="search-hit-role">{roleLabel(hit.role)}</span>
                  </span>
                  <span className="search-hit-snippet">{highlight(hit.snippet || "", query)}</span>
                </button>
              ))
            : null}
        </div>
        <p className="search-state" id="searchEmpty" role="status" hidden={!searchActive}>
          {searchEmptyText}
        </p>
      </nav>

      <div className="sidebar-foot">
        <button className="foot-btn" id="settingsBtn" type="button" aria-label="打开设置" onClick={onSettings}>
          <Icon name="gear" />
          <span>设置</span>
        </button>
        <p className="sidebar-version">
          <span id="versionBadge">{version}</span>
          <span className="sidebar-version-sep" aria-hidden="true">
            ·
          </span>
          <span className="sidebar-engine">
            <span className="sidebar-engine-dot" aria-hidden="true" />
            <span id="modeBadge" title={"数据来源：" + modeLabel}>
              {modeLabel}
            </span>
          </span>
        </p>
      </div>
      </div>

      {/* 收起轨道：只留图标，内容区的可见 id 都不在这里重复。 */}
      <div className="sidebar-rail" aria-hidden={collapsed ? undefined : true}>
        <button
          className="rail-btn"
          id="railNewBtn"
          type="button"
          aria-label="新会话"
          title="新会话"
          onClick={onNew}
        >
          <Icon name="plus" />
        </button>
        <button
          className="rail-btn"
          id="railSearchBtn"
          type="button"
          aria-label="搜索会话"
          title="搜索会话"
          onClick={focusSearch}
        >
          <Icon name="search" />
        </button>
        <button
          className="rail-btn"
          id="railSettingsBtn"
          type="button"
          aria-label="打开设置"
          title="打开设置"
          onClick={onSettings}
        >
          <Icon name="gear" />
        </button>
      </div>
    </aside>
  );
}

export default Sidebar;
