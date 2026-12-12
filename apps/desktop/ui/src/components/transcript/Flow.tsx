import type { Block, RunState } from "../../types";
import { BlockView } from "./BlockView";
import { LiveBlock } from "./LiveBlock";

/* #flow 消息流：已提交的 blocks + 末尾正在生成的 LiveBlock。
 * 滚动（.scroll 容器、自动滚底、flowTail）由外壳负责，这里不管。 */
export function Flow({ blocks, run }: { blocks: Block[]; run: RunState | null }) {
  return (
    <div className="flow" id="flow">
      {blocks.map((block) => (
        <BlockView key={block.kind === "tool" ? block.callId : block.id} block={block} />
      ))}
      {run ? <LiveBlock run={run} /> : null}
    </div>
  );
}
