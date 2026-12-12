import { useEffect } from "react";
import { SUBAGENT_STATUS_LABEL, openSubagentSession, projectionTasks, shortSessionId } from "../lib/projections";
import type { ToolState, TurnStatus } from "../types";

export interface InspectorProps {
  /** user preference: the panel may still hide itself when it has no content */
  open: boolean;
  cwd: string;
  sessionId: string | null;
  model: string;
  baseUrl: string;
  dataDir: string;
  modeLabel: string;
  askShell: boolean;
  status: TurnStatus;
  messages: number;
  tools: number;
  inputTokens: number;
  outputTokens: number;
  todosDone: number;
  todosTotal: number;
  /** session_load 的 projections：子代理 section 从这里读 tasks */
  projections: Record<string, unknown>;
  runningTools: ToolState[];
  recentTools: ToolState[];
  onClose(): void;
  /** reports whether the panel actually painted, so the transcript can keep clear of it */
  onVisibleChange?: (visible: boolean) => void;
}

const STATUS_TEXT: Record<TurnStatus, string> = {
  idle: "空闲",
  running: "运行中",
  aborting: "正在停止",
  done: "已完成",
  error: "出错",
};

function copyText(text: string): void {
  if (!text) return;
  const done = () => window.dispatchEvent(new CustomEvent("dr:toast", { detail: { message: "已复制", tone: "info" } }));
  if (navigator.clipboard && navigator.clipboard.writeText) {
    navigator.clipboard.writeText(text).then(done).catch(() => {});
    return;
  }
  const area = document.createElement("textarea");
  area.value = text;
  area.style.position = "fixed";
  area.style.opacity = "0";
  document.body.appendChild(area);
  area.select();
  try {
    document.execCommand("copy");
    done();
  } catch {
    /* clipboard is a nicety, never a failure */
  }
  area.remove();
}

interface RowProps {
  label: string;
  value: string;
  mono?: boolean;
  copy?: boolean;
}

function Row({ label, value, mono, copy }: RowProps) {
  const text = value || "—";
  return (
    <div className="inspector-row">
      <dt className="inspector-label">{label}</dt>
      {copy ? (
        <dd className="inspector-value-cell">
          <button
            className={"inspector-value" + (mono ? " inspector-mono" : "")}
            type="button"
            title={text + "（点击复制）"}
            onClick={() => copyText(text)}
          >
            {text}
          </button>
        </dd>
      ) : (
        <dd className={"inspector-value" + (mono ? " inspector-mono" : "")} title={text}>
          {text}
        </dd>
      )}
    </div>
  );
}

function toolStateText(tool: ToolState): string {
  if (tool.status === "running") return "运行中";
  if (tool.status === "error") return "失败";
  if (tool.durationMs != null) return tool.durationMs + "ms";
  return "完成";
}

