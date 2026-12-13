/** block 分发器：按 kind 选具体渲染组件，等价于旧版 buildBlock/paintBlock。
 * 每种分支自己带 .blk 外壳与 data-kind（CSS 依赖这个属性做布局/主题）。
 * 新增 block 类型时要同时在这里补 case，否则 switch 静默返回 undefined。
 */
import type { Block } from "../../types";
import { AssistantBlock } from "./AssistantBlock";
import { CompactionLine } from "./CompactionLine";
import { SystemLine } from "./SystemLine";
import { ToolCard } from "./ToolCard";
import { UserBubble } from "./UserBubble";

/** 单块渲染；tool 块单独包一层 .blk-assistant，保证与 assistant 消息同样的缩进。 */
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
