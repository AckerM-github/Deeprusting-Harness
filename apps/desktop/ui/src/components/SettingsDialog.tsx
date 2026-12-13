/** 设置弹窗：API 地址 / 模型 / Key / 系统提示 / 权限 / 异步委派 / 计划模式 / 主题，
 * 以及定时任务面板与累计用量。受控表单：open 时从 view 重置字段，保存时只发改动过的字段；
 * baselineRef 记住打开时的值，用来 diff（环境变量提供的项没改就不发，避免钉进配置文件）。
 */
import { useLayoutEffect, useRef, useState } from "react";
import type { SandboxLevel, ScheduleEntry, ScheduleInput, SettingsPatch, SettingsView, UsageSummary } from "../types";
import { SchedulePanel } from "./SchedulePanel";

/** 设置弹窗入参；设置读取、保存与定时任务 IPC 全部由 App 注入。 */
export interface SettingsDialogProps {
  /** 是否打开；内部用原生 dialog 的 showModal/close 同步。 */
  open: boolean;
  /** 当前生效的设置视图（可能含 null 字段）。 */
  view: SettingsView;
  /** 累计用量；null 表示还没加载到。 */
  usage: UsageSummary | null;
  /** 用量加载状态文案（失败/加载中）。 */
  usageState: string;
  /** 当前是否深色主题。 */
  dark: boolean;
  onClose(): void;
  /** 只带改动字段的 patch；App 负责调 bridge.settingsSet。 */
  onSave(patch: SettingsPatch): void;
  /** 主题切换立即生效并持久化（不需要点保存）。 */
  onThemeChange(dark: boolean): void;
  schedules: ScheduleEntry[];
  schedulesState: string;
  onScheduleCreate(input: ScheduleInput): Promise<boolean>;
  onScheduleToggle(id: string, paused: boolean): Promise<void>;
  onScheduleDelete(id: string): Promise<void>;
}

/** token 数量缩写：1.2k；不足 1000 显示原数（与状态栏口径一致）。 */
function formatTokens(count: number): string {
  const n = Number(count) || 0;
  if (n < 1000) return String(n);
  return (n / 1000).toFixed(1).replace(/\.0$/, "") + "k";
}

/* 旧 settingsNote 的文案由 bridge.kind 决定，但 props 契约里没有 kind；
 * 就地按旧 bridge 选型的同一条件探测 window.__TAURI__。 */
/** 是否运行在 Tauri 里：旧 bridge 也是按 window.__TAURI__ 选型，这里沿用同一判断。 */
function isTauriRuntime(): boolean {
  if (typeof window === "undefined") return false;
  const tauri = (window as unknown as { __TAURI__?: unknown }).__TAURI__;
  return typeof tauri === "object" && tauri !== null;
}

const NOTE_MOCK =
  "当前是 file:// 预览模式：会话与事件都由内置 Mock 生成，不会读写磁盘。在 Tauri 里打开会自动切换到本地 IPC。";
const NOTE_TAURI =
  "这里显示的是本轮实际生效的值（settings_get）；标了「环境变量」的来自进程环境，改配置文件不会覆盖它。";

/* 沙箱下拉的选项：value 就是 Rust 侧存下的 wire 名称，risk 是选中时的风险说明。 */
const SANDBOX_OPTIONS: ReadonlyArray<{ value: SandboxLevel; label: string; risk: string }> = [
  { value: "read-only", label: "只读", risk: "工具只能读取文件，写入文件或改动系统都会被拒绝。" },
  { value: "workspace-write", label: "工作区可写（推荐）", risk: "只能改动当前工作目录内的文件，目录之外保持只读。" },
  { value: "danger-full-access", label: "完全访问", risk: "不再限制读写范围，被注入的命令可以改到磁盘任意位置，只在信任当前任务时使用。" },
];

/* Rust 侧可能送来旧版本不认识的字符串；兜底到默认级别。 */
/** 沙箱级别收窄；Rust 可能送来旧版本不认识的字符串，兜底到默认级别。 */
function normalizeSandbox(value: string | null | undefined): SandboxLevel {
  for (const option of SANDBOX_OPTIONS) {
    if (option.value === value) return option.value;
  }
  return "workspace-write";
}

/** 沙箱级别 → 中文标签；未知级别返回空串。 */
function sandboxLabel(level: SandboxLevel): string {
  for (const option of SANDBOX_OPTIONS) {
    if (option.value === level) return option.label;
  }
  return "";
}

/** 沙箱级别 → 风险说明，显示在下拉框下方。 */
function sandboxRisk(level: SandboxLevel): string {
  for (const option of SANDBOX_OPTIONS) {
    if (option.value === level) return option.risk;
  }
  return "";
}

