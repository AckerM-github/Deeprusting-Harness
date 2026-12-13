/** 右侧检查器：环境 / 会话 / 子智能体 / 工作区改动 / 后台任务五个折叠小节。
 * 数据全部来自 App 传入的 props（部分由 session_load 的 projections 经 lib/projections 收窄）。
 * 约束：每个小节都是条件渲染，且面板整体在“没有任何内容”时把自己藏起来——
 * 空浮层只是噪音；可见性通过 onVisibleChange 回抛，让消息流留出右边距。
 */
import { useEffect, useState } from "react";
import type { ReactNode } from "react";
import {
  SUBAGENT_STATUS_LABEL,
  openSubagentSession,
  projectionTasks,
  projectionWorkspace,
  shortSessionId,
} from "../lib/projections";
import type { RunInfo, ToolState, TurnStatus } from "../types";

/** 检查器入参；所有字段都是 App 已算好的展示值。 */
export interface InspectorProps {
  /** 用户偏好：打开状态；但没有任何可展示内容时面板仍会自己隐藏。 */
  open: boolean;
  /** 当前会话工作目录，作为“环境”小节的标题值（可点击复制）。 */
  cwd: string;
  /** 会话 id；草稿态为 null。 */
  sessionId: string | null;
  /** 当前模型名。 */
  model: string;
  /** LLM 接口地址。 */
  baseUrl: string;
  /** 本地数据目录。 */
  dataDir: string;
  /** 数据来源标签（tauri / mock）。 */
  modeLabel: string;
  /** shell 工具调用是否需要用户确认。 */
  askShell: boolean;
  /** 本轮状态。 */
  status: TurnStatus;
  /** 当前会话消息条数。 */
  messages: number;
  /** 正在跑的轮次（含后台会话），由 App 每秒轮询 turn_running 得到。 */
  runs: RunInfo[];
  /** 工具调用总次数。 */
  tools: number;
  /** 累计 token 总数（消息数 · 工具数 · token 三件套，状态栏退役后并入“环境”）。 */
  tokens: number;
  /** 累计输入 token（本轮上下文）。 */
  inputTokens: number;
  /** 累计输出 token。 */
  outputTokens: number;
  /** 已完成的待办数。 */
  todosDone: number;
  /** 待办总数；0 表示没有待办。 */
  todosTotal: number;
  /** session_load 返回的 projections：子智能体与工作区小节从这里读 tasks/workspace。 */
  projections: Record<string, unknown>;
  /** 正在运行的工具（后台任务小节上半部分）。 */
  runningTools: ToolState[];
  /** 最近结束的工具（后台任务小节下半部分，数量由 App 截断）。 */
  recentTools: ToolState[];
  /** 由 App 注入的右栏拖拽柄（放在 aside 最前面，贴右栏左缘）。 */
  handle?: ReactNode;
  onClose(): void;
  /** 回抛“是否真的画出来了”，让消息流据此留出右边距，不被浮层遮住。 */
  onVisibleChange?: (visible: boolean) => void;
}

/** 轮次状态 → 中文文案。 */
const STATUS_TEXT: Record<TurnStatus, string> = {
  idle: "空闲",
  running: "运行中",
  aborting: "正在停止",
  done: "已完成",
  error: "出错",
};

/** 可折叠小节的 id，与 sections 状态一一对应。 */
type SectionId = "env" | "session" | "subagents" | "files" | "runs" | "jobs";

/** 千分位缩写：1234 → 1.2k、1234567 → 1.2m；与 App 的 token 展示口径一致。 */
function formatTokens(value: number): string {
  if (value >= 1_000_000) return (value / 1_000_000).toFixed(1).replace(/\.0$/, "") + "m";
  if (value >= 1000) return (value / 1000).toFixed(1).replace(/\.0$/, "") + "k";
  return String(value);
}

/** git 文件状态 → 中文；未知状态原样展示。 */
const FILE_STATUS_LABEL: Record<string, string> = {
  added: "新增",
  modified: "修改",
  deleted: "删除",
  renamed: "重命名",
  untracked: "未跟踪",
};

/** 复制到剪贴板并弹 toast；剪贴板失败不算错误（复制只是锦上添花）。 */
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

