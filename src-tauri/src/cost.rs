use crate::pricing::ModelPricing;
use crate::types::UsageRecord;

/// Monetary reference sources. None represents subscription allowance or credits.
/// - Auto: prefer the log's costUSD, otherwise calculate from tokens.
/// - Calculate: estimate API-equivalent dollars from tokens.
/// - Display: only use the log's costUSD.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CostMode {
    Auto,
    Calculate,
    Display,
}

impl CostMode {
    pub fn from_str(s: &str) -> Self {
        match s {
            "calculate" => Self::Calculate,
            "display" => Self::Display,
            _ => Self::Auto,
        }
    }
}

/// Long-context rates apply to the full request, selected by total input,
/// including cache reads and writes. Output length never selects the tier.
pub fn calculate_cost_with(r: &UsageRecord, p: &ModelPricing) -> f64 {
    let prompt = r
        .input_tokens
        .saturating_add(r.cache_creation_5m)
        .saturating_add(r.cache_creation_1h)
        .saturating_add(r.cache_read_tokens);
    let p = p.at_timestamp(r.timestamp_ms).for_prompt(prompt);
    r.input_tokens as f64 * p.input()
        + r.output_tokens as f64 * p.output()
        + r.cache_creation_5m as f64 * p.cache_create()
        + r.cache_creation_1h as f64
            * p.extra
                .get("tokbar_cache_1h")
                .and_then(|v| v.as_f64())
                .unwrap_or(p.input() * 2.0)
        + r.cache_read_tokens as f64 * p.cache_read()
}

/// Resolve the effective cost for a record under a given mode.
pub fn resolve_cost(cost_usd: Option<f64>, calculated: f64, mode: CostMode) -> f64 {
    match mode {
        CostMode::Auto => cost_usd.unwrap_or(calculated),
        CostMode::Calculate => calculated,
        CostMode::Display => cost_usd.unwrap_or(0.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pricing::PricingMap;

    fn record(input: u64, read: u64, write: u64, output: u64) -> UsageRecord {
        UsageRecord {
            agent: "codex".into(),
            project: String::new(),
            session_id: String::new(),
            title: String::new(),
            timestamp_ms: 0,
            model: "gpt-6-astra".into(),
            reasoning_effort: String::new(),
            service_tier: None,
            input_tokens: input,
            output_tokens: output,
            cache_creation_5m: write,
            cache_creation_1h: 0,
            cache_read_tokens: read,
            cost_usd: None,
            dedup_key: None,
        }
    }

    #[test]
    fn official_time_rates_cover_peak_weekend_and_alias_transition() {
        let pricing = PricingMap::load(None).resolve("deepseek-v4-pro").unwrap();
        let mut r = record(1_000_000, 0, 0, 0);
        let cases = [
            ("2026-09-10T01:00:00Z", 1.32),
            ("2026-09-10T04:00:00Z", 0.66),
            ("2026-09-12T01:00:00Z", 0.66),
            ("2026-09-14T03:59:59Z", 1.32),
            ("2026-09-14T04:00:00Z", 0.15),
            ("2026-09-14T06:00:00Z", 0.3),
        ];
        for (time, expected) in cases {
            r.timestamp_ms = chrono::DateTime::parse_from_rfc3339(time)
                .unwrap()
                .timestamp_millis();
            assert!(
                (calculate_cost_with(&r, &pricing) - expected).abs() < 1e-12,
                "{time}"
            );
        }
    }

    #[test]
    fn astra_prices_whole_prompt_including_cache_and_output() {
        let map = PricingMap::load(None);
        let standard = map.resolve("gpt-6-astra").unwrap();
        let fast = map.resolve("gpt-6-astra-fast").unwrap();
        let at = record(1000, 270_000, 1000, 100);
        assert!((calculate_cost_with(&at, &standard) - 0.2975).abs() < 1e-12);
        assert!((calculate_cost_with(&at, &fast) - 0.595).abs() < 1e-12);
        let over = record(1001, 270_000, 1000, 100);
        assert!((calculate_cost_with(&over, &standard) - 0.59252).abs() < 1e-12);
        assert!((calculate_cost_with(&over, &fast) - 1.18504).abs() < 1e-12);
        let output_heavy = record(1, 0, 0, 300_000);
        assert!((calculate_cost_with(&output_heavy, &standard) - 15.00001).abs() < 1e-12);
    }

    #[test]
    fn gemini_uses_total_prompt_not_each_token_bucket() {
        let p = PricingMap::load(None).resolve("gemini-2.5-pro").unwrap();
        let r = record(100_001, 100_000, 0, 100);
        assert!((calculate_cost_with(&r, &p) - 0.2765025).abs() < 1e-12);
    }
}
