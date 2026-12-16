//! 目标驱动：把「模型设定了 goal 后自动继续若干轮」收进 runtime 服务。
//!
//! `GoalService` 由 `runtime-goal` 插件行提供；headless 只调用 `drive`，不再内建
//! goal 循环。`goal` 工具本身仍由 agent loop 代答并写 `goal.changed` 事件（见
//! `drust-agent`），本模块只读取折叠后的目标决定是否续跑，不重写日志。
//! 关键不变量：每轮续跑都是一次真实 turn（`run.started` + `user.message`）；
//! 行被删除时 `runtime.goal` 为 `None`，headless 按约定只跑当前轮。

use std::path::PathBuf;

use drust_agent::{Agent, RunResult};
use drust_kernel::{Ctx, Plugin, ServiceKey};
use drust_session::{GoalState, RunStatus, SessionWriter};
use serde::Deserialize;
use serde_json::Value;

use crate::config::{RuntimeConfig, RuntimeError};
use crate::services::{GOAL_SERVICE, SESSION_SERVICE};
use crate::session::SessionService;
use crate::workspace::WorkspaceWatch;

/// 目标驱动插件的 id。
pub const GOAL_PLUGIN_ID: &str = "runtime-goal";

/// 类型化服务：目标驱动的自动续跑。
#[derive(Clone, Debug)]
pub struct GoalService {
    session: SessionService,
    data_dir: PathBuf,
    max_rounds: u32,
}

impl GoalService {
    /// 在 `result` 之后继续驱动当前 active goal，直到完成/失败/达到轮次上限。
    ///
    /// 每轮续跑前重新读取会话日志并折叠，目标被暂停/清除或已不存在就停止；
    /// `watch` 存在时在每轮续跑后记录工作区变化（与首轮保持同一顺序）。
    pub async fn drive(
        &self,
        agent: &dyn Agent,
        writer: &mut SessionWriter,
        mut watch: Option<&mut WorkspaceWatch>,
        mut result: RunResult,
    ) -> Result<RunResult, RuntimeError> {
        let mut rounds = 1u32;
        while rounds < self.max_rounds && result.status == RunStatus::Completed {
            let Some(goal) = self.active_goal(writer)? else {
                break;
            };
            rounds += 1;
            let prompt = continuation_prompt(&goal, rounds, self.max_rounds);
            result = agent.run(writer, &prompt).await?;
            if let Some(watch) = watch.as_deref_mut() {
                watch.record(writer)?;
            }
        }
        Ok(result)
    }

    /// 当前轮之后仍然有效的目标；没有目标或已暂停/完成时返回 `None`。
    fn active_goal(&self, writer: &SessionWriter) -> Result<Option<GoalState>, RuntimeError> {
        let loaded = self.session.read(&self.data_dir, writer.session_id())?;
        let view = self.session.fold(&loaded.header, &loaded.events);
        Ok(view.state.goal.filter(|goal| goal.status == "active"))
    }

    /// 是否允许自动续跑（rounds > 1）。
    pub fn max_rounds(&self) -> u32 {
        self.max_rounds
    }
}

/// 自动继续的提示词：带轮次与目标原文，明确这是继续而不是新任务。
fn continuation_prompt(goal: &GoalState, round: u32, max_rounds: u32) -> String {
    format!(
        "（自动继续 {round}/{max_rounds}）当前目标：{}\n继续推进这个目标；完成后用 goal 工具标记完成，若无法继续就停下并说明原因。",
        goal.objective
    )
}

/// 目标插件：在 apply 时从 kernel 取会话服务并构造 [GoalService]。
pub struct GoalPlugin {
    data_dir: PathBuf,
    max_rounds: u32,
}

impl GoalPlugin {
    /// 从运行时配置准备目标驱动的装配参数。
    pub fn build(config: &RuntimeConfig) -> Self {
        Self {
            data_dir: config.data_dir.clone(),
            max_rounds: config.goal_rounds,
        }
    }
}

impl Plugin for GoalPlugin {
    fn id(&self) -> &'static str {
        GOAL_PLUGIN_ID
    }

    fn schema(&self) -> Option<Value> {
        drust_plugin_schema::runtime_row_schema(GOAL_PLUGIN_ID)
    }

    fn provides(&self) -> &'static [ServiceKey] {
        &[GOAL_SERVICE]
    }

    fn optional_requires(&self) -> &'static [ServiceKey] {
        &[SESSION_SERVICE]
    }

    fn apply(&self, ctx: &Ctx, _config: &Value) -> drust_kernel::Result<()> {
        // 会话服务缺失时由装配层统一报 MissingService { service: "SessionService" }，
        // 这里不抢着报 UnknownRequirement，也不提供半残服务。
        let Some(session) = ctx.get::<SessionService>() else {
            return Ok(());
        };
        ctx.provide(GoalService {
            session: (*session).clone(),
            data_dir: self.data_dir.clone(),
            max_rounds: self.max_rounds,
        });
        Ok(())
    }
}

/// goal 行目前没有行配置：轮次上限来自 [RuntimeConfig::goal_rounds]。
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct GoalRowConfig {}
