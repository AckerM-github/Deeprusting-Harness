import { useEffect, useRef } from "react";
import type { ReactNode } from "react";
import { toMillis } from "../store";
import type { SearchHit, SessionSummary } from "../types";

export interface SidebarProps {
  sessions: SessionSummary[];
  currentId: string | null;
  collapsed: boolean;
  renamingId: string | null;
  searchQuery: string;
  searchLoading: boolean;
  searchResults: SearchHit[] | null;
  searchError: string;
  modeLabel: string;
  version: string;
  onNew(): void;
  onSelect(id: string): void;
  onStartRename(id: string): void;
  onRename(id: string, title: string): void;
  onCancelRename(): void;
  onDelete(id: string, title: string | null): void;
  onSearch(query: string): void;
  onCollapse(): void;
  onSettings(): void;
}

/* icon sprite lives in index.html; every glyph is a <use> reference */
function Icon({ name }: { name: string }) {
  return (
    <svg className="icon" aria-hidden="true">
      <use href={"#i-" + name} />
    </svg>
  );
}

function relativeTime(millis: number): string {
  const diff = Date.now() - (Number(millis) || 0);
  if (diff < 60000) return "刚刚";
  if (diff < 3600000) return Math.max(1, Math.round(diff / 60000)) + " 分钟前";
  if (diff < 86400000) return Math.round(diff / 3600000) + " 小时前";
  if (diff < 604800000) return Math.round(diff / 86400000) + " 天前";
  const date = new Date(millis);
  return date.getMonth() + 1 + " 月 " + date.getDate() + " 日";
}

function roleLabel(role: string): string {
  if (role === "user") return "你";
  if (role === "assistant") return "助手";
  if (role === "tool") return "工具";
  if (role === "system") return "系统";
  return role || "";
}

/* same algorithm as the legacy appendHighlighted(): case-insensitive
 * substring matches wrapped in <mark>, plain text in between */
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

/* The inline editor keeps its own focus: the list must not steal it when a
 * background session refresh re-renders the row. */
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

export function Sidebar({
  sessions,
  currentId,
  collapsed,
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
  onSettings,
}: SidebarProps) {
  const query = searchQuery.trim();
  const searchActive = query !== "";
  const hits = searchResults && Array.isArray(searchResults) ? searchResults : [];

  let searchEmptyText = "";
  if (searchActive) {
    if (searchLoading) searchEmptyText = "搜索中…";
    else if (searchError) searchEmptyText = searchError;
    else if (hits.length === 0) searchEmptyText = "没有找到匹配的会话";
    else searchEmptyText = "共 " + hits.length + " 条匹配";
  }

  return (
    <aside className="sidebar" id="sidebar" aria-label="会话侧栏" aria-hidden={collapsed || undefined}>
      <div className="sidebar-head">
        <span className="workspace-label">WORKSPACE</span>
        <button
          className="icon-btn sidebar-collapse"
          id="sidebarCollapse"
          type="button"
          aria-label="收起侧栏"
          title="收起侧栏"
          onClick={onCollapse}
        >
          <Icon name="panel" />
        </button>
      </div>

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
            return (
              <div
                key={session.id}
                className={renaming ? "session-item is-renaming" : "session-item"}
                role="listitem"
                data-id={session.id}
                tabIndex={0}
                title={session.title || "新会话"}
                aria-current={current ? "true" : undefined}
                onClick={(event) => {
                  const target = event.target as HTMLElement;
                  if (!target || typeof target.closest !== "function") return;
                  if (target.closest(".session-rename-input")) return;
                  if (target.closest("[data-act]")) return;
                  /* clicking elsewhere in the list abandons an inline rename */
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
                    <span className="session-item-title">{session.title || "未命名会话"}</span>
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
    </aside>
  );
}

export default Sidebar;
