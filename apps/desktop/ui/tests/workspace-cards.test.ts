/** 工作区改动卡片的数据层单测：投影 → 外部 store、通知去重、diff 负载收窄、状态与增删文案。
 * 卡片 DOM 依赖 React/Tauri，vitest 的 node 环境不测；这里只锁住组件依赖的纯函数。
 */
import { afterEach, describe, expect, it } from "vitest";

import { projectionWorkspace } from "../src/lib/projections";
import {
  publishWorkspaceCard,
  resetWorkspaceCard,
  subscribeWorkspaceCard,
  workspaceCardSnapshot,
} from "../src/lib/workspace-cards";
import {
  formatWorkspaceDelta,
  parseWorkspaceDiffView,
  workspaceStatusLabel,
} from "../src/types-workspace";

/** 与 Rust 侧 workspace 投影同形的夹具：files 里带 path/status/additions/deletions。 */
const workspaceProjection = {
  workspace: {
    files: [
      { path: "crates/core/src/lib.rs", status: "M", additions: 3, deletions: 1 },
      { path: "notes.md", status: "??", additions: 0, deletions: 0 },
    ],
  },
};

afterEach(() => {
  resetWorkspaceCard();
});

describe("workspace card store", () => {
  it("发布投影后快照带上会话 id、文件与合计增删", () => {
    publishWorkspaceCard("s1", projectionWorkspace(workspaceProjection));
    const snapshot = workspaceCardSnapshot();
    expect(snapshot.sessionId).toBe("s1");
    expect(snapshot.diff.files.map((file) => file.path)).toEqual([
      "crates/core/src/lib.rs",
      "notes.md",
    ]);
    expect(snapshot.diff.additions).toBe(3);
    expect(snapshot.diff.deletions).toBe(1);
  });

  it("同一份投影重复发布不通知订阅者", () => {
    let calls = 0;
    const unsubscribe = subscribeWorkspaceCard(() => {
      calls += 1;
    });
    publishWorkspaceCard("s1", projectionWorkspace(workspaceProjection));
    publishWorkspaceCard("s1", projectionWorkspace(workspaceProjection));
    expect(calls).toBe(1);
    unsubscribe();
  });

  it("改动变化时通知订阅者", () => {
    let calls = 0;
    const unsubscribe = subscribeWorkspaceCard(() => {
      calls += 1;
    });
    publishWorkspaceCard("s1", projectionWorkspace(workspaceProjection));
    publishWorkspaceCard("s2", projectionWorkspace(workspaceProjection));
    expect(calls).toBe(2);
    expect(workspaceCardSnapshot().sessionId).toBe("s2");
    unsubscribe();
  });

  it("空投影发布后卡片不显示文件", () => {
    publishWorkspaceCard("s1", projectionWorkspace({}));
    expect(workspaceCardSnapshot().diff.files).toEqual([]);
    expect(workspaceCardSnapshot().sessionId).toBe("s1");
  });

  it("reset 清空会话与文件", () => {
    publishWorkspaceCard("s1", projectionWorkspace(workspaceProjection));
    resetWorkspaceCard();
    const snapshot = workspaceCardSnapshot();
    expect(snapshot.sessionId).toBe("");
    expect(snapshot.diff.files).toEqual([]);
  });
});

describe("workspace labels", () => {
  it("把 git 状态映射成中文标签", () => {
    expect(workspaceStatusLabel("M")).toBe("修改");
    expect(workspaceStatusLabel("modified")).toBe("修改");
    expect(workspaceStatusLabel("??")).toBe("未跟踪");
    expect(workspaceStatusLabel("A")).toBe("新增");
    expect(workspaceStatusLabel("D")).toBe("删除");
    expect(workspaceStatusLabel("R")).toBe("重命名");
    expect(workspaceStatusLabel("C")).toBe("复制");
    expect(workspaceStatusLabel("U")).toBe("冲突");
    expect(workspaceStatusLabel("")).toBe("修改");
    expect(workspaceStatusLabel("X")).toBe("X");
  });

  it("增删文案在两边都为 0 时留空", () => {
    expect(formatWorkspaceDelta(3, 1)).toBe("+3 -1");
    expect(formatWorkspaceDelta(0, 0)).toBe("");
    expect(formatWorkspaceDelta(Number.NaN, -2)).toBe("");
  });
});

describe("parseWorkspaceDiffView", () => {
  it("接受 Rust workspace_diff 的 camelCase 负载", () => {
    const view = parseWorkspaceDiffView({
      root: "D:/repo",
      path: "src/lib.rs",
      diff: "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1 @@\n-one\n+two\n",
      truncated: true,
      bytes: 1024,
    });
    expect(view).not.toBeNull();
    expect(view?.root).toBe("D:/repo");
    expect(view?.path).toBe("src/lib.rs");
    expect(view?.diff).toContain("-one");
    expect(view?.truncated).toBe(true);
    expect(view?.bytes).toBe(1024);
  });

  it("字段缺失或类型不对时降级而不是抛错", () => {
    expect(parseWorkspaceDiffView(null)).toBeNull();
    expect(parseWorkspaceDiffView("oops")).toBeNull();
    expect(parseWorkspaceDiffView({ diff: 42 })).toBeNull();
    const view = parseWorkspaceDiffView({ diff: "x", bytes: "abc", truncated: "yes" });
    expect(view?.bytes).toBe(0);
    expect(view?.truncated).toBe(false);
    expect(view?.root).toBe("");
  });

  it("没有 diff 文本视为不可展示", () => {
    expect(parseWorkspaceDiffView({ root: "r", path: "p" })).toBeNull();
  });
});
