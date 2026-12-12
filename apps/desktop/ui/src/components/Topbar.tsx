import type { MouseEvent, PointerEvent } from "react";
import type { TurnStatus } from "../types";

export interface TopbarProps {
  model: string;
  status: TurnStatus;
  collapsed: boolean;
  dark: boolean;
  maximized: boolean;
  inspectorOpen: boolean;
  onExpand(): void;
  onToggleInspector(): void;
  onToggleTheme(): void;
  onMinimize(): void;
  onMaximize(): void;
  onClose(): void;
  onPointerDown(event: PointerEvent<HTMLElement>): void;
  onDoubleClick(event: MouseEvent<HTMLElement>): void;
}

const STATUS_LABEL: Record<TurnStatus, string> = {
  idle: "空闲",
  running: "运行中",
  aborting: "正在停止",
  done: "已完成",
  error: "出错",
};

/* icon sprite lives in index.html; every glyph is a <use> reference */
function Icon({ name }: { name: string }) {
  return (
    <svg className="icon" aria-hidden="true">
      <use href={"#i-" + name} />
    </svg>
  );
}

export function Topbar({
  model,
  status,
  collapsed,
  dark,
  maximized,
  inspectorOpen,
  onExpand,
  onToggleInspector,
  onToggleTheme,
  onMinimize,
  onMaximize,
  onClose,
  onPointerDown,
  onDoubleClick,
}: TopbarProps) {
  /* the pill keeps reporting "running" while aborting, only the label changes */
  const pillState = status === "aborting" ? "running" : status;
  const label = STATUS_LABEL[status] || STATUS_LABEL.idle;
  const themeTitle = dark ? "切换到浅色" : "切换到深色";
  return (
    <header
      className="topbar"
      id="topbar"
      data-tauri-drag-region="deep"
      onPointerDown={onPointerDown}
      onDoubleClick={onDoubleClick}
    >
      <button
        className="icon-btn topbar-expand"
        id="sidebarExpand"
        type="button"
        aria-label="展开侧栏"
        title="展开侧栏"
        hidden={!collapsed}
        onClick={onExpand}
      >
        <Icon name="panel" />
      </button>
      <div className="brand" id="brand" data-tauri-drag-region="deep">
        <span className="brand-mark" aria-hidden="true">
          <svg className="brand-logo" viewBox="0 0 100 100">
            <use href="#i-mark" />
          </svg>
        </span>
        <span className="brand-name">DeepRusting</span>
        <span className="brand-badge">CORE</span>
        <span className="brand-tag">Rust 编码 agent</span>
      </div>
      <div className="topbar-chips">
        <div className="chip chip-model" title="当前模型">
          <span className="chip-key">模型</span>
          <span className="chip-value" id="modelChip">
            {model}
          </span>
        </div>
        <div className="chip chip-status" id="statusPill" data-state={pillState} title="本轮状态">
          <span className="status-dot" aria-hidden="true" />
          <span className="status-label" id="statusLabel">
            {label}
          </span>
        </div>
      </div>
      <div className="topbar-right">
        <button
          className={"icon-btn inspector-btn" + (inspectorOpen ? " is-active" : "")}
          id="inspectorToggle"
          type="button"
          aria-label={inspectorOpen ? "收起检查器" : "展开检查器"}
          aria-pressed={inspectorOpen}
          title={inspectorOpen ? "收起检查器 (Ctrl+J)" : "展开检查器 (Ctrl+J)"}
          onClick={onToggleInspector}
        >
          <Icon name="panel" />
        </button>
        <button
          className="icon-btn theme-btn"
          id="themeToggle"
          type="button"
          aria-label={themeTitle}
          title={themeTitle}
          onClick={onToggleTheme}
        >
          <Icon name={dark ? "sun" : "moon"} />
        </button>
        <div className="window-controls" id="windowControls" aria-label="窗口控制">
          <button
            className="window-btn"
            id="winMin"
            type="button"
            aria-label="最小化"
            title="最小化"
            onClick={onMinimize}
          >
            <Icon name="win-min" />
          </button>
          <button
            className="window-btn"
            id="winMax"
            type="button"
            aria-label={maximized ? "还原" : "最大化"}
            title={maximized ? "还原" : "最大化"}
            onClick={onMaximize}
          >
            <Icon name={maximized ? "win-restore" : "win-max"} />
          </button>
          <button
            className="window-btn window-btn-close"
            id="winClose"
            type="button"
            aria-label="关闭"
            title="关闭"
            onClick={onClose}
          >
            <Icon name="x" />
          </button>
        </div>
      </div>
    </header>
  );
}

export default Topbar;
