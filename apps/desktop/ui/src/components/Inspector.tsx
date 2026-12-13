import { useEffect, useState } from "react";
import type { ReactNode } from "react";
import {
  SUBAGENT_STATUS_LABEL,
  openSubagentSession,
  projectionTasks,
  projectionWorkspace,
  shortSessionId,
} from "../lib/projections";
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
  /** session_load 的 projections：子智能体 section 从这里读 tasks */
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

type SectionId = "env" | "session" | "subagents" | "files" | "jobs";

const FILE_STATUS_LABEL: Record<string, string> = {
  added: "新增",
  modified: "修改",
  deleted: "删除",
  renamed: "重命名",
  untracked: "未跟踪",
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

interface SectionProps {
  id: string;
  title: string;
  value?: string;
  /** header value is a path: clicking it copies */
  copyValue?: boolean;
  count?: number;
  open: boolean;
  onToggle(): void;
  children: ReactNode;
}

/* DSH 式折叠小节：标题行永远在，点一下收/放，计数露在标题里。 */
function Section({ id, title, value, copyValue, count, open, onToggle, children }: SectionProps) {
  return (
    <section className="inspector-section" id={id} data-open={open ? "true" : "false"}>
      <button className="inspector-heading" type="button" aria-expanded={open} onClick={onToggle}>
        <svg className="icon inspector-caret" aria-hidden="true"><use href="#i-chevron" /></svg>
        <span className="inspector-heading-text">{title}</span>
        {value ? (
          copyValue ? (
            <button
              className="inspector-heading-value"
              type="button"
              title={value + "（点击复制）"}
              onClick={(event) => {
                event.stopPropagation();
                copyText(value);
              }}
            >
              {value}
            </button>
          ) : (
            <span className="inspector-heading-value" title={value}>{value}</span>
          )
        ) : null}
        {count ? <span className="inspector-count">{count}</span> : null}
      </button>
      <div className="inspector-part">{children}</div>
    </section>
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
  const [sections, setSections] = useState<Record<SectionId, boolean>>({
    env: true,
    session: true,
    subagents: true,
    jobs: true,
    files: true,
  });
  const toggle = (id: SectionId) => setSections((current) => ({ ...current, [id]: !current[id] }));

  /* Every section is conditional, and the panel itself only exists while at
   * least one section has something to report — an empty floating card is
   * noise, not information. */
  const hasEnv = Boolean(cwd || model);
  const hasSession = Boolean(sessionId || messages > 0 || status !== "idle");
  const subagents = projectionTasks(projections);
  const hasSubagents = subagents.length > 0;
  const workspace = projectionWorkspace(projections);
  const hasWorkspace = workspace.files.length > 0;
  const hasJobs = runningTools.length > 0 || recentTools.length > 0;
  const visible = open && (hasEnv || hasSession || hasSubagents || hasWorkspace || hasJobs);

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
          <Section id="inspectEnv" title="环境" value={cwd} copyValue open={sections.env} onToggle={() => toggle("env")}>
            <dl className="inspector-rows">
              <Row label="模型" value={model} />
              <Row label="接口" value={baseUrl} mono copy />
              <Row label="数据目录" value={dataDir} mono copy />
              <Row label="执行" value={askShell ? "shell 调用需确认" : "shell 直接执行"} />
              <Row label="界面" value={modeLabel} />
            </dl>
          </Section>
        ) : null}

        {hasSession ? (
          <Section id="inspectSession" title="会话" open={sections.session} onToggle={() => toggle("session")}>
            <dl className="inspector-rows">
              <Row label="状态" value={STATUS_TEXT[status] || STATUS_TEXT.idle} />
              <Row label="会话" value={sessionId || "未建立"} mono copy />
              <Row label="消息" value={String(messages)} />
              <Row label="工具调用" value={String(tools)} />
              <Row label="上下文" value={inputTokens || outputTokens ? "输入 " + inputTokens + " · 输出 " + outputTokens : "—"} />
              <Row label="待办" value={todosTotal ? todosDone + " / " + todosTotal : "无"} />
            </dl>
          </Section>
        ) : null}

        {hasSubagents ? (
          <Section
            id="inspectSubagents"
            title="子智能体"
            count={subagents.length}
            open={sections.subagents}
            onToggle={() => toggle("subagents")}
          >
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
          </Section>
        ) : null}

        {hasWorkspace ? (
          <Section
            id="inspectFiles"
            title="工作区改动"
            value={workspace.files.length + " 个文件"}
            open={sections.files}
            onToggle={() => toggle("files")}
          >
            <ul className="inspector-files" id="inspectFilesList">
              {workspace.files.map((file) => (
                <li className="inspector-file" key={file.path} data-status={file.status}>
                  <span className="inspector-file-path" title={file.path}>{file.path}</span>
                  {file.additions ? <span className="inspector-file-add">{"+" + file.additions}</span> : null}
                  {file.deletions ? <span className="inspector-file-del">{"−" + file.deletions}</span> : null}
                  <span className="inspector-file-status">{FILE_STATUS_LABEL[file.status] || file.status}</span>
                </li>
              ))}
            </ul>
            <p className="inspector-file-total">
              {"合计 +" + workspace.additions + " / −" + workspace.deletions}
            </p>
          </Section>
        ) : null}

        {hasJobs ? (
          <Section id="inspectJobs" title="后台任务" count={runningTools.length || undefined} open={sections.jobs} onToggle={() => toggle("jobs")}>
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
          </Section>
        ) : null}
      </div>
    </aside>
  );
}

export default Inspector;
