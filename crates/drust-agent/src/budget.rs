//! run 的预算上限与用量记账。
//!
//! 这里只做纯计算：上限怎么判、用量怎么累计。谁在什么时候检查预算由 runner
//! 决定；token 与金额来自 provider 回报的 usage。时间一律用毫秒。

/// 一次 run 必须遵守的上限；`None` 表示不设限。
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct BudgetLimits {
    /// 一次 run 最多做几次模型调用。
    pub max_steps: Option<u32>,
    /// run 累计 token（输入 + 输出）上限。
    pub max_tokens: Option<u64>,
    /// 挂钟时间上限，单位秒。
    pub max_wall_seconds: Option<u64>,
    /// 花费上限，单位美元。
    pub max_cost_usd: Option<f64>,
}

/// 截至目前的用量。
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct BudgetUsage {
    /// 输入（prompt）token 数。
    pub input_tokens: u64,
    /// 输出（completion）token 数。
    pub output_tokens: u64,
    /// 花费，单位美元；只有配置了 provider 价目表时才会累加。
    pub cost_usd: f64,
    /// 已执行的工具调用数。
    pub tool_calls: u32,
    /// 挂钟时间，单位毫秒。
    pub wall_ms: u64,
}

impl BudgetUsage {
    /// 计费 token 总数，输入与输出都算。
    pub fn total_tokens(&self) -> u64 {
        self.input_tokens + self.output_tokens
    }

    /// 累加一次模型回复的 token 用量。
    pub fn add_usage(&mut self, usage: &drust_llm::Usage) {
        self.input_tokens += usage.input_tokens;
        self.output_tokens += usage.output_tokens;
    }
}

/// 预算为什么让 run 停下。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BudgetStop {
    /// 触到步数上限。
    Steps,
    /// 触到 token 上限。
    Tokens,
    /// 触到挂钟时间上限。
    Wall,
    /// 触到花费上限。
    Cost,
}

impl BudgetLimits {
    /// 依次检查所有上限，返回第一个已耗尽的项。
    ///
    /// 检查顺序固定为 步数 → token → 挂钟 → 花费，所以多个上限同时触顶时
    /// 报告的是顺序更靠前的那一项，结果可复现。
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
