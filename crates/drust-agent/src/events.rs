//! 事件总线：同步的策略钩子，可以一票否决工具调用。
//!
//! 循环在审批放行之后、工具执行之前询问总线。一次 [`Verdict::Deny`] 对该
//! 调用是终局：工具绝不执行，循环改为写一条失败的 `tool.result` 与一条
//! `hook.denied` 事件。

//! handler 是宿主或第三方代码，可能 panic：总线把 panic 兜底成「未表态」并记
//! 一条告警，绝不让一个坏钩子把整个 turn 拖垮，也不让它静默变成放行。
use std::sync::Arc;

use drust_core::{CallId, SessionId};

/// 循环马上要执行的一次工具调用。
#[derive(Debug, Clone, Copy)]
pub struct ToolCallEvent<'a> {
    /// 工具名。
    pub tool: &'a str,
    /// 循环为这次调用分配的 call id。
    pub call_id: &'a CallId,
    /// 模型产出的原始 JSON 参数，逐字保留。
    pub arguments: &'a str,
    /// 调用发生在哪个会话；子代理的调用带子会话 id，handler 可据此区分。
    pub session: &'a SessionId,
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
    /// 单个 handler panic 时只记告警并跳过它（视为放行），后面的 handler 照常
    /// 被询问；panic 不会变成否决，也不会让调用方失败。
    pub fn veto(&self, event: &ToolCallEvent<'_>) -> Option<Denial> {
        for handler in &self.handlers {
            // handler 是第三方代码，包在 catch_unwind 里；否则一个 panic 就会
            // 穿过同步 veto 直接终止整个 turn。
            let verdict =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| handler.tool_call(event)));
            match verdict {
                Ok(Verdict::Allow) => {}
                Ok(Verdict::Deny { reason }) => {
                    return Some(Denial {
                        hook: handler.name().to_string(),
                        reason,
                    });
                }
                Err(_) => {
                    tracing::warn!(
                        hook = handler.name(),
                        tool = event.tool,
                        "a tool-call handler panicked; skipping it"
                    );
                }
            }
        }
        None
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

/// 用一个同步闭包实现 [`ToolCallHandler`] 的便捷钩子。
///
/// 宿主把策略接进总线时不必先定义一个结构体；[`PolicyHook::new`] 拿到名字与
/// 闭包，名字会原样记进 `hook.denied` 事件。
///
/// 策略是同步的：循环在调用 handler 时没有 await 点。需要异步判断的宿主应把
/// 结论提前算好（例如在装配阶段读配置），再由闭包读取。
pub struct PolicyHook {
    name: String,
    policy: Box<dyn for<'a> Fn(&ToolCallEvent<'a>) -> Verdict + Send + Sync>,
}

impl PolicyHook {
    /// 用钩子名与策略闭包构造一个 handler。
    pub fn new(
        name: impl Into<String>,
        policy: impl for<'a> Fn(&ToolCallEvent<'a>) -> Verdict + Send + Sync + 'static,
    ) -> Self {
        Self {
            name: name.into(),
            policy: Box::new(policy),
        }
    }

    /// 拒绝工具名出现在 `denied` 里的调用，其余放行。
    ///
    /// 这是给「禁掉某几个工具」这类最常见策略的现成实现，也是
    /// `hook.denied` 的示例来源。
    pub fn deny_tools(
        name: impl Into<String>,
        denied: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        let denied: Vec<String> = denied.into_iter().map(Into::into).collect();
        Self::new(name, move |event| {
            if denied.iter().any(|tool| tool == event.tool) {
                Verdict::Deny {
                    reason: format!("{} is denied by policy", event.tool),
                }
            } else {
                Verdict::Allow
            }
        })
    }
}

impl ToolCallHandler for PolicyHook {
    fn name(&self) -> &str {
        &self.name
    }

