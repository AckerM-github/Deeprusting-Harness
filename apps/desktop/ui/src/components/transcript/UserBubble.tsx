import type { UserBlock } from "../../types";

export function UserBubble({ block }: { block: UserBlock }) {
  return (
    <div className="blk blk-user" data-kind="user">
      <div className="msg-user">{block.text}</div>
    </div>
  );
}
