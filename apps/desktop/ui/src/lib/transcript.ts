/** transcript 切轮纯函数：把线性的 blocks 切成「轮」再交给 Flow 渲染。
 * 本文件不依赖 React、不读时钟、不改输入数组，只做形状转换；
 * 同一份 blocks 必须得到同一份切分结果（组件与单测共用同一套规则）。
 */

import type { Block, RunState, UserBlock } from "../types";

/** 切分结果：一轮 = 一条 user 消息 + 之后的非 user 块 + 可选的进行中状态。 */
export interface TurnItem {
  kind: "turn";
  user: UserBlock;
  blocks: Block[];
  live: RunState | null;
}

/** 渲染项：首条 user 之前的块（前言）、独立 live 项，或一轮对话。 */
export type FlowItem = { kind: "preamble"; blocks: Block[] } | { kind: "live" } | TurnItem;

/** 把线性的 blocks 切成「轮」：每条 user 消息开一轮，直到下一条 user 为止。
 * 第一条 user 之前的 system/compaction 作为前言原样渲染。
 * run 非空时挂到最后一轮上（优先），没有轮可挂才单独插一个 live 项。 */
export function splitTurns(blocks: Block[], run: RunState | null): FlowItem[] {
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
