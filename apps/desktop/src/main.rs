#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
//! 桌面端二进制入口。
//!
//! 只带上窗口子系统设置并调用库 crate 的 `run()`，不含任何业务逻辑；
//! release 构建下不弹控制台窗口。

fn main() {
    drust_desktop_lib::run()
}
