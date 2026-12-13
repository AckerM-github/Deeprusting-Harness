//! 事件总线：同步的策略钩子，可以一票否决工具调用。
//!
//! 循环在审批放行之后、工具执行之前询问总线。一次 [`Verdict::Deny`] 对该
//! 调用是终局：工具绝不执行，循环改为写一条失败的 `tool.result` 与一条
//! `hook.denied` 事件。

use std::sync::Arc;

use drust_core::CallId;

/// 循环马上要执行的一次工具调用。
#[derive(Debug, Clone, Copy)]
pub struct ToolCallEvent<'a> {
    /// 工具名。
    pub tool: &'a str,
    /// 循环为这次调用分配的 call id。
    pub call_id: &'a CallId,
    /// 模型产出的原始 JSON 参数，逐字保留。
    pub arguments: &'a str,
}

/// 一个 handler 对一次调用的决定。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// 允许执行。
    Allow,
    /// 否决这次调用；原因会展示给模型。
    Deny { reason: String },
}

/// 总线上的一个策略钩子。
///
/// handler 刻意是同步的：循环在异步执行器里调用它们、中间没有 await 点，
/// 因此同一 step 内否决不会与其他调用交错。
pub trait ToolCallHandler: Send + Sync {
    /// 记录进 `hook.denied` 事件的稳定名字。
    fn name(&self) -> &str;
    /// 对一次调用做出决定。
    fn tool_call(&self, event: &ToolCallEvent<'_>) -> Verdict;
}

/// 总线上的第一个否决，以及发出它的钩子。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Denial {
    /// 否决这次调用的 handler 名字。
    pub hook: String,
    /// 否决原因。
    pub reason: String,
}

/// 有序的工具调用 handler 列表。
///
/// 按注册顺序询问，第一个 [`Verdict::Deny`] 生效；没有任何 handler 的总线
/// 放行一切。
#[derive(Default)]
pub struct EventBus {
    handlers: Vec<Arc<dyn ToolCallHandler>>,
}

impl EventBus {
    /// 空总线：放行所有调用。
    pub fn new() -> Self {
        Self::default()
    }

    /// 在列表末尾追加一个 handler，返回自身以便链式构建。
    pub fn with_tool_call(mut self, handler: Arc<dyn ToolCallHandler>) -> Self {
        self.add_tool_call(handler);
        self
    }

    /// 在列表末尾追加一个 handler。
    pub fn add_tool_call(&mut self, handler: Arc<dyn ToolCallHandler>) {
        self.handlers.push(handler);
    }

    /// 已注册的 handler 数量。
    pub fn len(&self) -> usize {
        self.handlers.len()
    }

    /// 没有注册任何 handler 时为真。
    pub fn is_empty(&self) -> bool {
        self.handlers.is_empty()
    }

    /// 按顺序询问 handler，返回第一个否决（若有）。
    pub fn veto(&self, event: &ToolCallEvent<'_>) -> Option<Denial> {
        self.handlers
            .iter()
            .find_map(|handler| match handler.tool_call(event) {
                Verdict::Allow => None,
                Verdict::Deny { reason } => Some(Denial {
                    hook: handler.name().to_string(),
                    reason,
                }),
            })
    }

    /// 对一次调用给出最终决定：有否决就转成 `Deny`，否则 `Allow`。
    pub fn tool_call(&self, event: &ToolCallEvent<'_>) -> Verdict {
        match self.veto(event) {
            Some(denial) => Verdict::Deny {
                reason: denial.reason,
            },
            None => Verdict::Allow,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    struct Deny {
        name: &'static str,
        reason: &'static str,
    }

    impl ToolCallHandler for Deny {
        fn name(&self) -> &str {
            self.name
        }

        fn tool_call(&self, _event: &ToolCallEvent<'_>) -> Verdict {
            Verdict::Deny {
                reason: self.reason.to_string(),
            }
        }
    }

    struct CountAllow {
        calls: AtomicUsize,
    }

    impl ToolCallHandler for CountAllow {
        fn name(&self) -> &str {
            "allow"
        }

        fn tool_call(&self, _event: &ToolCallEvent<'_>) -> Verdict {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Verdict::Allow
        }
    }

    /// 空总线放行一切，`veto` 返回 `None`。
    #[test]
    fn an_empty_bus_allows_everything() {
        let bus = EventBus::new();
        let call = CallId::new();
        let event = ToolCallEvent {
            tool: "shell",
            call_id: &call,
            arguments: "{}",
        };
        assert!(bus.is_empty());
        assert_eq!(bus.tool_call(&event), Verdict::Allow);
        assert_eq!(bus.veto(&event), None);
    }

    /// 第一个否决生效，后面的 handler 根本不会被询问。
    #[test]
    fn the_first_denial_wins_and_later_handlers_are_not_asked() {
        let call = CallId::new();
        let event = ToolCallEvent {
            tool: "shell",
            call_id: &call,
            arguments: "{\"command\":\"rm -rf /\"}",
        };
        let later = Arc::new(CountAllow {
            calls: AtomicUsize::new(0),
        });
        let bus = EventBus::new()
            .with_tool_call(Arc::new(Deny {
                name: "policy",
                reason: "rm -rf is not allowed",
            }))
            .with_tool_call(later.clone());

        let denial = bus.veto(&event).expect("denial");
        assert_eq!(denial.hook, "policy");
        assert_eq!(denial.reason, "rm -rf is not allowed");
        assert_eq!(
            bus.tool_call(&event),
            Verdict::Deny {
                reason: "rm -rf is not allowed".to_string(),
            }
        );
        assert_eq!(later.calls.load(Ordering::SeqCst), 0);
    }

    /// handler 能拿到这次调用的工具名、call id 与原始参数。
    #[test]
    fn handlers_see_the_call_they_are_asked_about() {
        struct Seen {
            seen: Mutex<Option<(String, String, String)>>,
        }

        impl ToolCallHandler for Seen {
            fn name(&self) -> &str {
                "seen"
            }

            fn tool_call(&self, event: &ToolCallEvent<'_>) -> Verdict {
                *self.seen.lock().unwrap() = Some((
                    event.tool.to_string(),
                    event.call_id.as_str().to_string(),
                    event.arguments.to_string(),
                ));
                Verdict::Allow
            }
        }

        use std::sync::Mutex;

        let call = CallId::new();
        let handler = Arc::new(Seen {
            seen: Mutex::new(None),
        });
        let bus = EventBus::new().with_tool_call(handler.clone());
        let event = ToolCallEvent {
            tool: "read_file",
            call_id: &call,
            arguments: "{\"path\":\"a.txt\"}",
        };
        assert_eq!(bus.tool_call(&event), Verdict::Allow);
        let seen = handler.seen.lock().unwrap().clone().expect("seen call");
        assert_eq!(seen.0, "read_file");
        assert_eq!(seen.1, call.as_str());
        assert_eq!(seen.2, "{\"path\":\"a.txt\"}");
    }
}
