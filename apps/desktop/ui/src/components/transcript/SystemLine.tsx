import type { SystemBlock } from "../../types";

export function SystemLine({ block }: { block: SystemBlock }) {
  return (
    <div className="blk blk-system" data-kind="system">
      <div className="msg-system">{block.text}</div>
    </div>
  );
}
