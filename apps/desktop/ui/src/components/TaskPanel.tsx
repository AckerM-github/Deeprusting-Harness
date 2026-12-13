/** 输入框上方的任务面板：展示 agent 的待办清单与当前目标（均可折叠）。
 * 数据来源是 projections（todos / goal），解析交给 lib/projections 的收窄工具，
 * 本组件不发起 IPC、不修改状态，纯展示 + 折叠开关。
 */
import { listOf, recordOf, textOf } from "../lib/projections";

/** 任务面板入参。 */
export interface TaskPanelProps {
  /** 原始 projections 投影；字段形状不可靠，由本组件内部降级。 */
  projections: Record<string, unknown>;
  /** 折叠状态由 App 持有（跨会话保留在内存里）。 */
  open: boolean;
  /** 点标题栏时切换折叠。 */
  onToggle(): void;
}

/** 待办行的三态；与 Rust todo 状态一一对应。 */
type TodoStatus = "completed" | "in_progress" | "pending";

/** 渲染用的待办行。 */
interface TodoRow {
  /** 完成状态，决定勾选图标与配色。 */
  status: TodoStatus;
  /** 待办正文。 */
  content: string;
}

/** 渲染用的目标摘要（projections.goal 收窄后）。 */
interface GoalRow {
  /** 目标是否已激活；未激活且没有 objective 时整块不显示。 */
  active: boolean;
  /** 目标描述，可能为空串。 */
  objective: string;
  /** Rust 侧状态字符串（active/paused/blocked/complete）。 */
  status: string;
  /** 已自动续跑的轮数；0 表示还没续跑过，不显示。 */
  rounds: number;
}

/** 目标状态 → 中文标签；未知状态回退成“进行中”。 */
const GOAL_STATUS_LABEL: Record<string, string> = {
  active: "进行中",
  paused: "已暂停",
  blocked: "受阻",
  complete: "已完成",
};

/** 待办状态收窄；未知值一律 pending（宁可显示未完成，也不误标完成）。 */
function statusOf(value: unknown): TodoStatus {
  if (value === "completed" || value === "in_progress") return value;
  return "pending";
}

/** projections.goal → 目标行；缺失或既未激活又无描述时返回 null（整块隐藏）。 */
function goalOf(projections: Record<string, unknown>): GoalRow | null {
  const goal = recordOf(projections.goal);
  if (!goal) return null;
  const objective = textOf(goal.objective);
  const active = goal.active === true;
  if (!active && !objective) return null;
  const rounds = typeof goal.roundsStarted === "number" ? goal.roundsStarted : 0;
  return { active, objective, status: textOf(goal.status) || (active ? "active" : ""), rounds };
}

/* 输入框上方只放两样东西：agent 的待办清单和当前目标。其余（交付物、子代理）
 * 都在右侧检查器里，避免把输入区挤成仪表盘。 */
/** 任务面板；两项都没有时整体 hidden，不占输入区高度。 */
export function TaskPanel({ projections, open, onToggle }: TaskPanelProps) {
  const todos = listOf(recordOf(projections.todos)?.items).map<TodoRow>((raw) => {
    const item = recordOf(raw) ?? {};
    return { status: statusOf(item.status), content: textOf(item.content) };
  });
  const goal = goalOf(projections);

  const completed = todos.filter((todo) => todo.status === "completed").length;
  const visible = todos.length > 0 || goal !== null;
  const countParts: string[] = [];
  if (todos.length) countParts.push("待办 " + completed + "/" + todos.length);
  if (goal) countParts.push("目标 " + (GOAL_STATUS_LABEL[goal.status] || "进行中"));

  return (
    <div className="task-panel" id="taskPanel" data-open={open ? "true" : "false"} hidden={!visible}>
      <button
        className="task-panel-head"
        id="taskPanelToggle"
        type="button"
        aria-expanded={open}
        aria-controls="taskPanelBody"
        onClick={onToggle}
      >
        <svg className="icon task-panel-caret" aria-hidden="true"><use href="#i-chevron" /></svg>
        <span className="task-panel-title">任务</span>
        <span className="task-panel-count" id="taskPanelCount">{countParts.join(" · ")}</span>
      </button>
      <div className="task-panel-body" id="taskPanelBody">
        {todos.length ? (
          <section className="task-section" id="todosSection">
            <h3 className="task-section-title">
              待办<span className="task-section-meta" id="todosMeta">{completed + "/" + todos.length}</span>
            </h3>
            <ul className="task-todos" id="todosList">
              {todos.map((todo, index) => (
                <li className="task-todo" data-status={todo.status} key={"todo-" + index}>
                  <span className="task-todo-mark">
                    {todo.status === "completed" ? <svg className="icon" aria-hidden="true"><use href="#i-check" /></svg> : null}
                  </span>
                  <span className="task-todo-text">{todo.content}</span>
                </li>
              ))}
            </ul>
          </section>
        ) : null}
        {goal ? (
          <section className="task-section" id="goalSection">
            <h3 className="task-section-title">
              目标
              <span className="task-section-meta" id="goalMeta">
                {(GOAL_STATUS_LABEL[goal.status] || "进行中") + (goal.rounds ? " · 第 " + goal.rounds + " 轮" : "")}
              </span>
            </h3>
            <p className="task-goal" id="goalObjective">{goal.objective || "（目标还没有写清）"}</p>
          </section>
        ) : null}
      </div>
    </div>
  );
}

export default TaskPanel;
