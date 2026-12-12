import type { CompactionBlock } from "../../types";
import { formatTokens } from "./ToolCard";

/* 旧 buildBlock 的 compaction 分支：整行横线 + 居中说明。 */
export function CompactionLine({ block }: { block: CompactionBlock }) {
  const covered = block.covered || 0;
  return (
    <div className="blk" data-kind="compaction">
      <div className="blk-compaction">
        <span className="compaction-text">
          {"上下文已压缩（覆盖 " + covered + " 条，摘要 " + formatTokens(block.summaryTokens) + " tokens）"}
        </span>
      </div>
    </div>
  );
}
