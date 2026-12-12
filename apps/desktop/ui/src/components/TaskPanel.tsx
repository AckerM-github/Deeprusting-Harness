import { listOf, recordOf, textOf } from "../lib/projections";

export interface TaskPanelProps {
  projections: Record<string, unknown>;
  open: boolean;
  onToggle(): void;
}

type TodoStatus = "completed" | "in_progress" | "pending";

interface TodoRow {
  status: TodoStatus;
  content: string;
}

interface GoalRow {
  active: boolean;
  objective: string;
  status: string;
  rounds: number;
}

const GOAL_STATUS_LABEL: Record<string, string> = {
  active: "进行中",
  paused: "已暂停",
  blocked: "受阻",
  complete: "已完成",
};

function statusOf(value: unknown): TodoStatus {
  if (value === "completed" || value === "in_progress") return value;
  return "pending";
}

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