/** 一行“标签 + 值”；copy 为 true 时值渲染成可点击复制按钮。 */
interface RowProps {
  label: string;
  value: string;
  mono?: boolean;
  copy?: boolean;
}

/** 检查器里的单行键值；空值统一显示破折号。 */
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

/** 折叠小节入参。 */
interface SectionProps {
  id: string;
  title: string;
  /** 标题右侧的值（路径/数量等），可为空。 */
  value?: string;
  /** 标题右侧的值是路径时，点它复制。 */
  copyValue?: boolean;
  /** 标题右侧的计数徽标。 */
  count?: number;
  /** 是否展开。 */
  open: boolean;
  onToggle(): void;
  children: ReactNode;
}

/** DSH 式折叠小节：标题行永远在，点一下收/放，计数露在标题里。 */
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

/** 工具状态短文案：运行中/失败/耗时/完成。 */
function toolStateText(tool: ToolState): string {
  if (tool.status === "running") return "运行中";
  if (tool.status === "error") return "失败";
  if (tool.durationMs != null) return tool.durationMs + "ms";
  return "完成";
}

/** 检查器本体；折叠状态是组件本地 state，切会话不重置（同一份偏好）。 */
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
  runs,
  tools,
  tokens,
  inputTokens,
  outputTokens,
  todosDone,
  todosTotal,
  projections,
  runningTools,
  recentTools,
  handle,
  onClose,
  onVisibleChange,
}: InspectorProps) {
  const [sections, setSections] = useState<Record<SectionId, boolean>>({
    env: true,
    session: true,
    subagents: true,
    jobs: true,
    files: true,
    runs: true,
  });
  const toggle = (id: SectionId) => setSections((current) => ({ ...current, [id]: !current[id] }));

  /* 每个小节都是条件渲染，面板本身也只有“至少一个小节有内容”时才显示：
   * 空浮层是噪音，不是信息。 */
  const hasEnv = Boolean(cwd || model);
  const hasSession = Boolean(sessionId || messages > 0 || status !== "idle");
  const subagents = projectionTasks(projections);
  const hasSubagents = subagents.length > 0;
  const workspace = projectionWorkspace(projections);
  const hasWorkspace = workspace.files.length > 0;
  const hasRuns = runs.length > 0;
  const hasJobs = runningTools.length > 0 || recentTools.length > 0;
  const visible = open && (hasEnv || hasSession || hasSubagents || hasWorkspace || hasRuns || hasJobs);

  /* 把最终可见性回抛给 App（依赖 visible，避免每帧都通知）。 */
  useEffect(() => {
    onVisibleChange?.(visible);
  }, [visible, onVisibleChange]);

  return (
    <aside className="inspector" id="inspector" data-open={visible ? "true" : "false"} aria-label="检查器" aria-hidden={!visible}>
      {handle}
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
              <div className="inspector-row" id="inspectEnvCounts">
                <dt className="inspector-label">统计</dt>
                <dd className="inspector-value inspector-mono" title={`${messages} 条消息 · ${tools} 次工具 · ${tokens} tokens`}>
                  {`${messages} 条消息 · ${tools} 次工具 · ${formatTokens(tokens)} tokens`}
                </dd>
              </div>
            </dl>
            <p className="inspector-note" id="inspectEnvNote">日志即事实 · append-only · 单写者</p>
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

        {hasRuns ? (
          <Section id="inspectRuns" title="运行中" count={runs.length} open={sections.runs} onToggle={() => toggle("runs")}>
            <ul className="inspector-tasks" id="inspectRunsList">
              {runs.map((run) => (
                <li className="inspector-task" key={run.sessionId + "·" + (run.runId || "")} data-state="running">
                  <span className="spinner" aria-hidden="true" />
                  <span className="inspector-task-name" title={run.title || run.sessionId}>
                    {run.title?.trim() || shortSessionId(run.sessionId)}
                  </span>
                  <span className="inspector-task-meta">
                    {(run.kind === "schedule" ? "schedule" : "user") + (run.runId ? " · " + shortSessionId(run.runId) : "")}
                  </span>
                </li>
              ))}
            </ul>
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
