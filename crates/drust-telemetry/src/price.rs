//! Reference model prices and cost estimation.
//!
//! [`Price`] is a price per million tokens, [`PriceTable`] maps model ids to
//! prices, and [`builtin`] returns a small reference table. The builtin values
//! are USD per million tokens and are only a starting point: callers can
//! override them (for example from CLI configuration) by building their own
//! table with [`PriceTable::insert`].

use serde::{Deserialize, Serialize};

/// Price of one million input tokens and one million output tokens, in USD.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Price {
    /// USD per one million input (prompt) tokens.
    pub input_per_million: f64,
    /// USD per one million output (completion) tokens.
    pub output_per_million: f64,
}

impl Price {
    /// Cost of a call with the given token counts, in USD.
    pub fn cost(&self, input_tokens: u64, output_tokens: u64) -> f64 {
        input_tokens as f64 / 1e6 * self.input_per_million
            + output_tokens as f64 / 1e6 * self.output_per_million
    }
}

/// A model id to [`Price`] mapping with an optional catch-all fallback.
///
/// Lookup is exact first (case-insensitive), then by longest matching prefix,
/// so a versioned id such as `deepseek-chat-2026` resolves to the
/// `deepseek-chat` entry. When nothing matches, the fallback price (if any) is
/// used; otherwise the model is unpriced.
#[derive(Debug, Clone, Default)]
pub struct PriceTable {
    entries: Vec<(String, Price)>,
    fallback: Option<Price>,
}

impl PriceTable {
    /// Build an empty table with no fallback.
    pub fn new() -> Self {
        Self::default()
    }

    /// Add or replace the price for `model`.
    ///
    /// Model ids are compared case-insensitively, so every spelling of the
    /// same model id refers to the same entry.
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

    /// Set the price used when no model matches, and return the table.
    pub fn with_fallback(mut self, price: Price) -> Self {
        self.fallback = Some(price);
        self
    }

    /// Look up the price for `model`.
    ///
    /// Tries an exact case-insensitive match, then the longest entry that is a
    /// case-insensitive prefix of `model`, then the fallback. Returns `None`
    /// when the model is unknown and no fallback is configured.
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

    /// Cost of a call in USD, or `None` when `model` is unpriced.
    ///
    /// A priced call whose token counts are both zero costs exactly `0.0`;
    /// `None` means the price itself is unknown.
    pub fn cost(&self, model: &str, input_tokens: u64, output_tokens: u64) -> Option<f64> {
        self.lookup(model)
            .map(|price| price.cost(input_tokens, output_tokens))
    }
}

/// A small reference price table, in USD per million tokens.
///
/// The values are approximate list prices for public APIs and are meant to be
/// overridable: callers that know better prices should build their own table
/// instead of relying on these. Input/output prices correspond to prompt and
/// completion tokens respectively.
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

    #[test]
    fn cost_converts_tokens_to_dollars() {
        let price = price(0.27, 1.10);
        assert_close(price.cost(1_000_000, 0), 0.27);
        assert_close(price.cost(0, 1_000_000), 1.10);
        assert_close(price.cost(250_000, 500_000), 0.0675 + 0.55);
        assert_close(price.cost(0, 0), 0.0);
    }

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
        // A fallback must not shadow an exact or prefix match.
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
