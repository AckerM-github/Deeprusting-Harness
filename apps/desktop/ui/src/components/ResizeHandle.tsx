/** 列宽拖动柄：贴在三栏接缝上的 6px 热区，负责指针拖动与键盘调节。
 *
 * 只做几何换算（侧栏往右拖变宽、右栏往左拖变宽），宽度本身由 App 持有：
 * onChange 每帧回抛，onCommit 只在松手/抬起按键时回抛（App 据此写 localStorage，
 * 避免拖动过程中每帧都写盘）。指针用 setPointerCapture 捕获，拖出窗口也能收尾。
 */
import { useRef } from "react";
import type { KeyboardEvent, PointerEvent } from "react";

/** 拖动柄入参；min/max 与 tokens.css 的几何变量同值。 */
export interface ResizeHandleProps {
  /** 贴在哪一栏：sidebar 在侧栏右缘（主列左缘），panel 在右栏左缘。 */
  side: "sidebar" | "panel";
  /** 当前宽度（受控）。 */
  value: number;
  /** 允许的最小/最大宽度。 */
  min: number;
  max: number;
  /** 拖动/按键过程中的即时宽度。 */
  onChange(value: number): void;
  /** 松手/抬起按键时的最终宽度，调用方在此写盘。 */
  onCommit(value: number): void;
}

/** 键盘步长：与规格 §11.4 一致，一次 8px。 */
const STEP = 8;

function clamp(value: number, min: number, max: number): number {
  return Math.min(max, Math.max(min, Math.round(value)));
}

/** 列宽拖动柄；不可见时由父级 CSS 隐藏（侧栏收起、窄屏抽屉态）。 */
export function ResizeHandle(props: ResizeHandleProps) {
  const { side, value, min, max, onChange, onCommit } = props;
  /* 拖动起点的指针 x 与宽度；latest 保存最新宽度，pointerup 时提交它而不是闭包里的旧值。 */
  const dragRef = useRef<{ startX: number; startValue: number; pointerId: number } | null>(null);
  const latestRef = useRef(value);
  latestRef.current = value;

  const apply = (next: number) => {
    const clamped = clamp(next, min, max);
    latestRef.current = clamped;
    onChange(clamped);
  };

  const onPointerDown = (event: PointerEvent<HTMLDivElement>) => {
    if (event.button !== 0) return;
    /* 阻止冒泡：顶栏/主区的 windowStartDrag 与文本选择都不该被这次按下触发。 */
    event.stopPropagation();
    event.preventDefault();
    dragRef.current = { startX: event.clientX, startValue: value, pointerId: event.pointerId };
    /* 指针捕获让拖出窗口也能继续；个别合成事件环境不支持捕获，退化为普通拖动即可。 */
    try {
      event.currentTarget.setPointerCapture(event.pointerId);
    } catch {
      /* 忽略：没有捕获也能在元素内完成拖动 */
    }
    document.getElementById("app")?.classList.add("dragging");
  };

  const onPointerMove = (event: PointerEvent<HTMLDivElement>) => {
    const drag = dragRef.current;
    if (!drag || drag.pointerId !== event.pointerId) return;
    const delta = event.clientX - drag.startX;
    /* 侧栏：柄在右侧，往右拖变宽；右栏：柄在左侧，往左拖变宽。 */
    apply(side === "sidebar" ? drag.startValue + delta : drag.startValue - delta);
  };

  const endDrag = (event: PointerEvent<HTMLDivElement>) => {
    const drag = dragRef.current;
    if (!drag) return;
    dragRef.current = null;
    try {
      if (event.currentTarget.hasPointerCapture(drag.pointerId)) {
        event.currentTarget.releasePointerCapture(drag.pointerId);
      }
    } catch {
      /* 忽略：捕获早被浏览器收回时无需额外处理 */
    }
    document.getElementById("app")?.classList.remove("dragging");
    onCommit(latestRef.current);
  };

  const onKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    let next: number | null = null;
    if (event.key === "ArrowLeft" || event.key === "ArrowRight") {
      /* 方向键语义跟着视觉走：← 总是把这条接缝往左推（侧栏变窄/右栏变宽）。 */
      const towardLeft = event.key === "ArrowLeft";
      const grow = side === "sidebar" ? !towardLeft : towardLeft;
      next = value + (grow ? STEP : -STEP);
    } else if (event.key === "Home") {
      next = min;
    } else if (event.key === "End") {
      next = max;
    }
    if (next === null) return;
    event.preventDefault();
    event.stopPropagation();
    apply(next);
  };

  const onKeyUp = () => {
    onCommit(latestRef.current);
  };

  const label = side === "sidebar" ? "调整侧栏宽度" : "调整检查器宽度";

  return (
    <div
      className={"resize-handle resize-handle-" + side}
      role="separator"
      aria-orientation="vertical"
      aria-label={label}
      aria-valuenow={value}
      aria-valuemin={min}
      aria-valuemax={max}
      tabIndex={0}
      onPointerDown={onPointerDown}
      onPointerMove={onPointerMove}
      onPointerUp={endDrag}
      onPointerCancel={endDrag}
      onKeyDown={onKeyDown}
      onKeyUp={onKeyUp}
    />
  );
}
