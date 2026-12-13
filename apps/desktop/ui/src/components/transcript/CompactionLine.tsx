/** 上下文压缩提示行：插在消息流里，说明 Rust 侧把前面 N 条消息压成了摘要。
 * 纯展示，不参与折叠；token 数用 ToolCard 的 formatTokens 格式化保持一致。
 */
import type { CompactionBlock } from "../../types";
import { formatTokens } from "./ToolCard";

/** 压缩分隔行；covered 缺省按 0 处理（旧数据没有这个字段）。 */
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
