/** agent 提问弹窗：模型通过 bridge 的 questionAsked 事件向用户要一个答案。
 * 交互约束：选项点一下就提交；允许自由输入时 Enter 提交、Shift+Enter 换行；
 * Esc / 背景点击 / 关闭按钮都按“跳过”处理，不会伪造一个答案回给 Rust。
 * 同一时刻只展示一个问题（App 侧 questionRef 单问题覆盖）。
 */
import { useEffect, useRef, useState } from "react";
import type { QuestionAsked } from "../types";

/** 提问弹窗入参；request 为 null 时关闭。 */
export interface QuestionDialogProps {
  /** 当前问题（标题、选项、是否允许自定义输入）。 */
  request: QuestionAsked | null;
  /** 提交回答；会 trim，空串不提交。 */
  onSubmit(answer: string): void;
  /** 跳过/关闭：给 Rust 回“未回答”，让 agent 自己决定下一步。 */
  onDismiss(): void;
}

/** 来源会话的展示名：优先会话标题，其次短 id（多会话并行时要能分清算谁的提问）。 */
function sessionLabel(title: string | null | undefined, sessionId: string): string {
  const name = (title || "").trim();
  if (name) return name;
  const raw = (sessionId || "").trim();
  if (!raw) return "";
  if (raw.length <= 10) return raw;
  return "…" + raw.slice(-8);
}

/** 提问弹窗；本地只保存自由输入草稿，选项直接回抛。 */
export function QuestionDialog({ request, onSubmit, onDismiss }: QuestionDialogProps) {
  const dialogRef = useRef<HTMLDialogElement | null>(null);
  const inputRef = useRef<HTMLTextAreaElement | null>(null);
  const [text, setText] = useState("");

  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) return;
    if (request) {
      /* 每个新问题都从空输入开始，避免把上一个问题的回答带过来。 */
      setText("");
      if (!dialog.open) dialog.showModal();
      const first = dialog.querySelector<HTMLButtonElement>(".question-option");
      if (first) first.focus();
      else inputRef.current?.focus();
    } else if (dialog.open) {
      dialog.close();
    }
  }, [request]);

  const allowCustom = !!request && request.allowCustom;
  const trimmed = text.trim();
  const canSubmit = trimmed.length > 0;
  const sessionName = request ? sessionLabel(request.sessionTitle, request.sessionId) : "";

  /* 选项和自由输入走同一条提交路径，顺序与行为一致。 */
  const submit = () => {
    if (!canSubmit) return;
    onSubmit(trimmed);
  };

  return (
    <dialog
      className="settings question-dialog"
      id="questionDialog"
      aria-label="需要你回答"
      ref={dialogRef}
      onCancel={(event) => {
        event.preventDefault();
        onDismiss();
      }}
      onClick={(event) => {
        if (event.target === event.currentTarget) onDismiss();
      }}
    >
      <form
        className="settings-card"
        method="dialog"
        onSubmit={(event) => {
          event.preventDefault();
          submit();
        }}
      >
        <header className="settings-head">
          <h2 className="settings-title">需要你回答</h2>
          {sessionName ? (
            <span className="dialog-session" id="questionSession" title={sessionName}>
              {sessionName}
            </span>
          ) : null}
          <button className="icon-btn" id="questionClose" type="button" aria-label="跳过并关闭" onClick={onDismiss}>
            <svg className="icon" aria-hidden="true"><use href="#i-x" /></svg>
          </button>
        </header>
        <p className="confirm-text" id="questionText">{request ? request.question : ""}</p>
        {request && request.options.length ? (
          <div className="question-options" id="questionOptions">
            {request.options.map((option) => (
              <button
                className="question-option"
                type="button"
                key={option}
                onClick={() => onSubmit(option)}
              >
                {option}
              </button>
            ))}
          </div>
        ) : null}
        {allowCustom ? (
          <textarea
            className="question-input"
            id="questionInput"
            ref={inputRef}
            rows={3}
            placeholder="输入你的回答…"
            value={text}
            onChange={(event) => setText(event.target.value)}
            onKeyDown={(event) => {
              if (event.key !== "Enter" || event.shiftKey) return;
              event.preventDefault();
              submit();
            }}
          />
        ) : null}
        <p className="question-hint">选择一项或直接输入；按 Esc 跳过这个问题。</p>
        <div className="settings-actions">
          <button className="ghost-btn" id="questionSkip" type="button" onClick={onDismiss}>跳过</button>
          <button className="primary-btn" id="questionSubmit" type="submit" disabled={!canSubmit}>提交</button>
        </div>
      </form>
    </dialog>
  );
}
