import type { Block } from "../../types";
import { AssistantBlock } from "./AssistantBlock";
import { CompactionLine } from "./CompactionLine";
import { SystemLine } from "./SystemLine";
import { ToolCard } from "./ToolCard";
import { UserBubble } from "./UserBubble";

/* 对应旧 buildBlock/paintBlock：每种 block 自带 .blk 外壳和 data-kind。 */
export function BlockView({ block }: { block: Block }) {
  switch (block.kind) {
    case "user":
      return <UserBubble block={block} />;
    case "assistant":
      return <AssistantBlock block={block} />;
    case "system":
      return <SystemLine block={block} />;
    case "compaction":
      return <CompactionLine block={block} />;
    case "tool":
      return (
        <div className="blk blk-assistant" data-kind="tool">
          <div className="tool-group">
            <ToolCard tool={block} />
          </div>
        </div>
      );
  }
}
