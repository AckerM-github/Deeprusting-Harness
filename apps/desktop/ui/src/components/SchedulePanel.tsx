/** 设置弹窗里的定时任务面板（SchedulePanel.module.css 提供样式）：
 * 列表展示下次触发的本地时间，底部是一个新建表单。
 * 触发由 Rust 侧 ticker 负责，只在应用运行期间生效；错过多次只补跑一次。
 * 组件只做展示与表单收集，真正的创建/暂停/删除由 App 通过 bridge IPC 执行。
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
  /** 暂停/启用；paused 为目标状态。 */
  onToggle(id: string, paused: boolean): Promise<void>;
  /** 删除任务。 */
  onDelete(id: string): Promise<void>;
}

/** Unix 秒 → 本地时间字符串；null 或非法值显示破折号。时间在 Rust 侧按 UTC 存。 */
function formatMoment(seconds: number | null): string {
  if (seconds == null) return "—";
  const date = new Date(seconds * 1000);
  if (Number.isNaN(date.getTime())) return "—";
  return date.toLocaleString();
}

/** 把定时规则说成人话：优先“每天 HH:MM UTC”，否则把秒数折成小时/分钟/秒。 */
function describeCadence(schedule: ScheduleEntry): string {
  if (schedule.at) return "每天 " + schedule.at + " UTC";
  const every = schedule.everySecs || 0;
  if (every >= 3600 && every % 3600 === 0) return "每 " + every / 3600 + " 小时";
  if (every >= 60 && every % 60 === 0) return "每 " + every / 60 + " 分钟";
  return "每 " + every + " 秒";
}

/** 定时任务面板；表单有“每隔 N 分钟”和“每天 HH:MM”两种互斥的输入。 */
export function SchedulePanel(props: SchedulePanelProps) {
  const { schedules, state, onCreate, onToggle, onDelete } = props;
  const [prompt, setPrompt] = useState("");
  const [minutes, setMinutes] = useState("60");
  const [at, setAt] = useState("");

  /* 两种输入只允许一种生效：填了 at 就按每日时刻建，否则用分钟数（下限 1 分钟）。 */
  const submit = () => {
    const text = prompt.trim();
    if (!text) return;
    const input: ScheduleInput = at.trim()
      ? { prompt: text, at: at.trim() }
      : { prompt: text, everySecs: Math.max(1, Math.round((Number(minutes) || 60) * 60)) };
    /* 只有创建成功才清空表单，失败时保留用户输入便于重试。 */
    void onCreate(input).then((ok) => {
      if (!ok) return;
      setPrompt("");
      setMinutes("60");
      setAt("");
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
            <p className={styles.prompt}>{schedule.prompt}</p>
            <div className={styles.meta}>
              <span>{describeCadence(schedule)}</span>
              <span>{schedule.paused ? "已暂停" : "下次 " + formatMoment(schedule.nextAt)}</span>
              {schedule.lastFired != null ? <span>{"上次 " + formatMoment(schedule.lastFired)}</span> : null}
            </div>
            <div className={styles.actions}>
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
            或每天（UTC，HH:MM）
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
            应用运行期间才触发；错过多次只补跑一次（schedule.fired 记录 missed）。时间按 UTC 存储，这里显示本地时间。
          </p>
        </div>
      </div>
    </section>
  );
}