/** 设置弹窗本体；字段全部是本地 state，只有“保存”或“主题”会外抛事件。 */
export function SettingsDialog(props: SettingsDialogProps) {
  const {
    open,
    view,
    usage,
    usageState,
    dark,
    onClose,
    onSave,
    onThemeChange,
    schedules,
    schedulesState,
    onScheduleCreate,
    onScheduleToggle,
    onScheduleDelete,
  } = props;
  const dialogRef = useRef<HTMLDialogElement | null>(null);
  /* 打开时的快照：保存时逐字段与它比较，只发改动过的值（含环境变量字段的特殊处理）。 */
  const baselineRef = useRef<SettingsView | null>(null);
  const [baseUrl, setBaseUrl] = useState("");
  const [model, setModel] = useState("");
  const [apiKey, setApiKey] = useState("");
  const [system, setSystem] = useState("");
  const [askShell, setAskShell] = useState(true);
  const [sandbox, setSandbox] = useState<SandboxLevel>("workspace-write");
  const [asyncAgents, setAsyncAgents] = useState(true);
  const [planMode, setPlanMode] = useState(false);

  /* App 里 state.settings 可能是 null；声明按契约非空，运行时兜底。 */
  const shown: SettingsView | null = view;
  const viewRef = useRef<SettingsView | null>(shown);
  /* Rust 侧的可空字段会以 null 出现（system 未设置就是 null），表单状态一律用 "" 表示。 */
  const text = (value: string | null | undefined): string => (value == null ? "" : String(value));
  viewRef.current = shown;

  /* 旧 fillSettings 与 openModal 是同步执行的：同一个 layout effect 里重置字段再 showModal，
   * 避免打开瞬间看到上一次的旧值；也只依赖 open，不依赖 view 的对象身份。 */
  useLayoutEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) return;
    if (open) {
      const current = viewRef.current;
      baselineRef.current = current;
      setBaseUrl(text(current && current.baseUrl));
      setModel(text(current && current.model));
      setSystem(text(current && current.system));
      setApiKey("");
      setAskShell(current ? current.askShell !== false : true);
      setSandbox(normalizeSandbox(current && current.sandbox));
      setAsyncAgents(current ? current.asyncAgents !== false : true);
      setPlanMode(current ? current.planMode === true : false);
      if (!dialog.open) dialog.showModal();
    } else if (dialog.open) {
      dialog.close();
    }
  }, [open]);

  /* 组装 patch：API Key 只在输入了新值时发送（留空表示保持），
   * 其余字段与快照比较后才发送；baseUrl/model 若来自环境变量且用户没改，则不发送。 */
  const save = () => {
    const prev = baselineRef.current;
    const patch: SettingsPatch = {};
    const prevBaseUrl = text(prev && prev.baseUrl);
    const prevModel = text(prev && prev.model);
    const prevSystem = text(prev && prev.system);
    const prevAskShell = prev ? prev.askShell !== false : true;
    const prevSandbox = normalizeSandbox(prev && prev.sandbox);
    const prevAsyncAgents = prev ? prev.asyncAgents !== false : true;
    const prevPlanMode = prev ? prev.planMode === true : false;
    const nextBaseUrl = text(baseUrl).trim();
    const nextModel = text(model).trim();
    const nextSystem = text(system).trim();
    /* 环境变量提供的值只在用户真的改过时才发送，避免把它钉进配置文件。 */
    if (!(prev !== null && prev.baseUrlFromEnv && nextBaseUrl === prevBaseUrl)) patch.baseUrl = nextBaseUrl;
    if (!(prev !== null && prev.modelFromEnv && nextModel === prevModel)) patch.model = nextModel;
    if (nextSystem !== prevSystem) patch.system = nextSystem;
    if (apiKey) patch.apiKey = apiKey;
    if (askShell !== prevAskShell) patch.askShell = askShell;
    if (sandbox !== prevSandbox) patch.sandbox = sandbox;
    if (asyncAgents !== prevAsyncAgents) patch.asyncAgents = asyncAgents;
    if (planMode !== prevPlanMode) patch.planMode = planMode;
    onSave(patch);
  };

  /* 只用最近 3 天：面板空间有限，更早的汇总在 Rust 侧仍有记录。 */
  const totals = usage && usage.totals ? usage.totals : null;
  const days = usage && Array.isArray(usage.by_day) ? usage.by_day.slice(-3).reverse() : [];
  const usageMeta = totals
    ? days.length
      ? "最近 " + days.length + " 天"
      : "最近 3 天无记录"
    : usageState || "暂无用量数据";
  /* 成本显示精度：美元 ≥1 保留两位，否则四位，避免小额显示成 $0.00。 */
  const cost = totals ? Number(totals.cost_usd || 0) : 0;

  return (
    <dialog
      className="settings"
      id="settingsDialog"
      aria-label="设置"
      ref={dialogRef}
      onCancel={onClose}
      onClick={(event) => {
        if (event.target === event.currentTarget) onClose();
      }}
    >
      <form className="settings-card" method="dialog">
        <header className="settings-head">
          <h2 className="settings-title">设置</h2>
          <button className="icon-btn" id="settingsClose" type="button" aria-label="关闭设置" onClick={onClose}>
            <svg className="icon" aria-hidden="true"><use href="#i-x" /></svg>
          </button>
        </header>

        <dl className="settings-list" id="settingsList">
          <div className="settings-row">
            <dt>数据目录</dt>
            <dd id="setDataDir">{shown && shown.dataDir ? shown.dataDir : "—"}</dd>
          </div>
        </dl>

        <div className="settings-fields">
          <div className="settings-field">
            <div className="settings-field-head">
              <label className="settings-label" htmlFor="setBaseUrlInput">API 地址</label>
              <span className="env-badge" id="setBaseUrlEnvBadge" hidden={!shown || !shown.baseUrlFromEnv}>环境变量</span>
            </div>
            <input
              className="settings-input"
              id="setBaseUrlInput"
              type="text"
              spellCheck={false}
              autoComplete="off"
              placeholder="https://api.deepseek.com"
              value={baseUrl}
              onChange={(event) => setBaseUrl(event.target.value)}
            />
            <p className="settings-hint" id="setBaseUrlHint" hidden={!shown || !shown.baseUrlFromEnv}>这一项由进程环境提供，保存不会覆盖它。</p>
          </div>

          <div className="settings-field">
            <div className="settings-field-head">
              <label className="settings-label" htmlFor="setModelInput">模型</label>
              <span className="env-badge" id="setModelEnvBadge" hidden={!shown || !shown.modelFromEnv}>环境变量</span>
            </div>
            <input
              className="settings-input"
              id="setModelInput"
              type="text"
              spellCheck={false}
              autoComplete="off"
              placeholder="deepseek-chat"
              value={model}
              onChange={(event) => setModel(event.target.value)}
            />
            <p className="settings-hint" id="setModelHint" hidden={!shown || !shown.modelFromEnv}>这一项由进程环境提供，保存不会覆盖它。</p>
          </div>

          <div className="settings-field">
            <div className="settings-field-head">
              <label className="settings-label" htmlFor="setApiKeyInput">API Key</label>
              <span className="settings-value" id="setApiKey">{shown && shown.apiKeySet ? "已配置" : "未配置"}</span>
            </div>
            <input
              className="settings-input"
              id="setApiKeyInput"
              type="password"
              autoComplete="new-password"
              placeholder={shown && shown.apiKeySet ? "已配置，留空则保持不变" : "未配置，输入新的 key"}
              value={apiKey}
              onChange={(event) => setApiKey(event.target.value)}
            />
          </div>

          <div className="settings-field">
            <div className="settings-field-head">
              <label className="settings-label" htmlFor="setSystemInput">系统提示</label>
              <span className="settings-value" id="setSystem">{shown && shown.system ? "已设置" : "可选"}</span>
            </div>
            <input
              className="settings-input"
              id="setSystemInput"
              type="text"
              spellCheck={false}
              autoComplete="off"
              placeholder="追加给模型的 system 提示，留空则清除"
              value={system}
              onChange={(event) => setSystem(event.target.value)}
            />
          </div>

          <div className="settings-field">
            <div className="settings-field-head">
              <span className="settings-label">执行命令前需要确认</span>
              <span className="settings-value" id="setAskShellValue">{askShell ? "开启" : "关闭"}</span>
            </div>
            <label className="settings-check" id="setAskShellCheck" data-on={askShell ? "true" : "false"}>
              <input id="setAskShellInput" type="checkbox" checked={askShell} onChange={(event) => setAskShell(event.target.checked)} />
              <span>需要审批的工具（例如 shell）在窗口里询问后再执行</span>
            </label>
            <p className="settings-hint">关闭后这些工具会直接执行、不再询问；只在信任当前任务时关闭。</p>
          </div>

          <div className="settings-field">
            <div className="settings-field-head">
              <label className="settings-label" htmlFor="setSandboxSelect">文件与命令权限</label>
              <span className="settings-value" id="setSandboxValue">{sandboxLabel(sandbox)}</span>
            </div>
            <select
              className="settings-input"
              id="setSandboxSelect"
              value={sandbox}
              onChange={(event) => setSandbox(normalizeSandbox(event.target.value))}
            >
              {SANDBOX_OPTIONS.map((option) => (
                <option key={option.value} value={option.value}>{option.label}</option>
              ))}
            </select>
            <p className="settings-hint" id="setSandboxHint">{sandboxRisk(sandbox)}</p>
          </div>

          <div className="settings-field">
            <div className="settings-field-head">
              <span className="settings-label">异步委派</span>
              <span className="settings-value" id="setAsyncAgentsValue">{asyncAgents ? "开启" : "关闭"}</span>
            </div>
            <label className="settings-check" id="setAsyncAgentsCheck" data-on={asyncAgents ? "true" : "false"}>
              <input id="setAsyncAgentsInput" type="checkbox" checked={asyncAgents} onChange={(event) => setAsyncAgents(event.target.checked)} />
              <span>spawn_agent 立刻返回，用 list_agents / wait_agent 跟进</span>
            </label>
            <p className="settings-hint">关闭后子 agent 只能同步跑完再返回，长任务会占住当前这一轮。</p>
          </div>

          <div className="settings-field">
            <div className="settings-field-head">
              <span className="settings-label">计划模式</span>
              <span className="settings-value" id="setPlanModeValue">{planMode ? "开启" : "关闭"}</span>
            </div>
            <label className="settings-check" id="setPlanModeCheck" data-on={planMode ? "true" : "false"}>
              <input id="setPlanModeInput" type="checkbox" checked={planMode} onChange={(event) => setPlanMode(event.target.checked)} />
              <span>新的会话从只读计划开始，模型调用 exit_plan_mode 后才允许改文件或执行命令</span>
            </label>
            <p className="settings-hint">计划模式下只能读文件、搜索和更新待办；想要直接动手就保持关闭。</p>
          </div>
        </div>

        <SchedulePanel
          schedules={schedules}
          state={schedulesState}
          onCreate={onScheduleCreate}
          onToggle={onScheduleToggle}
          onDelete={onScheduleDelete}
        />

        <div className="settings-theme">
          <span className="settings-theme-label">主题</span>
          <div className="segmented" role="group" aria-label="主题选择">
            <button className="segment" type="button" data-theme="dark" aria-pressed={dark} onClick={() => onThemeChange(true)}>深色</button>
            <button className="segment" type="button" data-theme="light" aria-pressed={!dark} onClick={() => onThemeChange(false)}>浅色</button>
          </div>
        </div>

        <div className="settings-actions">
          <button className="ghost-btn" id="settingsCancel" type="button" onClick={onClose}>取消</button>
          <button className="primary-btn" id="settingsSave" type="button" onClick={save}>保存</button>
        </div>

        <section className="settings-usage" id="settingsUsage" aria-label="累计用量">
          <div className="settings-usage-head">
            <h3 className="settings-usage-title">累计用量</h3>
            <span className="settings-usage-meta" id="usageState">{usageMeta}</span>
          </div>
          <dl className="usage-grid" id="usageTotals">
            {totals ? (
              <>
                <div className="usage-term"><dt className="usage-term-label">运行次数</dt><dd className="usage-term-value">{formatTokens(totals.runs || 0)}</dd></div>
                <div className="usage-term"><dt className="usage-term-label">输入 tokens</dt><dd className="usage-term-value">{formatTokens(totals.input_tokens || 0)}</dd></div>
                <div className="usage-term"><dt className="usage-term-label">输出 tokens</dt><dd className="usage-term-value">{formatTokens(totals.output_tokens || 0)}</dd></div>
                <div className="usage-term"><dt className="usage-term-label">累计成本</dt><dd className="usage-term-value">{"$" + cost.toFixed(cost >= 1 ? 2 : 4)}</dd></div>
              </>
            ) : null}
          </dl>
          {totals && Number(totals.unpriced_runs || 0) > 0 ? (
            <p className="settings-hint" id="usageUnpriced">
              {"其中 " + Number(totals.unpriced_runs) + " 次运行的模型不在价目表内，成本按 0 计。"}
            </p>
          ) : null}
          <ul className="usage-days" id="usageDays">
            {days.map((day, index) => (
              <li className="usage-day" key={(day.date || "day") + "-" + index}>
                <span className="usage-day-date">{day.date || ""}</span>
                <span className="usage-day-numbers">
                  {formatTokens(day.runs || 0) + " 次 · " + formatTokens((day.input_tokens || 0) + (day.output_tokens || 0)) + " tokens"}
                </span>
                <span className="usage-day-cost">{"$" + Number(day.cost_usd || 0).toFixed(4)}</span>
              </li>
            ))}
          </ul>
        </section>

        <p className="settings-note" id="settingsNote">{isTauriRuntime() ? NOTE_TAURI : NOTE_MOCK}</p>
      </form>
    </dialog>
  );
}
