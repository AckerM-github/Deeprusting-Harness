/* DeepRusting — bridge 入口。
 * 旧 web/js/bridge.js 的 DR.createBridge()：检测 window.__TAURI__，
 * 有 core.invoke + core.Channel 走真实 IPC，否则退回内存 Mock。
 * 其它模块只依赖 ./types 的 Bridge，不直接碰 window.__TAURI__。 */

import type { Bridge } from "../types";
import { createMockBridge } from "./mock";
import { createTauriBridge, type ChannelCtor, type TauriInvoke } from "./tauri";

interface TauriCoreParts {
  invoke: TauriInvoke;
  Channel: ChannelCtor<unknown>;
}

/** 把未知的 window.__TAURI__ 收窄成可用的 core；形状不全时返回 null。 */
function readTauriCore(): TauriCoreParts | null {
  if (typeof window === "undefined") return null;
  const tauri = (window as unknown as { __TAURI__?: unknown }).__TAURI__;
  if (typeof tauri !== "object" || tauri === null) return null;
  const core = (tauri as { core?: unknown }).core;
  if (typeof core !== "object" || core === null) return null;
  const candidate = core as { invoke?: unknown; Channel?: unknown };
  if (typeof candidate.invoke !== "function" || typeof candidate.Channel !== "function") return null;
  return {
    /* 旧实现按 core 绑定 this，这里保持同样行为。 */
    invoke: (candidate.invoke as TauriInvoke).bind(core),
    Channel: candidate.Channel as ChannelCtor<unknown>,
  };
}

export function createBridge(): Bridge {
  const core = readTauriCore();
  return core ? createTauriBridge(core.invoke, core.Channel) : createMockBridge();
}
