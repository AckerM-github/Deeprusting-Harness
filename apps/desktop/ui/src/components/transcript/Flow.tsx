import type { Block, RunState, UserBlock } from "../../types";
import { BlockView } from "./BlockView";
import { LiveBlock } from "./LiveBlock";
import { Turn } from "./Turn";

interface TurnItem {
  kind: "turn";
  user: UserBlock;
  blocks: Block[];
  live: RunState | null;
}

type FlowItem = { kind: "preamble"; blocks: Block[] } | { kind: "live" } | TurnItem;

/* 把线性的 blocks 切成「轮」：每条 user 消息开一轮，直到下一条 user 为止。
 * 第一条 user 之前的 system/compaction 作为前言原样渲染。 */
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

/* #flow 消息流：按轮分组，轮内一步一步展示；末尾正在生成的一轮附一个 LiveBlock。
 * 滚动（.scroll 容器、自动滚底、flowTail）由外壳负责，这里不管。 */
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
