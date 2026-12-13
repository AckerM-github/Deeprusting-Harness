/** Vitest 配置：只跑 tests/ 下的纯函数单测，node 环境、无 DOM。
 * 刻意不复用 vite.config.ts：测试不参与桌面构建，避免 base/plugins 影响产物。
 */
import { defineConfig } from "vitest/config";

export default defineConfig({
  test: {
    environment: "node",
    include: ["tests/**/*.test.ts"],
  },
});
