/** DeepRusting 桌面端前端入口：把 React 根组件挂到 index.html 的 #root 上，
 * 并固定样式加载顺序（字体 → 设计 token → 基础样式 → 页面样式）。
 * 这里不做任何业务判断；页面状态与交互全部在 App.tsx 及其子组件里。 */
import React from "react";
import { createRoot } from "react-dom/client";
import App from "./App";
import "./styles/fonts.css";
import "./styles/tokens.css";
import "./styles/base.css";
import "./styles/app.css";

const host = document.getElementById("root");
if (!host) throw new Error("#root is missing from index.html");
createRoot(host).render(<React.StrictMode><App /></React.StrictMode>);