    fn tool_call(&self, event: &ToolCallEvent<'_>) -> Verdict {
        (self.policy)(event)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    /// 这些测试不关心具体会话值，共用一个进程级 id 即可。
    fn test_session() -> &'static SessionId {
        use std::sync::OnceLock;
        static SESSION: OnceLock<SessionId> = OnceLock::new();
        SESSION.get_or_init(SessionId::new)
    }

    /// handler panic 只被跳过并记为告警，绝不让 turn 失败；它之后的 handler 照常生效。
    #[test]
    fn a_panicking_handler_is_skipped_instead_of_vetoing() {
        struct Panics;

        impl ToolCallHandler for Panics {
            fn name(&self) -> &str {
                "panics"
            }

            fn tool_call(&self, _event: &ToolCallEvent<'_>) -> Verdict {
                panic!("this handler is broken");
            }
        }

        let call = CallId::new();
        let event = ToolCallEvent {
            tool: "shell",
            call_id: &call,
            session: test_session(),
            arguments: "{}",
        };

        // 只有会 panic 的 handler：视为未表态，调用照常放行。
        let only_panics = EventBus::new().with_tool_call(Arc::new(Panics));
        assert_eq!(only_panics.veto(&event), None);
        assert_eq!(only_panics.tool_call(&event), Verdict::Allow);

        // panic 之后的 handler 仍会被询问，它的否决照样生效。
        let bus = EventBus::new()
            .with_tool_call(Arc::new(Panics))
            .with_tool_call(Arc::new(Deny {
                name: "policy",
                reason: "not allowed",
            }));
        let denial = bus.veto(&event).expect("denial");
        assert_eq!(denial.hook, "policy");
        assert_eq!(denial.reason, "not allowed");
    }

    /// PolicyHook 是可直接注册的闭包式策略：命中名单就否决，其余放行。
    #[test]
    fn a_policy_hook_denies_the_tools_it_lists() {
        let bus =
            EventBus::new().with_tool_call(Arc::new(PolicyHook::deny_tools("no-shell", ["shell"])));
        let call = CallId::new();
        let denied = ToolCallEvent {
            tool: "shell",
            call_id: &call,
            arguments: "{}",
            session: test_session(),
        };
        let allowed = ToolCallEvent {
            tool: "read_file",
            call_id: &call,
            arguments: "{}",
            session: test_session(),
        };

        let denial = bus.veto(&denied).expect("denial");
        assert_eq!(denial.hook, "no-shell");
        assert!(denial.reason.contains("shell"));
        assert_eq!(bus.veto(&allowed), None);
    }

    /// handler 能读到调用所属的会话，便于区分父会话与子代理。
    #[test]
    fn handlers_see_the_session_the_call_belongs_to() {
        struct Recorder {
            seen: std::sync::Mutex<Option<String>>,
        }

        impl ToolCallHandler for Recorder {
            fn name(&self) -> &str {
                "recorder"
            }

            fn tool_call(&self, event: &ToolCallEvent<'_>) -> Verdict {
                *self.seen.lock().unwrap() = Some(event.session.as_str().to_string());
                Verdict::Allow
            }
        }

        let session = SessionId::new();
        let call = CallId::new();
        let recorder = Arc::new(Recorder {
            seen: std::sync::Mutex::new(None),
        });
        let bus = EventBus::new().with_tool_call(recorder.clone());
        let event = ToolCallEvent {
            tool: "read_file",
            call_id: &call,
            arguments: "{}",
            session: &session,
        };
        assert_eq!(bus.tool_call(&event), Verdict::Allow);
        assert_eq!(
            recorder.seen.lock().unwrap().clone().expect("seen session"),
            session.as_str()
        );
    }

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
            session: test_session(),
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
            session: test_session(),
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
            session: test_session(),
            arguments: "{\"path\":\"a.txt\"}",
        };
        assert_eq!(bus.tool_call(&event), Verdict::Allow);
        let seen = handler.seen.lock().unwrap().clone().expect("seen call");
        assert_eq!(seen.0, "read_file");
        assert_eq!(seen.1, call.as_str());
        assert_eq!(seen.2, "{\"path\":\"a.txt\"}");
    }
}
