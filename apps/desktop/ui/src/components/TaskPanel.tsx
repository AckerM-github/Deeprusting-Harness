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

interface FileRow {
  path: string;
  description: string;
}

/* projections 来自 Rust，形状不保证；逐个 field 收窄，不信任 any。 */
function recordOf(value: unknown): Record<string, unknown> | null {
  if (typeof value !== "object" || value === null || Array.isArray(value)) return null;
  return value as Record<string, unknown>;
}

function listOf(value: unknown): unknown[] {
  return Array.isArray(value) ? value : [];
}

function textOf(value: unknown): string {
  if (typeof value === "string") return value;
  if (typeof value === "number" || typeof value === "boolean") return String(value);
  return "";
}

function statusOf(value: unknown): TodoStatus {
  if (value === "completed" || value === "in_progress") return value;
  return "pending";
}

/* 任务面板：todos / deliverables 都为空时整块 hidden，与旧 fillTaskPanel 一致。 */
export function TaskPanel({ projections, open, onToggle }: TaskPanelProps) {
  const todos = listOf(recordOf(projections.todos)?.items).map<TodoRow>((raw) => {
    const item = recordOf(raw) ?? {};
    return { status: statusOf(item.status), content: textOf(item.content) };
  });
  const files = listOf(recordOf(projections.deliverables)?.files).map<FileRow>((raw) => {
    const item = recordOf(raw) ?? {};
    return { path: textOf(item.path), description: textOf(item.description) };
  });

  const completed = todos.filter((todo) => todo.status === "completed").length;
  const visible = todos.length + files.length > 0;
  const todosMeta = todos.length ? completed + "/" + todos.length : "";
  const filesMeta = files.length ? files.length + " 个" : "";
  const countParts: string[] = [];
  if (todos.length) countParts.push("待办 " + completed + "/" + todos.length);
  if (files.length) countParts.push("文件 " + files.length);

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
        <section className="task-section" id="todosSection" hidden={todos.length === 0}>
          <h3 className="task-section-title">待办<span className="task-section-meta" id="todosMeta">{todosMeta}</span></h3>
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
        <section className="task-section" id="deliverablesSection" hidden={files.length === 0}>
          <h3 className="task-section-title">交付文件<span className="task-section-meta" id="deliverablesMeta">{filesMeta}</span></h3>
          <ul className="task-files" id="deliverablesList">
            {files.map((file, index) => (
              <li className="task-file" key={"file-" + index}>
                <span className="task-file-path">{file.path}</span>
                {file.description ? <span className="task-file-desc">{file.description}</span> : null}
              </li>
            ))}
          </ul>
        </section>
      </div>
    </div>
  );
}