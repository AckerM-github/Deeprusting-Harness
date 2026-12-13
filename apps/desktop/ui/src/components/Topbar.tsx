/** 顶部标题栏：品牌（mark + 名 + CORE）、拖动区、主题切换与 Windows 窗口按钮。
 * 模型 chip 已迁到 composer 控制行、状态 chip 已迁到会话头部，顶栏中段整块留给拖动。
 * 窗口拖拽与双击最大化的事件在 App（要区分按钮与拖拽区），本组件只透传。
 * 图标全部引用 index.html 里的 symbol sprite（<use href="#i-xxx">）。
 */
import type { MouseEvent, PointerEvent } from "react";

/** 顶栏入参；所有开关都是纯回调，组件自身不持有状态。 */
export interface TopbarProps {
  /** 侧栏是否折叠：折叠时显示展开按钮。 */
  collapsed: boolean;
  /** 是否窄屏（<768）：窄屏侧栏是抽屉，顶栏需要一个显式的打开按钮。 */
  narrow: boolean;
  /** 窄屏下打开侧栏抽屉（由 App 处理；非窄屏不会走到）。 */
  onMenu(): void;
  /** 是否深色主题：决定主题按钮的图标与提示。 */
  dark: boolean;
  /** 窗口是否最大化：决定按钮图标与“还原”文案。 */
  maximized: boolean;
  onExpand(): void;
  onToggleTheme(): void;
  onMinimize(): void;
  onMaximize(): void;
  onClose(): void;
  onPointerDown(event: PointerEvent<HTMLElement>): void;
  onDoubleClick(event: MouseEvent<HTMLElement>): void;
}

/** 图标占位：sprite 定义在 index.html，这里只生成 <use> 引用。 */
function Icon({ name }: { name: string }) {
  return (
    <svg className="icon" aria-hidden="true">
      <use href={"#i-" + name} />
    </svg>
  );
}

/** 顶栏；品牌在侧栏展开时由 CSS 让位给侧栏顶部那份品牌行。 */
export function Topbar({
  collapsed,
  narrow,
  onMenu,
  dark,
  maximized,
  onExpand,
  onToggleTheme,
  onMinimize,
  onMaximize,
  onClose,
  onPointerDown,
  onDoubleClick,
}: TopbarProps) {
  const themeTitle = dark ? "切换到浅色" : "切换到深色";
  return (
    <header
      className="topbar"
      id="topbar"
      data-tauri-drag-region="deep"
      onPointerDown={onPointerDown}
      onDoubleClick={onDoubleClick}
    >
      {/* 窄屏抽屉入口：抽屉态下侧栏不在列里，展开按钮也就无从点起。 */}
      <button
        className="icon-btn topbar-menu"
        id="sidebarMenuBtn"
        type="button"
        aria-label="打开侧栏"
        title="打开侧栏"
        hidden={!narrow}
        onClick={onMenu}
      >
        <Icon name="panel" />
      </button>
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
      </div>
      {/* 拖动区：中段空白既是窗口拖拽手柄，也给右侧按钮留呼吸。 */}
      <div className="topbar-spacer" data-tauri-drag-region="deep" aria-hidden="true"></div>
      <div className="topbar-right">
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
