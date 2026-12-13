//! 参考模型价目表与成本估算。
//!
//! [`Price`] 表示每百万 token 的价格，[`PriceTable`] 把 model id 映射到价格，
//! [`builtin`] 返回一张小的参考表。内置数值是公开 API 的近似美元价（每百万
//! token），只是起点：知道更准价格的调用方（例如从 CLI 配置读取）应自建表，
//! 用 [`PriceTable::insert`] 覆盖。

use serde::{Deserialize, Serialize};

/// 每百万输入 token 与每百万输出 token 的价格，单位美元。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Price {
    /// 每百万输入（prompt）token 的美元价。
    pub input_per_million: f64,
    /// 每百万输出（completion）token 的美元价。
    pub output_per_million: f64,
}

impl Price {
    /// 按给定 token 数计算一次调用的成本，单位美元。
    pub fn cost(&self, input_tokens: u64, output_tokens: u64) -> f64 {
        input_tokens as f64 / 1e6 * self.input_per_million
            + output_tokens as f64 / 1e6 * self.output_per_million
    }
}

/// model id → [`Price`] 的映射，可带一个兜底价格。
///
/// 查找顺序：先做大小写不敏感的精确匹配，再取最长命中的前缀，因此版本化的 id
/// （如 `deepseek-chat-2026`）会落到 `deepseek-chat` 条目。都不命中时用兜底价；
/// 没有兜底价则该模型视为未定价。
#[derive(Debug, Clone, Default)]
pub struct PriceTable {
    entries: Vec<(String, Price)>,
    fallback: Option<Price>,
}

impl PriceTable {
    /// 建一张空表，不带兜底价。
    pub fn new() -> Self {
        Self::default()
    }

    /// 为 `model` 添加或替换价格。
    ///
    /// model id 按大小写不敏感比较，同一 id 的不同写法指向同一条目。
    pub fn insert(&mut self, model: impl Into<String>, price: Price) {
        let model = model.into();
        if let Some(existing) = self
            .entries
            .iter_mut()
            .find(|(name, _)| name.eq_ignore_ascii_case(&model))
        {
            existing.1 = price;
        } else {
            self.entries.push((model, price));
        }
    }

    /// 设置“无模型命中时”使用的兜底价，并返回该表（便于链式构造）。
    pub fn with_fallback(mut self, price: Price) -> Self {
        self.fallback = Some(price);
        self
    }

    /// 查询 `model` 的价格。
    ///
    /// 依次尝试大小写不敏感的精确匹配、`model` 的最长大小写不敏感前缀条目、兜底价；
    /// 模型未知且未配置兜底价时返回 `None`。
    pub fn lookup(&self, model: &str) -> Option<Price> {
        if let Some((_, price)) = self
            .entries
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(model))
        {
            return Some(*price);
        }

        let model_lower = model.to_ascii_lowercase();
        self.entries
            .iter()
            .filter(|(name, _)| model_lower.starts_with(&name.to_ascii_lowercase()))
            .max_by_key(|(name, _)| name.len())
            .map(|(_, price)| *price)
            .or(self.fallback)
    }

    /// 计算一次调用的美元成本；`model` 未定价时返回 `None`。
    ///
    /// 已定价但输入/输出 token 都为 0 的调用成本恰好是 `0.0`；`None` 表示价格本身
    /// 未知，而不是免费。
    pub fn cost(&self, model: &str, input_tokens: u64, output_tokens: u64) -> Option<f64> {
        self.lookup(model)
            .map(|price| price.cost(input_tokens, output_tokens))
    }
}

/// 一张小的参考价目表，单位：美元 / 百万 token。
///
/// 数值是公开 API 的近似标价，设计上允许被覆盖：知道更准价格的调用方应自建表，
/// 而不是依赖这些默认值。输入/输出价分别对应 prompt 与 completion token。
pub fn builtin() -> PriceTable {
    let mut table = PriceTable::new();
    table.insert(
        "deepseek-chat",
        Price {
            input_per_million: 0.27,
            output_per_million: 1.10,
        },
    );
    table.insert(
        "deepseek-reasoner",
        Price {
            input_per_million: 0.55,
            output_per_million: 2.19,
        },
    );
    table.insert(
        "gpt-4o",
        Price {
            input_per_million: 2.50,
            output_per_million: 10.00,
        },
    );
    table.insert(
        "gpt-4o-mini",
        Price {
            input_per_million: 0.15,
            output_per_million: 0.60,
        },
    );
    table
}

