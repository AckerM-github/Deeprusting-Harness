//! 运行中子代理的实时进度。
//!
//! 后台子代理在自己的会话里跑，父会话在读不到子日志的情况下靠本模块观察它：
//! 每个 agent 一条 [`AgentProgress`] 广播通道，由 [`ProgressHooks`] 从子循环的
//! hook 回调喂入。进度是暂态的，本模块**不写任何会话日志**，日志里只有终态
//! `task.state`；落后的接收端丢事件并计数，因此观察不会拖慢子代理。

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use drust_agent::RunHooks;
use drust_core::CallId;
use drust_session::RunStatus;
use drust_tools::ToolOutcome;
use tokio::sync::broadcast;

/// 每个子代理为慢接收端缓冲的进度事件数。
pub const PROGRESS_CAPACITY: usize = 128;

/// `Finished` 事件的原因里保留的子代理文本长度。
const REASON_LIMIT: usize = 200;

/// 运行中子代理的一个可观测步骤。
///
/// 每个变体都带 agent 名，因为父会话可能同时观察多个子代理。事件克隆代价很低，
/// 由接收方决定怎么展示或序列化，本 crate 不规定编码。
#[derive(Debug, Clone)]
pub enum AgentProgress {
    /// 一次工具调用即将开始。
    ToolStarted {
        /// 发起调用的 agent 名。
        agent: String,
        /// 工具调用与其结果共享的 id。
        call: CallId,
        /// 工具名。
        tool: String,
    },
    /// 一次工具调用结束。
    ToolFinished {
        /// 发起调用的 agent 名。
        agent: String,
        /// 工具调用与其结果共享的 id。
        call: CallId,
        /// 工具名。
        tool: String,
        /// 工具自身报错时为 false。
        ok: bool,
    },
    /// 收到一段 assistant 文本。
    TextDelta {
        /// 产出该文本的 agent 名。
        agent: String,
        /// provider 流式给出的原始片段，未做任何加工。
        delta: String,
    },
    /// 子 run 到达终态。
    ///
    /// 正常完成的 run 恰好产生一个该事件；若运行时在最后一轮之后改写过状态
    /// （例如子代理等后续消息时被取消），可能再来一个纠正事件。
    Finished {
        /// 结束的 agent 名。
        agent: String,
        /// `completed`、`failed` 或 `cancelled` 之一。
        status: String,
        /// 最终文本；没有文本时放失败原因。
        reason: String,
    },
}

/// 单个 agent 进度通道的发送端。
pub type ProgressTx = broadcast::Sender<AgentProgress>;

/// 单个 agent 的通道与终态记录，由它的 hooks 和句柄共享。
///
/// 运行时每 spawn 一个子代理建一个；每次 [`crate::AgentHandle`] 快照克隆的是
/// 同一个 `Arc`，所以父会话可以从 `list`/`wait` 返回的句柄订阅，
/// 不必用 spawn 当时手里的那个。
#[derive(Debug)]
pub struct ProgressState {
    /// 运行时分配的 agent 名，会附加到每个事件上。
    agent: String,
    /// 广播发送端；没有接收端时发送直接忽略。
    tx: ProgressTx,
    /// 实际发布到至少一个接收端的事件数。
    emitted: AtomicU64,
    /// 与接收端共享的计数器，丢弃量只在一处累计。
    lagged: Arc<AtomicU64>,
    /// 已上报过的终态，用来避免重复事件。
    last_finished: Mutex<Option<String>>,
}

impl ProgressState {
    /// 以默认容量创建单个 agent 的进度状态。
    pub fn new(agent: impl Into<String>) -> Self {
        Self::with_capacity(agent, PROGRESS_CAPACITY)
    }

    /// 以显式缓冲大小创建单个 agent 的进度状态。
    pub fn with_capacity(agent: impl Into<String>, capacity: usize) -> Self {
        let (tx, _) = broadcast::channel(capacity.max(1));
        Self {
            agent: agent.into(),
            tx,
            emitted: AtomicU64::new(0),
            lagged: Arc::new(AtomicU64::new(0)),
            last_finished: Mutex::new(None),
        }
    }

    /// 该 agent 通道的发送端。
    pub fn tx(&self) -> ProgressTx {
        self.tx.clone()
    }

