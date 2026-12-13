/** 设置弹窗里的定时任务面板（SchedulePanel.module.css 提供样式）：
 * 列表展示下次触发的本地时间，支持行内编辑、暂停、取消本轮与删除，底部是新建表单。
 * 触发由 Rust 侧 ticker 负责，只在应用运行期间生效；错过多次只补跑一次。
 * 组件只做展示与表单收集，真正的创建/改写/暂停/取消/删除由 App 通过 bridge IPC 执行。
 */
import { useState } from "react";
import type { ScheduleEntry, ScheduleInput } from "../types";
import styles from "./SchedulePanel.module.css";

/** 定时任务面板入参。 */
export interface SchedulePanelProps {
  /** 当前已配置的定时任务列表。 */
  schedules: ScheduleEntry[];
  /** 面板右上角的状态文案（由 App 根据加载/错误给出）。 */
  state: string;
  /** 新建任务；返回 false 表示失败，表单内容保留不重置。 */
  onCreate(input: ScheduleInput): Promise<boolean>;
  /** 保存行内编辑；返回 false 表示失败，编辑态保留便于重试。 */
  onUpdate(id: string, input: ScheduleInput): Promise<boolean>;
  /** 暂停/启用；paused 为目标状态。 */
  onToggle(id: string, paused: boolean): Promise<void>;
  /** 删除任务。 */
  onDelete(id: string): Promise<void>;
  /** 取消正在跑的这一轮；返回 true 表示确实打断了一个后台轮。 */
  onCancel(id: string): Promise<boolean>;
}

/** 当前窗口相对 UTC 的偏移秒数（东正西负），与 Rust 侧 utcOffsetSecs 同口径。 */
function localOffsetSecs(): number {
  return -new Date().getTimezoneOffset() * 60;
}

/** 把 HH:MM 解析成一天内的秒数；缺失或非法返回 null。 */
function atToSeconds(at: string | null): number | null {
  if (!at) return null;
  const match = /^([0-9]{1,2}):([0-9]{2})$/.exec(at.trim());
  if (!match) return null;
  const hour = Number(match[1]);
  const minute = Number(match[2]);
  if (hour > 23 || minute > 59) return null;
  return hour * 3600 + minute * 60;
}

/** 一天内的秒数 → 两位 HH:MM；跨天按 24 小时取模。 */
function secondsToAt(seconds: number): string {
  const day = ((seconds % 86400) + 86400) % 86400;
  const hour = Math.floor(day / 3600);
  const minute = Math.floor((day % 3600) / 60);
  return String(hour).padStart(2, "0") + ":" + String(minute).padStart(2, "0");
}

/** 任务记录的每日时刻换算到当前窗口本地；记录没带偏移时按 UTC 解释。 */
function localAt(schedule: ScheduleEntry): string | null {
  const seconds = atToSeconds(schedule.at);
  if (seconds == null) return null;
  return secondsToAt(seconds + (localOffsetSecs() - (schedule.utcOffsetSecs ?? 0)));
}

/** 表单值 → ScheduleInput：填了每日时刻就按每日建，否则用分钟数（下限 1 分钟）；
 * 每日时刻按「当前本地墙上时间」提交并带上偏移，这样换时区后仍按当地时刻触发。 */
function buildInput(prompt: string, minutes: string, at: string): ScheduleInput {
  const text = prompt.trim();
  const clock = at.trim();
  if (clock) return { prompt: text, at: clock, utcOffsetSecs: localOffsetSecs() };
  return { prompt: text, everySecs: Math.max(1, Math.round((Number(minutes) || 60) * 60)) };
}

/** Unix 秒 → 本地时间字符串；null 或非法值显示破折号。 */
function formatMoment(seconds: number | null): string {
  if (seconds == null) return "—";
  const date = new Date(seconds * 1000);
  if (Number.isNaN(date.getTime())) return "—";
  return date.toLocaleString();
}

