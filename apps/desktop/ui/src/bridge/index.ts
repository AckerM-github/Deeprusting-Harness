/** DeepRusting — bridge 入口：检测运行环境，选择真实 Tauri IPC 或内存 Mock。
 * 有 window.__TAURI__.core.invoke + core.Channel 时用 createTauriBridge，否则 createMockBridge。
 * 关键约束：其它模块只依赖 types.ts 的 Bridge 接口，不直接碰 window.__TAURI__；
 * 「两套实现同接口」是这一层唯一要保证的不变量。 */

import type { Bridge } from "../types";
import { createMockBridge } from "./mock";
import { createTauriBridge, type ChannelCtor, type TauriInvoke } from "./tauri";

/** 从 window.__TAURI__ 收窄出来的最小 core 形状。 */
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

/** 创建当前环境下可用的 Bridge：检测到 Tauri 走真实 IPC，否则用内存 Mock。 */
export function createBridge(): Bridge {
  const core = readTauriCore();
  return core ? createTauriBridge(core.invoke, core.Channel) : createMockBridge();
}
