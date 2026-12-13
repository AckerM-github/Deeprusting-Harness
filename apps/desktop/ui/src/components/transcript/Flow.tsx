/** 消息流容器：把线性的 blocks 切成“轮”再渲染，末尾挂正在生成的一轮。
 * 滚动容器与自动滚底由外层 App 负责（stick 阈值 120px），本组件只产出 DOM。
 * 最后一轮要挂「工作区改动」卡片，所以把 last 传给 Turn。
 */
import { splitTurns } from "../../lib/transcript";
import type { Block, RunState } from "../../types";
import { BlockView } from "./BlockView";
import { LiveBlock } from "./LiveBlock";
import { Turn } from "./Turn";

/** 消息流；key 用 user.id / block.id（tool 块没有 id 时用 callId）保证重排时不丢状态。 */
export function Flow({ blocks, run }: { blocks: Block[]; run: RunState | null }) {
  const items = splitTurns(blocks, run);
  return (
    <div className="flow" id="flow">
      {items.map((item, index) => {
        if (item.kind === "preamble") {
          return (
            <div className="flow-preamble" key={"pre:" + index}>
              {item.blocks.map((block) => (
                <BlockView
                  key={block.kind === "tool" ? block.callId : block.id}
                  block={block}
                />
              ))}
            </div>
          );
        }
        if (item.kind === "live") {
          return run ? <LiveBlock key="live" run={run} /> : null;
        }
        return (
          <Turn
            key={item.user.id}
            user={item.user}
            blocks={item.blocks}
            live={item.live}
            last={index === items.length - 1}
          />
        );
      })}
    </div>
  );
}