export function Inspector({
  open,
  cwd,
  sessionId,
  model,
  baseUrl,
  dataDir,
  modeLabel,
  askShell,
  status,
  messages,
  tools,
  inputTokens,
  outputTokens,
  todosDone,
  todosTotal,
  projections,
  runningTools,
  recentTools,
  onClose,
  onVisibleChange,
}: InspectorProps) {
  /* Every section is conditional, and the panel itself only exists while at
   * least one section has something to report — an empty floating card is
   * noise, not information. */
  const hasEnv = Boolean(sessionId || cwd);
  const hasAgent = status !== "idle" || messages > 0;
  const hasJobs = runningTools.length > 0 || recentTools.length > 0;
  const subagents = projectionTasks(projections);
  const hasSubagents = subagents.length > 0;
  const visible = open && (hasEnv || hasAgent || hasJobs || hasSubagents);

  useEffect(() => {
    onVisibleChange?.(visible);
  }, [visible, onVisibleChange]);

  return (
    <aside className="inspector" id="inspector" data-open={visible ? "true" : "false"} aria-label="检查器" aria-hidden={!visible}>
      <div className="inspector-head">
        <span className="inspector-title">检查器</span>
        <button className="icon-btn inspector-close" id="inspectorClose" type="button" aria-label="收起检查器" title="收起检查器 (Ctrl+J)" onClick={onClose}>
          <svg className="icon" aria-hidden="true">
            <use href="#i-panel" />
          </svg>
        </button>
      </div>

      <div className="inspector-body">
        {hasEnv ? (
          <section className="inspector-section" id="inspectEnv">
            <h2 className="inspector-heading">环境</h2>
            <dl className="inspector-rows">
              <Row label="工作目录" value={cwd} mono copy />
              <Row label="模型" value={model} />
              <Row label="接口" value={baseUrl} mono copy />
              <Row label="数据目录" value={dataDir} mono copy />
              <Row label="执行" value={askShell ? "shell 调用需确认" : "shell 直接执行"} />
              <Row label="界面" value={modeLabel} />
            </dl>
          </section>
        ) : null}

        {hasAgent ? (
          <section className="inspector-section" id="inspectAgent">
            <h2 className="inspector-heading">智能体</h2>
            <dl className="inspector-rows">
              <Row label="状态" value={STATUS_TEXT[status] || STATUS_TEXT.idle} />
              <Row label="会话" value={sessionId || "未建立"} mono copy />
              <Row label="消息" value={String(messages)} />
              <Row label="工具调用" value={String(tools)} />
              <Row label="上下文" value={inputTokens || outputTokens ? "输入 " + inputTokens + " · 输出 " + outputTokens : "—"} />
              <Row label="待办" value={todosTotal ? todosDone + " / " + todosTotal : "无"} />
            </dl>
          </section>
        ) : null}

        {hasJobs ? (
          <section className="inspector-section" id="inspectJobs">
            <h2 className="inspector-heading">
              后台任务
              {runningTools.length ? <span className="inspector-count">{runningTools.length}</span> : null}
            </h2>
            {runningTools.length ? (
              <ul className="inspector-tasks" id="inspectRunning">
                {runningTools.map((tool) => (
                  <li className="inspector-task" key={tool.callId} data-state="running">
                    <span className="spinner" aria-hidden="true" />
                    <span className="inspector-task-name">{tool.name}</span>
                    <span className="inspector-task-meta">运行中</span>
                  </li>
                ))}
              </ul>
            ) : null}
            {recentTools.length ? (
              <>
                <h3 className="inspector-subheading">最近</h3>
                <ul className="inspector-tasks" id="inspectRecent">
                  {recentTools.map((tool) => (
                    <li className="inspector-task" key={tool.callId} data-state={tool.status}>
                      <span className="inspector-task-dot" aria-hidden="true" />
                      <span className="inspector-task-name">{tool.name}</span>
                      <span className="inspector-task-meta">{toolStateText(tool)}</span>
                    </li>
                  ))}
                </ul>
              </>
            ) : null}
          </section>
        ) : null}

        {hasSubagents ? (
          <section className="inspector-section" id="inspectSubagents">
            <h2 className="inspector-heading">
              子代理
              <span className="inspector-count">{subagents.length}</span>
            </h2>
            <ul className="inspector-tasks inspector-subagents" id="inspectSubagentsList">
              {subagents.map((task) => {
                const running = task.status === "running";
                const failed = task.status === "failed";
                return (
                  <li className="inspector-task inspector-subagent" data-state={task.status} key={task.taskId}>
                    <button
                      className="inspector-subagent-row"
                      type="button"
                      title={"打开子会话 " + task.taskId}
                      onClick={() => openSubagentSession(task.taskId)}
                    >
                      <span className="inspector-task-dot" aria-hidden="true" />
                      <span className="inspector-subagent-title">{task.title}</span>
                      <span className="inspector-subagent-id" title={task.taskId}>
                        {shortSessionId(task.taskId)}
                      </span>
                      {running ? <span className="spinner" aria-hidden="true" /> : null}
                      <span className="inspector-task-meta">{SUBAGENT_STATUS_LABEL[task.status]}</span>
                    </button>
                    {task.handoffs
                      .filter((handoff) => handoff.note || handoff.resultDetail)
                      .map((handoff, index) => (
                        <p className="inspector-subagent-handoff" key={task.taskId + "-handoff-" + index}>
                          {handoff.note ? (
                            <span className="inspector-subagent-note" title={handoff.note}>
                              {handoff.note}
                            </span>
                          ) : null}
                          {handoff.resultDetail ? (
                            <span
                              className={"inspector-subagent-result" + (failed || handoff.result === false ? " is-error" : "")}
                              title={handoff.resultDetail}
                            >
                              {handoff.resultDetail}
                            </span>
                          ) : null}
                        </p>
                      ))}
                  </li>
                );
              })}
            </ul>
          </section>
        ) : null}
      </div>
    </aside>
  );
}

export default Inspector;
