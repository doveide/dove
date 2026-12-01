//! Cost math: a turn's usage priced at the model's rates.

use crate::types::{Model, Usage};

/// Fill `usage.cost` (USD) from `model.pricing` (USD per 1M tokens).
///
/// Cache writes bill at `pricing.cache_write` (Anthropic's 5-minute rate,
/// 1.25× input), except the 1-hour part (`usage.cache_write_1h`), which bills
/// at 2× the input rate. Any write not attributed to the 1-hour TTL is priced
/// at the flat rate, so a partial breakdown never makes writes free.
pub fn price(model: &Model, usage: &mut Usage) {
    const PER_TOKEN: f64 = 1.0 / 1_000_000.0;
    let rates = &model.pricing;
    let one_hour = usage.cache_write_1h.min(usage.cache_write);
    let five_minute = usage.cache_write - one_hour;
    let cost = &mut usage.cost;
    cost.input = rates.input * PER_TOKEN * usage.input as f64;
    cost.output = rates.output * PER_TOKEN * usage.output as f64;
    cost.cache_read = rates.cache_read * PER_TOKEN * usage.cache_read as f64;
    cost.cache_write = rates.cache_write * PER_TOKEN * five_minute as f64
        + rates.input * 2.0 * PER_TOKEN * one_hour as f64;
    cost.total = cost.input + cost.output + cost.cache_read + cost.cache_write;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Api, Compat, Pricing};

    fn model(pricing: Pricing) -> Model {
        Model {
            provider: "anthropic".into(),
            id: "claude-opus-5-5".into(),
            name: "Claude Opus 5.5".into(),
            api: Api::AnthropicMessages,
            base_url: "https://api.anthropic.com".into(),
            context_window: 1_000_000,
            max_tokens: 128_000,
            images: true,
            thinking: None,
            pricing,
            compat: Compat::default(),
            headers: Vec::new(),
        }
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-12
    }

    /// A recorded entry from the brief: 25 986 one-hour cache-write
    /// tokens on Opus 5.5 ($4/M input) bill $0.207888.
    #[test]
    fn matches_the_recorded_entry() {
        let opus = model(Pricing { input: 4.0, output: 20.0, cache_read: 0.2, cache_write: 5.0 });
        let mut usage = Usage {
            input: 4,
            output: 4,
            cache_read: 0,
            cache_write: 25_986,
            cache_write_1h: 25_986,
            ..Usage::default()
        };
        price(&opus, &mut usage);
        assert!(close(usage.cost.cache_write, 0.207888), "{}", usage.cost.cache_write);
        assert!(close(usage.cost.input, 0.000016));
        assert!(close(usage.cost.output, 0.00008));
        assert!(close(usage.cost.cache_read, 0.0));
        assert!(close(usage.cost.total, 0.207984), "{}", usage.cost.total);
    }

    #[test]
    fn five_minute_writes_and_the_residual_use_the_flat_rate() {
        let opus = model(Pricing { input: 4.0, output: 20.0, cache_read: 0.2, cache_write: 5.0 });
        let mut usage = Usage {
            input: 1_000,
            output: 500,
            cache_read: 2_000_000,
            cache_write: 3_000,
            cache_write_1h: 1_000,
            ..Usage::default()
        };
        price(&opus, &mut usage);
        // 2 000 five-minute tokens at $5/M plus 1 000 one-hour tokens at $8/M.
        assert!(close(usage.cost.cache_write, 0.010 + 0.008), "{}", usage.cost.cache_write);
        assert!(close(usage.cost.cache_read, 0.4));
        assert!(close(usage.cost.input, 0.004));
        assert!(close(usage.cost.output, 0.01));
        assert!(close(usage.cost.total, 0.004 + 0.01 + 0.4 + 0.018));

        // No TTL breakdown: every write at the flat rate.
        usage.cache_write_1h = 0;
        price(&opus, &mut usage);
        assert!(close(usage.cost.cache_write, 0.015));
    }
}
