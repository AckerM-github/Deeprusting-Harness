/** 顶部标题栏：品牌区、模型/状态 chip、主题/检查器开关与 Windows 窗口按钮。
 * 窗口拖拽与双击最大化的事件在 App（要区分按钮与拖拽区），本组件只透传。
 * 图标全部引用 index.html 里的 symbol sprite（<use href="#i-xxx">）。
 */
import type { MouseEvent, PointerEvent } from "react";
import type { TurnStatus } from "../types";

/** 顶栏入参；所有开关都是纯回调，组件自身不持有状态。 */
export interface TopbarProps {
  /** 当前模型名，直接显示在 chip 里。 */
  model: string;
  /** 本轮状态机状态，决定状态点的颜色与文案。 */
  status: TurnStatus;
  /** 侧栏是否折叠：折叠时显示展开按钮。 */
  collapsed: boolean;
  /** 是否深色主题：决定主题按钮的图标与提示。 */
  dark: boolean;
  /** 窗口是否最大化：决定按钮图标与“还原”文案。 */
  maximized: boolean;
  /** 检查器是否展开。 */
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

/** 轮次状态 → 中文文案。 */
const STATUS_LABEL: Record<TurnStatus, string> = {
  idle: "空闲",
  running: "运行中",
  aborting: "正在停止",
  done: "已完成",
  error: "出错",
};

/** 图标占位：sprite 定义在 index.html，这里只生成 <use> 引用。 */
function Icon({ name }: { name: string }) {
  return (
    <svg className="icon" aria-hidden="true">
      <use href={"#i-" + name} />
    </svg>
  );
}

/** 顶栏。 */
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
  /* 中止过程中状态点仍显示“运行中”（点还是亮的），只有文案变成“正在停止”，
   * 避免用户以为进程立刻退出了。 */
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
