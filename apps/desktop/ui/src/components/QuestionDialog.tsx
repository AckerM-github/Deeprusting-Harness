import { useEffect, useRef, useState } from "react";
import type { QuestionAsked } from "../types";

export interface QuestionDialogProps {
  request: QuestionAsked | null;
  onSubmit(answer: string): void;
  onDismiss(): void;
}

/* agent 的提问：选项点一下就提交，允许自由输入时 Enter 提交、Shift+Enter 换行。
 * Esc / 背景点击 / 关闭按钮都按「跳过」处理，不会伪造一个答案。 */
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
