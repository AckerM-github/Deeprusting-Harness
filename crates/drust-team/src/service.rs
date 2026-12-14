//! TeamService：一个父会话的团队运行时服务。
//!
//! 负责：持有该会话的 [SubagentHost] 与惰性创建的 [TeamRuntime]，按当前装配
//! 提供委派工具（同步 `subagent`/`team` 或异步 `spawn_agent` 等）。不负责：写
//! 父会话日志、决定工具何时注册——那是 runtime-team 插件的职责。
//! 关键不变量：缓存归服务实例所有，不放进进程级静态表，因此不同 runtime /
//! 不同会话不共享子代理表；宿主可以把同一个服务注入后续轮次以保留活的子代理。

use std::sync::{Arc, Mutex, PoisonError};

use drust_tools::Tool;

use crate::progress::ProgressTx;
use crate::{ParentInfo, SubagentHost, TeamRuntime};

/// 一个父会话的团队运行时服务（可克隆；克隆共享同一份缓存）。
#[derive(Clone)]
pub struct TeamService {
    inner: Arc<TeamServiceInner>,
}

struct TeamServiceInner {
    host: Arc<SubagentHost>,
    parent: ParentInfo,
    /// 按需创建的异步团队运行时；同一服务实例只建一次。
    runtime: Mutex<Option<Arc<TeamRuntime>>>,
}

impl TeamService {
    /// 用父会话的 host 与委派位置创建一个服务；首次需要异步工具时才创建运行时。
    pub fn new(host: Arc<SubagentHost>, parent: ParentInfo) -> Self {
        Self {
            inner: Arc::new(TeamServiceInner {
                host,
                parent,
                runtime: Mutex::new(None),
            }),
        }
    }

    /// 这个服务使用的子代理 host（测试/诊断）。
    pub fn host(&self) -> Arc<SubagentHost> {
        Arc::clone(&self.inner.host)
    }

    /// 已创建的异步团队运行时；尚未启用异步委派时为 `None`。
    pub fn runtime(&self) -> Option<Arc<TeamRuntime>> {
        self.inner
            .runtime
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// 同步委派工具：`subagent` 与 `team`。
    pub fn sync_tools(&self) -> Vec<Arc<dyn Tool>> {
        let host = &self.inner.host;
        let parent = self.inner.parent.clone();
        vec![host.tool(parent.clone()), host.team_tool(parent)]
    }

    /// 异步委派工具：`spawn_agent` / `wait_agent` / `list_agents` /
    /// `send_message` / `interrupt_agent`，外加仍保留的 `team` 批量工具。
    ///
    /// 第一次调用时用 `bus` 创建运行时；再次调用只把进度总线换成本轮的新总线，
    /// 已活着的子代理因此保留下来。锁被 poison 时恢复内层数据而不是 panic。
    pub fn async_tools(&self, bus: Option<ProgressTx>) -> Vec<Arc<dyn Tool>> {
        let mut slot = self
            .inner
            .runtime
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let runtime = match slot.as_ref() {
            Some(runtime) => {
                runtime.set_progress_bus(bus);
                Arc::clone(runtime)
            }
            None => {
                let runtime = match bus {
                    Some(bus) => TeamRuntime::with_progress_bus(
                        Arc::clone(&self.inner.host),
                        self.inner.parent.clone(),
                        bus,
                    ),
                    None => {
                        TeamRuntime::new(Arc::clone(&self.inner.host), self.inner.parent.clone())
                    }
                };
                *slot = Some(Arc::clone(&runtime));
                runtime
            }
        };
        drop(slot);
        let mut tools = runtime.tools();
        tools.push(self.inner.host.team_tool(self.inner.parent.clone()));
        tools
    }
}

impl std::fmt::Debug for TeamService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TeamService")
            .field("has_runtime", &self.runtime().is_some())
            .finish_non_exhaustive()
    }
}