    /// 订阅一个会统计漏收事件数的接收端。
    pub fn subscribe(&self) -> ProgressReceiver {
        ProgressReceiver {
            rx: self.tx.subscribe(),
            lagged: Arc::clone(&self.lagged),
        }
    }

    /// 到目前为止因接收端落后而丢弃的事件数。
    pub fn lagged(&self) -> u64 {
        self.lagged.load(Ordering::Relaxed)
    }

    /// 本状态发布到至少一个接收端的事件数。
    ///
    /// 没有接收端的发送不算发布、不计数，所以这个数就是观察中的父会话
    /// 本可看到的事件数。
    pub fn emitted(&self) -> u64 {
        self.emitted.load(Ordering::Relaxed)
    }

    /// 本状态发出的每个事件所携带的 agent 名。
    pub fn agent(&self) -> &str {
        &self.agent
    }

    /// 发布一个事件；没有监听者时静默忽略。
    fn emit(&self, progress: AgentProgress) {
        if self.tx.send(progress).is_ok() {
            self.emitted.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// 发布终态事件并记住该终态。
    pub(crate) fn finish(&self, status: &str, reason: String) {
        {
            let mut last = self
                .last_finished
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            *last = Some(status.to_string());
        }
        self.emit(AgentProgress::Finished {
            agent: self.agent.clone(),
            status: status.to_string(),
            reason,
        });
    }

    /// 若子代理自己的 hooks 还没报过终态，就补发一个终态事件。
    ///
    /// hooks 报的是最后一轮的状态，运行时知道的是整个子 run 的状态，取消可能
    /// 改写后者；补发保证常见 completed 情况下仍只有一个终态事件。
    pub(crate) fn finish_if_changed(&self, status: &str, reason: String) {
        let reported = {
            let last = self
                .last_finished
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            last.as_deref() == Some(status)
        };
        if !reported {
            self.finish(status, reason);
        }
    }
}

/// 单个 agent 进度通道的接收端。
#[derive(Debug)]
pub struct ProgressReceiver {
    rx: broadcast::Receiver<AgentProgress>,
    /// 与发送状态共享的计数器，从句柄也能看到丢弃量。
    lagged: Arc<AtomicU64>,
}

impl ProgressReceiver {
    /// 等待下一个事件。
    ///
    /// `None` 表示子代理的通道已关闭、不会再有事件。接收端落后时丢掉的事件
    /// 只计数，绝不会反向堆积到子代理的运行里。
    pub async fn recv(&mut self) -> Option<AgentProgress> {
        loop {
            match self.rx.recv().await {
                Ok(event) => return Some(event),
                Err(broadcast::error::RecvError::Lagged(missed)) => {
                    self.lagged.fetch_add(missed, Ordering::Relaxed);
                }
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    }

    /// 不等待地取下一个已缓冲事件。
    pub fn try_recv(&mut self) -> Option<AgentProgress> {
        loop {
            match self.rx.try_recv() {
                Ok(event) => return Some(event),
                Err(broadcast::error::TryRecvError::Lagged(missed)) => {
                    self.lagged.fetch_add(missed, Ordering::Relaxed);
                }
                Err(broadcast::error::TryRecvError::Empty)
                | Err(broadcast::error::TryRecvError::Closed) => return None,
            }
        }
    }

    /// 该接收端因跟不上而丢弃的事件数。
    pub fn lagged(&self) -> u64 {
        self.lagged.load(Ordering::Relaxed)
    }
}

/// 把子循环的 hooks 回调转发进该 agent 的进度通道。
///
/// 只转发父会话能据此行动的回调：工具调用、流式文本与终态；其余留给子代理
/// 已有的接收端。它是与既有接收端并排扇出的，因此开启进度不会改变原有
/// telemetry 看到的内容。
pub struct ProgressHooks {
    state: Arc<ProgressState>,
}

impl ProgressHooks {
    /// 包装一个 agent 的进度状态。
    pub fn new(state: Arc<ProgressState>) -> Self {
        Self { state }
    }
}

impl RunHooks for ProgressHooks {
    fn text_delta(&self, delta: &str) {
        self.state.emit(AgentProgress::TextDelta {
            agent: self.state.agent.clone(),
            delta: delta.to_string(),
        });
    }

    fn tool_call_started(&self, call: &CallId, name: &str, _arguments: &str) {
        self.state.emit(AgentProgress::ToolStarted {
            agent: self.state.agent.clone(),
            call: call.clone(),
            tool: name.to_string(),
        });
    }

    fn tool_call_finished(
        &self,
        call: &CallId,
        name: &str,
        _arguments: &str,
        outcome: &ToolOutcome,
        _duration_ms: u64,
    ) {
        self.state.emit(AgentProgress::ToolFinished {
            agent: self.state.agent.clone(),
            call: call.clone(),
            tool: name.to_string(),
            ok: !outcome.is_error,
        });
    }

    fn run_finished(&self, status: RunStatus, text: &str) {
        let status = status_name(status);
        self.state.finish(status, finish_reason(status, text));
    }
}

/// run 状态的线上名称，与 `task.state` 的词汇表一致。
pub(crate) fn status_name(status: RunStatus) -> &'static str {
    match status {
        RunStatus::Running => "running",
        RunStatus::Completed => "completed",
        RunStatus::Failed => "failed",
        RunStatus::Cancelled => "cancelled",
    }
}

/// 为 [`AgentProgress::Finished`] 生成一行简短原因。
pub(crate) fn finish_reason(status: &str, text: &str) -> String {
    let reason: String = text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(REASON_LIMIT)
        .collect();
    if reason.is_empty() {
        status.to_string()
    } else {
        reason
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 向状态里塞 `count` 个文本增量事件。
    fn deltas(state: &ProgressState, count: usize) {
        for index in 0..count {
            state.emit(AgentProgress::TextDelta {
                agent: state.agent().to_string(),
                delta: format!("chunk-{index}"),
            });
        }
    }

    /// 缓冲过小时丢最旧事件并计数，且计数由 agent 共享。
    #[test]
    fn a_small_buffer_drops_and_counts_events() {
        let state = ProgressState::with_capacity("agent-1", 2);
        let mut receiver = state.subscribe();
        deltas(&state, 5);

        let mut received = 0;
        while receiver.try_recv().is_some() {
            received += 1;
        }
        assert_eq!(
            received, 2,
            "a capacity-2 channel retains its newest events"
        );
        assert!(receiver.lagged() >= 1, "dropped events are counted");
        assert_eq!(
            state.lagged(),
            receiver.lagged(),
            "one counter for the agent"
        );
    }

    /// 无接收端时的发送静默失败，之后订阅仍能收到新事件。
    #[test]
    fn sending_without_a_receiver_is_ignored() {
        let state = ProgressState::new("agent-1");
        // 此时没有接收端：每次发送都失败，而且失败被静默丢弃。
        deltas(&state, 1_000);
        assert_eq!(state.lagged(), 0);

        let mut receiver = state.subscribe();
        deltas(&state, 1);
        assert!(matches!(
            receiver.try_recv(),
            Some(AgentProgress::TextDelta { .. })
        ));
    }

    /// emitted 只统计真正送达至少一个接收端的事件。
    #[test]
    fn only_published_events_are_counted() {
        let state = ProgressState::with_capacity("agent-1", 8);
        deltas(&state, 3);
        assert_eq!(
            state.emitted(),
            0,
            "a send without a receiver is not published"
        );

        let mut receiver = state.subscribe();
        deltas(&state, 2);
        assert_eq!(state.emitted(), 2);
        while receiver.try_recv().is_some() {}
    }

    /// 同一终态只报一次，状态变化时才补发纠正事件。
    #[test]
    fn finish_is_reported_once_per_status() {
        let state = ProgressState::with_capacity("agent-1", 8);
        let mut receiver = state.subscribe();
        state.finish("completed", "done".to_string());
        state.finish_if_changed("completed", "done again".to_string());
        state.finish_if_changed("cancelled", "stopped".to_string());

        let mut statuses = Vec::new();
        while let Some(AgentProgress::Finished { status, .. }) = receiver.try_recv() {
            statuses.push(status);
        }
        assert_eq!(statuses, ["completed", "cancelled"]);
    }

    /// 没有可用文本时，终态原因回落到状态名。
    #[test]
    fn a_reason_falls_back_to_the_status() {
        assert_eq!(finish_reason("failed", "   "), "failed");
        assert_eq!(finish_reason("completed", " all done "), "all done");
    }
}
