//! Run budgets and usage accounting.

/// Caps a run must respect. `None` means unlimited.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct BudgetLimits {
    /// Maximum model calls in one run.
    pub max_steps: Option<u32>,
    /// Maximum tokens (input + output) over the run.
    pub max_tokens: Option<u64>,
    /// Maximum wall-clock seconds.
    pub max_wall_seconds: Option<u64>,
    /// Maximum spend, in USD.
    pub max_cost_usd: Option<f64>,
}

/// What the run has spent so far.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct BudgetUsage {
    /// Prompt tokens.
    pub input_tokens: u64,
    /// Completion tokens.
    pub output_tokens: u64,
    /// Money spent, from provider pricing if configured.
    pub cost_usd: f64,
    /// Tool calls executed.
    pub tool_calls: u32,
    /// Wall-clock milliseconds.
    pub wall_ms: u64,
}

impl BudgetUsage {
    /// Tokens billed for, both directions.
    pub fn total_tokens(&self) -> u64 {
        self.input_tokens + self.output_tokens
    }

    /// Add one model reply's usage.
    pub fn add_usage(&mut self, usage: &drust_llm::Usage) {
        self.input_tokens += usage.input_tokens;
        self.output_tokens += usage.output_tokens;
    }
}

/// Why a budget stopped the run.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BudgetStop {
    /// Step cap reached.
    Steps,
    /// Token cap reached.
    Tokens,
    /// Wall-clock cap reached.
    Wall,
    /// Spend cap reached.
    Cost,
}

impl BudgetLimits {
    /// Check every cap. Returns the first one that is exhausted.
    pub fn exhausted(&self, usage: &BudgetUsage, steps: u32) -> Option<BudgetStop> {
        if let Some(limit) = self.max_steps {
            if steps >= limit {
                return Some(BudgetStop::Steps);
            }
        }
        if let Some(limit) = self.max_tokens {
            if usage.total_tokens() >= limit {
                return Some(BudgetStop::Tokens);
            }
        }
        if let Some(limit) = self.max_wall_seconds {
            if usage.wall_ms >= limit.saturating_mul(1000) {
                return Some(BudgetStop::Wall);
            }
        }
        if let Some(limit) = self.max_cost_usd {
            if usage.cost_usd >= limit {
                return Some(BudgetStop::Cost);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unset_caps_never_stop() {
        let limits = BudgetLimits::default();
        assert!(limits.exhausted(&BudgetUsage::default(), 999).is_none());
    }

    #[test]
    fn caps_report_the_first_hit() {
        let limits = BudgetLimits {
            max_steps: Some(2),
            max_tokens: Some(100),
            ..BudgetLimits::default()
        };
        let usage = BudgetUsage {
            input_tokens: 60,
            output_tokens: 50,
            ..BudgetUsage::default()
        };
        assert_eq!(limits.exhausted(&usage, 2), Some(BudgetStop::Steps));
        assert_eq!(limits.exhausted(&usage, 1), Some(BudgetStop::Tokens));
        assert_eq!(limits.exhausted(&usage, 0), Some(BudgetStop::Tokens));
    }
}
