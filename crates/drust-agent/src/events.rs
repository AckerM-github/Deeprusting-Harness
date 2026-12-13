//! The event bus: synchronous policy hooks that can veto a tool call.
//!
//! The loop asks the bus after the approval gate has let a call through and
//! before the tool executes. A [`Verdict::Deny`] is final for that call: the
//! tool never runs, and the loop records a failed `tool.result` plus a
//! `hook.denied` event instead.

use std::sync::Arc;

use drust_core::CallId;

/// A tool call the loop is about to run.
#[derive(Debug, Clone, Copy)]
pub struct ToolCallEvent<'a> {
    /// Tool name.
    pub tool: &'a str,
    /// Call id the loop assigned to this call.
    pub call_id: &'a CallId,
    /// Raw JSON arguments, exactly as the model emitted them.
    pub arguments: &'a str,
}

/// What one handler decides about one call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// The call may run.
    Allow,
    /// The call is vetoed; the reason is shown to the model.
    Deny { reason: String },
}

/// One policy hook on the bus.
///
/// Handlers are synchronous on purpose: the loop calls them from the async
/// executor without an await point, so a veto cannot interleave with other
/// calls in the same step.
pub trait ToolCallHandler: Send + Sync {
    /// Stable name recorded in the `hook.denied` event.
    fn name(&self) -> &str;
    /// Decide one call.
    fn tool_call(&self, event: &ToolCallEvent<'_>) -> Verdict;
}

/// The first denial of a bus, with the hook that issued it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Denial {
    /// Name of the handler that vetoed the call.
    pub hook: String,
    /// Why the call was vetoed.
    pub reason: String,
}

/// An ordered list of tool-call handlers.
///
/// Handlers are asked in registration order and the first [`Verdict::Deny`]
/// wins; a bus with no handlers allows everything.
#[derive(Default)]
pub struct EventBus {
    handlers: Vec<Arc<dyn ToolCallHandler>>,
}

impl EventBus {
    /// An empty bus; every call is allowed.
    pub fn new() -> Self {
        Self::default()
    }

    /// Add one handler to the end of the list.
    pub fn with_tool_call(mut self, handler: Arc<dyn ToolCallHandler>) -> Self {
        self.add_tool_call(handler);
        self
    }

    /// Add one handler to the end of the list.
    pub fn add_tool_call(&mut self, handler: Arc<dyn ToolCallHandler>) {
        self.handlers.push(handler);
    }

    /// Number of registered handlers.
    pub fn len(&self) -> usize {
        self.handlers.len()
    }

    /// True when no handler is registered.
    pub fn is_empty(&self) -> bool {
        self.handlers.is_empty()
    }

    /// Ask the handlers in order and return the first denial, if any.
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

    /// Decide one call: the first denial becomes the verdict, otherwise allow.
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
