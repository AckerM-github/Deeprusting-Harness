/** 系统提示行（错误通知、压缩说明、状态变更等），纯文本、不带交互。
 * 与 ErrorBar 的区别：这是消息流里的历史记录，ErrorBar 是当前会话的实时错误条。
 */
import type { SystemBlock } from "../../types";

/** 系统消息行；文本原样显示（不解析 markdown）。 */
export function SystemLine({ block }: { block: SystemBlock }) {
  return (
    <div className="blk blk-system" data-kind="system">
      <div className="msg-system">{block.text}</div>
    </div>
  );
}
