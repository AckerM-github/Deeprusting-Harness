/** 消息流容器：把线性的 blocks 切成“轮”再渲染，末尾挂正在生成的一轮。
 * 滚动容器与自动滚底由外层 App 负责（stick 阈值 120px），本组件只产出 DOM。
 */
import type { Block, RunState, UserBlock } from "../../types";
import { BlockView } from "./BlockView";
import { LiveBlock } from "./LiveBlock";
import { Turn } from "./Turn";

/** 切分结果：一轮 = 一条 user 消息 + 之后的非 user 块 + 可选的进行中状态。 */
interface TurnItem {
  kind: "turn";
  user: UserBlock;
  blocks: Block[];
  live: RunState | null;
}

/** 渲染项：首条 user 之前的块（前言）、独立 live 项，或一轮对话。 */
type FlowItem = { kind: "preamble"; blocks: Block[] } | { kind: "live" } | TurnItem;

/** 把线性的 blocks 切成「轮」：每条 user 消息开一轮，直到下一条 user 为止。
 * 第一条 user 之前的 system/compaction 作为前言原样渲染。
 * run 非空时挂到最后一轮上（优先），没有轮可挂才单独插一个 live 项。 */
function splitTurns(blocks: Block[], run: RunState | null): FlowItem[] {
  const items: FlowItem[] = [];
  const preamble: Block[] = [];
  let current: TurnItem | null = null;
  for (const block of blocks) {
    if (block.kind === "user") {
      current = { kind: "turn", user: block, blocks: [], live: null };
      items.push(current);
    } else if (current) {
      current.blocks.push(block);
    } else {
      preamble.push(block);
    }
  }
  if (preamble.length > 0) items.unshift({ kind: "preamble", blocks: preamble });
  if (run) {
    const last = items[items.length - 1];
    if (last && last.kind === "turn") last.live = run;
    else items.push({ kind: "live" });
  }
  return items;
}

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
          />
        );
      })}
    </div>
  );
}
