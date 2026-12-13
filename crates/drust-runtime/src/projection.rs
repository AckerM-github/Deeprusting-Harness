//! 投影服务：把折叠后的会话视图投影成命名文档。
//!
//! 投影注册表本身在 drust-projection 里，这里只是把它包成 kernel 服务，让
//! runtime-projection 插件行成为唯一决定用哪张投影表的来源。

use std::fmt;
use std::sync::Arc;

use drust_projection::Registry;
use drust_session::{fold, Event, SessionHeader, SessionView};
use serde_json::{Map, Value};

/// 类型化服务：投影注册表。
#[derive(Clone)]
pub struct ProjectionService {
    registry: Arc<Registry>,
}

impl ProjectionService {
    /// 用内置投影表创建服务。
    pub fn new() -> Self {
        Self {
            registry: Arc::new(drust_projection::builtin()),
        }
    }

    /// 用调用方提供的注册表创建服务（覆盖或裁剪内置表）。
    pub fn with_registry(registry: Registry) -> Self {
        Self {
            registry: Arc::new(registry),
        }
    }

    /// 把日志折叠成视图。
    pub fn fold(&self, header: &SessionHeader, events: &[Event]) -> SessionView {
        fold(header, events)
    }

    /// 全部投影：key 到整值 JSON，按 key 升序。
    pub fn project_all(&self, view: &SessionView) -> Map<String, Value> {
        self.registry.project_all(view)
    }

    /// 单个投影；未注册时返回 None。
    pub fn project(&self, key: &str, view: &SessionView) -> Option<Value> {
        self.registry.project(key, view)
    }

    /// 已注册的投影 key，升序。
    pub fn keys(&self) -> Vec<&'static str> {
        self.registry.keys()
    }
}

impl Default for ProjectionService {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for ProjectionService {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProjectionService")
            .field("keys", &self.keys())
            .finish()
    }
}
