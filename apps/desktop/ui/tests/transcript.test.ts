/** transcript 切轮单测：splitTurns 把线性 blocks 切成「前言 + 每轮 user 及其后续块」。
 * 覆盖 user 切轮、工具块归属、连续 user、空输入、压缩块位置与 live 挂载。
 */
import { describe, expect, it } from "vitest";
import type { FlowItem, TurnItem } from "../src/lib/transcript";
import { splitTurns } from "../src/lib/transcript";
import type {
  AssistantBlock,
  Block,
  CompactionBlock,
  RunState,
  SystemBlock,
  ToolBlock,
  UserBlock,
} from "../src/types";

/** 构造一条最小 user 块；id 用来识别切轮结果。 */
function user(id: string): UserBlock {
  return { kind: "user", id, text: "用户 " + id, createdAt: 1 };
}

/** 构造一条最小 assistant 块。 */
function assistant(id: string): AssistantBlock {
  return { kind: "assistant", id, text: "", reasoning: "", reasoningSeconds: 0, tools: [], createdAt: 1 };
}

/** 构造一条独立工具块（找不到 owner 时出现的那种）。 */
function tool(callId: string): ToolBlock {
  return {
    kind: "tool",
    callId,
    name: "shell",
    arguments: "{}",
    content: "",
    isError: false,
    durationMs: null,
    status: "done",
  };
}

/** 构造一条系统块。 */
function system(id: string): SystemBlock {
  return { kind: "system", id, role: "system", text: "系统 " + id, createdAt: 1 };
}

/** 构造一条压缩标记块。 */
function compaction(id: string): CompactionBlock {
  return { kind: "compaction", id, covered: 2, summaryTokens: 10 };
}

/** 构造一份处于 running 状态的最小 RunState。 */
function liveRun(): RunState {
  return {
    runId: "r1",
    startedAt: 0,
    status: "running",
    reasoning: "",
    firstTextAt: 0,
    segments: [],
    tools: {},
    toolOrder: [],
    flushed: {},
    usage: null,
    committed: false,
  };
}

/** 断言某项是 turn 并收窄类型，避免测试里到处写非空断言。 */
function asTurn(item: FlowItem | undefined): TurnItem {
  if (!item || item.kind !== "turn") throw new Error("expected a turn item");
  return item;
}

describe("splitTurns", () => {
  it("按 user 块切轮：每条 user 开一轮，后续 assistant/tool 归入该轮", () => {
    const items = splitTurns(
      [system("s0"), user("u1"), assistant("a1"), tool("t1"), user("u2"), assistant("a2")],
      null,
    );
    expect(items.map((item) => item.kind)).toEqual(["preamble", "turn", "turn"]);
    const first = asTurn(items[1]);
    expect(first.user.id).toBe("u1");
    expect(first.blocks.map((block) => block.kind)).toEqual(["assistant", "tool"]);
    const second = asTurn(items[2]);
    expect(second.user.id).toBe("u2");
    expect(second.blocks).toHaveLength(1);
    expect(second.blocks[0].kind).toBe("assistant");
  });

  it("首条 user 之前的 system/compaction 作为前言，不混进第一轮", () => {
    const items = splitTurns([system("s0"), compaction("c0"), user("u1")], null);
    expect(items).toHaveLength(2);
    const preamble = items[0];
    expect(preamble.kind).toBe("preamble");
    if (preamble.kind === "preamble") {
      expect(preamble.blocks.map((block) => block.kind)).toEqual(["system", "compaction"]);
    }
    expect(asTurn(items[1]).blocks).toEqual([]);
  });

  it("连续 user 块各自成轮，前一轮 blocks 为空", () => {
    const items = splitTurns([user("u1"), user("u2"), user("u3")], null);
    expect(items.map((item) => item.kind)).toEqual(["turn", "turn", "turn"]);
    expect(asTurn(items[0]).blocks).toEqual([]);
    expect(asTurn(items[0]).user.id).toBe("u1");
    expect(asTurn(items[1]).blocks).toEqual([]);
    expect(asTurn(items[2]).user.id).toBe("u3");
  });

  it("空 blocks 且没有 run 时返回空数组", () => {
    expect(splitTurns([], null)).toEqual([]);
  });

  it("空 blocks 但有 run 时单独插一个 live 项", () => {
    const items = splitTurns([], liveRun());
    expect(items).toHaveLength(1);
    expect(items[0].kind).toBe("live");
  });

  it("压缩块插在 user 之后时归入当前轮，不打断切轮", () => {
    const items = splitTurns([user("u1"), assistant("a1"), compaction("c1"), user("u2")], null);
    expect(items.map((item) => item.kind)).toEqual(["turn", "turn"]);
    expect(asTurn(items[0]).blocks.map((block) => block.kind)).toEqual(["assistant", "compaction"]);
    expect(asTurn(items[1]).blocks).toEqual([]);
  });

  it("run 挂到最后一轮，不额外插入 live 项", () => {
    const run = liveRun();
    const items = splitTurns([user("u1"), assistant("a1"), user("u2")], run);
    expect(items.map((item) => item.kind)).toEqual(["turn", "turn"]);
    expect(asTurn(items[1]).live).toBe(run);
    expect(asTurn(items[0]).live).toBeNull();
  });

  it("只有前言且没有轮时，run 单独成 live 项", () => {
    const items = splitTurns([system("s0")], liveRun());
    expect(items.map((item) => item.kind)).toEqual(["preamble", "live"]);
  });

  it("不修改输入 blocks，同一输入可重复切分", () => {
    const blocks: Block[] = [system("s0"), user("u1"), assistant("a1")];
    const first = splitTurns(blocks, null);
    const second = splitTurns(blocks, null);
    expect(blocks).toHaveLength(3);
    expect(first).toEqual(second);
  });
});