/** 把定时规则说成人话：优先「每天 HH:MM」（已换算到当前本地时间），否则折成小时/分钟/秒。 */
function describeCadence(schedule: ScheduleEntry): string {
  const at = localAt(schedule);
  if (at) return "每天 " + at;
  const every = schedule.everySecs || 0;
  if (every >= 3600 && every % 3600 === 0) return "每 " + every / 3600 + " 小时";
  if (every >= 60 && every % 60 === 0) return "每 " + every / 60 + " 分钟";
  return "每 " + every + " 秒";
}

/** 定时任务面板；表单有「每隔 N 分钟」和「每天 HH:MM」两种互斥输入，列表行可原地编辑。 */
export function SchedulePanel(props: SchedulePanelProps) {
  const { schedules, state, onCreate, onUpdate, onToggle, onDelete, onCancel } = props;
  const [prompt, setPrompt] = useState("");
  const [minutes, setMinutes] = useState("60");
  const [at, setAt] = useState("");
  /* 行内编辑：同一时刻只编辑一行；editingId 为 null 表示没有在编辑。 */
  const [editingId, setEditingId] = useState<string | null>(null);
  const [editPrompt, setEditPrompt] = useState("");
  const [editMinutes, setEditMinutes] = useState("60");
  const [editAt, setEditAt] = useState("");

  /* 两种输入只允许一种生效：填了 at 就按每日时刻建，否则用分钟数（下限 1 分钟）。 */
  const submit = () => {
    const text = prompt.trim();
    if (!text) return;
    /* 只有创建成功才清空表单，失败时保留用户输入便于重试。 */
    void onCreate(buildInput(text, minutes, at)).then((ok) => {
      if (!ok) return;
      setPrompt("");
      setMinutes("60");
      setAt("");
    });
  };

  /** 进入某行的编辑态：把当前值填进编辑表单（每日时刻换算成当前本地时间）。 */
  const startEdit = (schedule: ScheduleEntry) => {
    setEditingId(schedule.id);
    setEditPrompt(schedule.prompt);
    const every = schedule.everySecs || 0;
    setEditMinutes(every ? String(Math.max(1, Math.round(every / 60))) : "60");
    setEditAt(localAt(schedule) ?? "");
  };

  /** 保存编辑：只有成功才退出编辑态，失败保留输入便于重试。 */
  const saveEdit = (id: string) => {
    if (!editPrompt.trim()) return;
    void onUpdate(id, buildInput(editPrompt, editMinutes, editAt)).then((ok) => {
      if (ok) setEditingId(null);
    });
  };

  return (
    <section className={styles.panel} id="scheduleSection" aria-label="定时任务">
      <div className={styles.head}>
        <h3 className={styles.title}>定时任务</h3>
        <span className={styles.state} id="scheduleState">{state}</span>
      </div>
      <ul className={styles.list} id="scheduleList">
        {schedules.map((schedule) => (
          <li className={styles.row} key={schedule.id} data-schedule-id={schedule.id}>
            {editingId === schedule.id ? (
              <div className={styles.editForm}>
                <label className={styles.label} htmlFor={"scheduleEditPrompt-" + schedule.id}>
                  修改：任务提示词
                </label>
                <textarea
                  className={styles.textarea}
                  id={"scheduleEditPrompt-" + schedule.id}
                  rows={2}
                  value={editPrompt}
                  onChange={(event) => setEditPrompt(event.target.value)}
                />
                <div className={styles.inputs}>
                  <label className={styles.label} htmlFor={"scheduleEditEvery-" + schedule.id}>
                    每隔（分钟）
                    <input
                      className={styles.input}
                      id={"scheduleEditEvery-" + schedule.id}
                      type="number"
                      min={1}
                      step={1}
                      value={editMinutes}
                      onChange={(event) => setEditMinutes(event.target.value)}
                    />
                  </label>
                  <label className={styles.label} htmlFor={"scheduleEditAt-" + schedule.id}>
                    或每天（本地时间，HH:MM）
                    <input
                      className={styles.input}
                      id={"scheduleEditAt-" + schedule.id}
                      type="text"
                      spellCheck={false}
                      autoComplete="off"
                      placeholder="09:00"
                      value={editAt}
                      onChange={(event) => setEditAt(event.target.value)}
                    />
                  </label>
                </div>
                <div className={styles.actions}>
                  <button className={styles.create} id={"scheduleSave-" + schedule.id} type="button" onClick={() => saveEdit(schedule.id)}>
                    保存修改
                  </button>
                  <button className={styles.action} id={"scheduleEditCancel-" + schedule.id} type="button" onClick={() => setEditingId(null)}>
                    放弃
                  </button>
                </div>
              </div>
            ) : (
              <>
                <p className={styles.prompt}>{schedule.prompt}</p>
                <div className={styles.meta}>
                  <span>{describeCadence(schedule)}</span>
                  {schedule.running ? <span className={styles.badge} id={"scheduleRunning-" + schedule.id}>运行中</span> : null}
                  <span>{schedule.paused ? "已暂停" : "下次 " + formatMoment(schedule.nextAt)}</span>
                  {schedule.lastFired != null ? <span>{"上次 " + formatMoment(schedule.lastFired)}</span> : null}
                </div>
                <div className={styles.actions}>
                  {schedule.running ? (
                    <button className={styles.action} id={"scheduleCancel-" + schedule.id} type="button" onClick={() => void onCancel(schedule.id)}>
                      取消本轮
                    </button>
                  ) : null}
                  <button className={styles.action} id={"scheduleEdit-" + schedule.id} type="button" onClick={() => startEdit(schedule)}>
                    编辑
                  </button>
                  <button
                    className={styles.action}
                    id={"scheduleToggle-" + schedule.id}
                    type="button"
                    onClick={() => void onToggle(schedule.id, !schedule.paused)}
                  >
                    {schedule.paused ? "启用" : "暂停"}
                  </button>
                  <button
                    className={styles.action}
                    id={"scheduleDelete-" + schedule.id}
                    type="button"
                    onClick={() => void onDelete(schedule.id)}
                  >
                    删除
                  </button>
                </div>
              </>
            )}
          </li>
        ))}
      </ul>
      <div className={styles.form}>
        <label className={styles.label} htmlFor="schedulePromptInput">新建：任务提示词</label>
        <textarea
          className={styles.textarea}
          id="schedulePromptInput"
          rows={2}
          placeholder="每次触发时发给新会话的完整提示词"
          value={prompt}
          onChange={(event) => setPrompt(event.target.value)}
        />
        <div className={styles.inputs}>
          <label className={styles.label} htmlFor="scheduleEveryInput">
            每隔（分钟）
            <input
              className={styles.input}
              id="scheduleEveryInput"
              type="number"
              min={1}
              step={1}
              value={minutes}
              onChange={(event) => setMinutes(event.target.value)}
            />
          </label>
          <label className={styles.label} htmlFor="scheduleAtInput">
            或每天（本地时间，HH:MM）
            <input
              className={styles.input}
              id="scheduleAtInput"
              type="text"
              spellCheck={false}
              autoComplete="off"
              placeholder="09:00"
              value={at}
              onChange={(event) => setAt(event.target.value)}
            />
          </label>
        </div>
        <div className={styles.foot}>
          <button className={styles.create} id="scheduleCreateBtn" type="button" onClick={submit}>
            创建定时任务
          </button>
          <p className={styles.hint}>
            应用运行期间才触发；错过多次只补跑一次（schedule.fired 记录 missed）。每日时刻按本地时间输入，并记下当前时区偏移；后台轮以完全放行的权限运行，不弹审批。
          </p>
        </div>
      </div>
    </section>
  );
}