#[cfg(test)]
mod tests {
    //! 价目表成本计算、查找优先级与 JSON 往返的测试。
    use super::*;

    fn price(input_per_million: f64, output_per_million: f64) -> Price {
        Price {
            input_per_million,
            output_per_million,
        }
    }

    fn assert_close(actual: f64, expected: f64) {
        assert!(
            (actual - expected).abs() < 1e-9,
            "expected {expected}, got {actual}"
        );
    }

    // ---- 成本换算 ----
    #[test]
    fn cost_converts_tokens_to_dollars() {
        let price = price(0.27, 1.10);
        assert_close(price.cost(1_000_000, 0), 0.27);
        assert_close(price.cost(0, 1_000_000), 1.10);
        assert_close(price.cost(250_000, 500_000), 0.0675 + 0.55);
        assert_close(price.cost(0, 0), 0.0);
    }

    // ---- 查找优先级：精确 > 最长前缀 > 兜底 ----
    #[test]
    fn lookup_prefers_exact_match_case_insensitively() {
        let mut table = PriceTable::new();
        table.insert("deepseek-chat", price(0.27, 1.10));
        table.insert("deepseek", price(9.0, 9.0));

        assert_eq!(table.lookup("deepseek-chat"), Some(price(0.27, 1.10)));
        assert_eq!(table.lookup("DEEPSEEK-CHAT"), Some(price(0.27, 1.10)));
        assert_eq!(table.lookup("DeepSeek-Chat"), Some(price(0.27, 1.10)));
    }

    #[test]
    fn lookup_uses_longest_matching_prefix() {
        let mut table = PriceTable::new();
        table.insert("deepseek", price(9.0, 9.0));
        table.insert("deepseek-chat", price(0.27, 1.10));

        assert_eq!(table.lookup("deepseek-chat-2026"), Some(price(0.27, 1.10)));
        assert_eq!(table.lookup("DeepSeek-Reasoner"), Some(price(9.0, 9.0)));
    }

    #[test]
    fn lookup_falls_back_to_configured_fallback() {
        let mut table = PriceTable::new();
        table.insert("deepseek-chat", price(0.27, 1.10));

        assert_eq!(table.lookup("local-model"), None);
        assert_eq!(table.cost("local-model", 1_000_000, 1_000_000), None);

        let table = table.with_fallback(price(1.0, 2.0));
        assert_eq!(table.lookup("local-model"), Some(price(1.0, 2.0)));
        assert_close(
            table
                .cost("local-model", 1_000_000, 500_000)
                .expect("fallback prices the model"),
            2.0,
        );
        // 兜底价不得遮蔽精确匹配或前缀匹配。
        assert_eq!(table.lookup("deepseek-chat-2026"), Some(price(0.27, 1.10)));
    }

    #[test]
    fn builtin_has_reference_prices() {
        let table = builtin();

        assert_eq!(table.lookup("deepseek-chat"), Some(price(0.27, 1.10)));
        assert_eq!(table.lookup("deepseek-reasoner"), Some(price(0.55, 2.19)));
        assert_eq!(table.lookup("gpt-4o"), Some(price(2.50, 10.00)));
        assert_eq!(table.lookup("gpt-4o-mini"), Some(price(0.15, 0.60)));
        assert_eq!(table.lookup("gpt-4o-2024-11-20"), Some(price(2.50, 10.00)));
        assert_eq!(table.lookup("unknown-model"), None);
    }

    // ---- 写入去重与 JSON 往返 ----
    #[test]
    fn insert_replaces_case_insensitive_duplicate() {
        let mut table = PriceTable::new();
        table.insert("deepseek-chat", price(1.0, 1.0));
        table.insert("DeepSeek-Chat", price(2.0, 2.0));

        assert_eq!(table.lookup("deepseek-chat"), Some(price(2.0, 2.0)));
    }

    #[test]
    fn price_round_trips_through_json() {
        let original = price(0.27, 1.10);
        let json = serde_json::to_string(&original).expect("serialize price");
        let parsed: Price = serde_json::from_str(&json).expect("deserialize price");

        assert_eq!(parsed, original);
    }
}
