/** 用户消息气泡：纯文本展示（不走 markdown），位于每一轮的最上方。
 * 无交互、无状态，textarea 里的换行原样保留（靠 CSS white-space）。
 */
import type { UserBlock } from "../../types";

/** 用户气泡。 */
export function UserBubble({ block }: { block: UserBlock }) {
  return (
    <div className="blk blk-user" data-kind="user">
      <div className="msg-user">{block.text}</div>
    </div>
  );
}
