use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

use chrono::{Datelike, Timelike};
use serde::Deserialize;

/// Embedded LiteLLM token-pricing snapshot, including future vendors,
/// same data source as ccusage: BerriAI/litellm model_prices_and_context_window.json
const EMBEDDED_PRICING: &str = include_str!("../data/pricing-snapshot.json");

/// Pricing sources tried in order. GitHub raw first; the jsDelivr mirror
/// is the fallback for networks where raw.githubusercontent.com is blocked
/// (e.g. mainland China), so a manual refresh can still succeed there.
const LITELLM_URLS: &[&str] = &[
    "https://raw.githubusercontent.com/BerriAI/litellm/main/model_prices_and_context_window.json",
    "https://cdn.jsdelivr.net/gh/BerriAI/litellm@main/model_prices_and_context_window.json",
];

/// Threshold for tiered (long-context) pricing, same as ccusage.
pub const TIER_THRESHOLD: u64 = 200_000;

/// Fast/priority service-tier cost multipliers, from ccusage
/// used only when the price table lacks explicit priority rates.
const FAST_EXACT: &[(&str, f64)] = &[
    // Legacy fallback only; explicit API priority prices take precedence.
    // boundary matching below extends this to the -sol/-luna/-terra suffixes.
    ("gpt-5.6", 2.0),
    ("gpt-5.5", 2.5),
    ("gpt-5.4", 2.0),
    ("gpt-5.3-codex", 2.0),
];
const FAST_PREFIX: &[(&str, f64)] = &[
    ("claude-opus-4-6", 6.0),
    ("claude-opus-4-7", 6.0),
    ("claude-opus-4-8", 2.0),
];

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ModelPricing {
    #[serde(default)]
    pub input_cost_per_token: Option<f64>,
    /// Preserve future LiteLLM tier/threshold fields without a model allowlist.
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
    #[serde(skip)]
    priority: bool,
    #[serde(default)]
    pub output_cost_per_token: Option<f64>,
    #[serde(default)]
    pub cache_creation_input_token_cost: Option<f64>,
    #[serde(default)]
    pub cache_read_input_token_cost: Option<f64>,
    #[serde(default)]
    pub input_cost_per_token_above_200k_tokens: Option<f64>,
    #[serde(default)]
    pub output_cost_per_token_above_200k_tokens: Option<f64>,
    #[serde(default)]
    pub cache_creation_input_token_cost_above_200k_tokens: Option<f64>,
    #[serde(default)]
    pub cache_read_input_token_cost_above_200k_tokens: Option<f64>,
}

impl ModelPricing {
    pub fn input(&self) -> f64 {
        self.input_cost_per_token.unwrap_or(0.0)
    }
    pub fn output(&self) -> f64 {
        self.output_cost_per_token.unwrap_or(0.0)
    }
    /// ccusage default: cache creation = 1.25x input when not specified.
    pub fn cache_create(&self) -> f64 {
        self.cache_creation_input_token_cost
            .unwrap_or_else(|| self.input() * 1.25)
    }
    /// ccusage default: cache read = 0.1x input when not specified.
    pub fn cache_read(&self) -> f64 {
        self.cache_read_input_token_cost
            .unwrap_or_else(|| self.input() * 0.1)
    }

    /// Scale every rate by a fast-tier multiplier (equivalent to
    /// ccusage's `total * fast_multiplier`).
    fn scaled(mut self, mult: f64) -> Self {
        for rate in [
            &mut self.input_cost_per_token,
            &mut self.output_cost_per_token,
            &mut self.cache_creation_input_token_cost,
            &mut self.cache_read_input_token_cost,
            &mut self.input_cost_per_token_above_200k_tokens,
            &mut self.output_cost_per_token_above_200k_tokens,
            &mut self.cache_creation_input_token_cost_above_200k_tokens,
            &mut self.cache_read_input_token_cost_above_200k_tokens,
        ] {
            if let Some(v) = rate.as_mut() {
                *v *= mult;
            }
        }
        for (key, value) in &mut self.extra {
            if key.contains("cost") && !key.ends_with("_priority") {
                if let Some(rate) = value.as_f64() {
                    *value = serde_json::json!(rate * mult);
                }
            }
        }
        self
    }

    /// Time-bounded official corrections for upstream lag and peak/off-peak rates.
    pub fn at_timestamp(&self, timestamp_ms: i64) -> Self {
        let mut p = self.clone();
        if let Some(periods) = self
            .extra
            .get("tokbar_rate_periods")
            .and_then(|v| v.as_array())
        {
            for period in periods {
                let from = period["from_ms"].as_i64().unwrap_or(i64::MAX);
                let until = period["until_ms"].as_i64().unwrap_or(i64::MAX);
                if timestamp_ms >= from && timestamp_ms < until {
                    if let Ok(mut correction) =
                        serde_json::from_value::<ModelPricing>(period.clone())
                    {
                        correction.priority = self.priority;
                        p = correction;
                    }
                }
            }
        }
        if let Some(time) = chrono::DateTime::from_timestamp_millis(timestamp_ms) {
            if let (Some(mult), Some(hours)) = (
                p.extra
                    .get("tokbar_off_peak_multiplier")
                    .and_then(|v| v.as_f64()),
                p.extra
                    .get("tokbar_peak_utc_hours")
                    .and_then(|v| v.as_array()),
            ) {
                let peak = time.weekday().num_days_from_monday() < 5
                    && hours.iter().any(|v| v.as_u64() == Some(time.hour() as u64));
                if !peak {
                    p = p.scaled(mult);
                }
            }
        }
        p
    }

    /// Select rates using the entire prompt (including both cache buckets).
    /// Thresholds are data, not model-specific code; all tokens use the selected rate.
    pub fn for_prompt(&self, prompt_tokens: u64) -> Self {
        let mut selected = self.clone();
        let fields = [
            "input_cost_per_token",
            "output_cost_per_token",
            "cache_creation_input_token_cost",
            "cache_read_input_token_cost",
            "cache_creation_input_token_cost_above_1hr",
        ];
        let bases = [
            self.input(),
            self.output(),
            self.cache_create(),
            self.cache_read(),
            self.extra
                .get("cache_creation_input_token_cost_above_1hr")
                .and_then(|v| v.as_f64())
                .unwrap_or(self.input() * 2.0),
        ];
        let old = [
            self.input_cost_per_token_above_200k_tokens,
            self.output_cost_per_token_above_200k_tokens,
            self.cache_creation_input_token_cost_above_200k_tokens,
            self.cache_read_input_token_cost_above_200k_tokens,
            None,
        ];
        let mut values = bases;
        for (i, field) in fields.iter().enumerate() {
            let select = |tier: &str, fallback: f64| {
                let mut value = fallback;
                let mut threshold = 0;
                if tier.is_empty() && prompt_tokens > TIER_THRESHOLD {
                    if let Some(rate) = old[i] {
                        value = rate;
                        threshold = TIER_THRESHOLD;
                    }
                }
                for (key, v) in &self.extra {
                    let Some(rest) = key.strip_prefix(&format!("{field}_above_")) else {
                        continue;
                    };
                    let Some(number) = rest.strip_suffix(&format!("_tokens{tier}")) else {
                        continue;
                    };
                    let parsed = number
                        .strip_suffix('k')
                        .and_then(|n| n.parse::<u64>().ok())
                        .and_then(|n| n.checked_mul(1000))
                        .or_else(|| number.parse().ok());
                    if let (Some(n), Some(rate)) = (parsed, v.as_f64()) {
                        if prompt_tokens > n && n >= threshold {
                            threshold = n;
                            value = rate;
                        }
                    }
                }
                value
            };
            // Missing cache rates retain the existing cache/input ratio at the
            // selected input tier, instead of accidentally using standard input.
            let cache_fallback = if i >= 2 && bases[0] > 0.0 {
                bases[i] * values[0] / bases[0]
            } else {
                bases[i]
            };
            if self.priority {
                let priority_base = self
                    .extra
                    .get(&format!("{field}_priority"))
                    .and_then(|v| v.as_f64());
                let fallback = if let Some(priority_base) = priority_base {
                    if bases[i] > 0.0 {
                        select("", bases[i]) * priority_base / bases[i]
                    } else {
                        priority_base
                    }
                } else {
                    cache_fallback
                };
                values[i] = select("_priority", fallback);
            } else {
                values[i] = select("", cache_fallback);
            }
        }
        selected.input_cost_per_token = Some(values[0]);
        selected.output_cost_per_token = Some(values[1]);
        selected.cache_creation_input_token_cost = Some(values[2]);
        selected.cache_read_input_token_cost = Some(values[3]);
        selected
            .extra
            .insert("tokbar_cache_1h".into(), serde_json::json!(values[4]));
        selected
    }
}

fn fast_multiplier_for(base_model: &str) -> f64 {
    let normalized = normalize_model(base_model);
    if let Some((_, m)) = FAST_EXACT
        .iter()
        .find(|(k, _)| *k == base_model || normalize_model(k) == normalized)
    {
        return *m;
    }
    if let Some((_, m)) = FAST_PREFIX
        .iter()
        .find(|(k, _)| normalized.starts_with(&normalize_model(k)))
    {
        return *m;
    }
    // Boundary-aware match so a more specific model inherits its base's
    // multiplier: "gpt-5.6-sol"/"gpt-5.4-codex" contain the base key at a
    // boundary. Direction is one-way (model contains key) so a generic
    // "gpt-5" never absorbs a more specific "gpt-5.4" rate. Longest wins.
    FAST_EXACT
        .iter()
        .filter(|(k, _)| contains_at_boundary(&normalized, &normalize_model(k)))
        .max_by_key(|(k, _)| normalize_model(k).len())
        .map(|(_, m)| *m)
        .unwrap_or(1.0)
}

pub struct PricingMap {
    entries: HashMap<String, ModelPricing>,
}

/// Builds a builtin entry from per-token rates; `None` cache rates fall
/// back to the ccusage defaults (write 1.25x input, read 0.1x input).
const fn rates(
    input: f64,
    output: f64,
    cache_create: Option<f64>,
    cache_read: Option<f64>,
) -> ModelPricing {
    ModelPricing {
        extra: BTreeMap::new(),
        priority: false,
        input_cost_per_token: Some(input),
        output_cost_per_token: Some(output),
        cache_creation_input_token_cost: cache_create,
        cache_read_input_token_cost: cache_read,
        input_cost_per_token_above_200k_tokens: None,
        output_cost_per_token_above_200k_tokens: None,
        cache_creation_input_token_cost_above_200k_tokens: None,
        cache_read_input_token_cost_above_200k_tokens: None,
    }
}

/// Built-in prices for models newer than the LiteLLM database, at official
/// vendor list prices. Used only when neither the snapshot nor the online
/// refresh has the model, so LiteLLM wins once it catches up.
///
/// The third-party names below are what Claude Code logs when a provider
/// switcher (cc-switch etc.) points ANTHROPIC_BASE_URL at Kimi / DeepSeek /
/// GLM / MiniMax / StepFun / LongCat — the JSONL `message.model` carries
/// the real model name, so pricing them here is all that's needed.
const BUILTIN_PRICING: &[(&str, ModelPricing)] = &[
    // Gemini API Standard, including thinking in output. Cache hits are 5%
    // of input for these models. https://aistudio.google.com/docs/pricing
    ("gemini-4-neon", rates(3e-6, 15e-6, None, Some(0.15e-6))),
    ("gemini-4-carbon", rates(4e-6, 20e-6, None, Some(0.2e-6))),
    ("gemini-4-hydrogen", rates(1.5e-6, 7.5e-6, None, Some(0.075e-6))),
    ("gemini-4-argon", rates(4e-6, 20e-6, None, Some(0.2e-6))),
    // Official Anthropic pricing. cache write = 1.25x input, cache read = 0.1x
    // input, matching the LiteLLM snapshot's Opus/Sonnet entries.
    (
        "claude-fable-5",
        rates(1e-5, 5e-5, Some(1.25e-5), Some(1e-6)),
    ),
    // Opus 5 lists at Opus 4.8 rates ($5 / $25 per 1M).
    (
        "claude-opus-5",
        rates(5e-6, 2.5e-5, Some(6.25e-6), Some(5e-7)),
    ),
    // Sonnet 5 standard pricing ($2 / $10 per 1M).
    (
        "claude-sonnet-5",
        rates(2e-6, 1e-5, Some(2.5e-6), Some(2e-7)),
    ),
    // Kimi for-coding plan = k2.6 rates, ccusage parity.
    // https://platform.kimi.ai/docs/pricing/chat-k26
    (
        "kimi-for-coding",
        rates(9.5e-7, 4e-6, Some(1.1875e-6), Some(1.6e-7)),
    ),
    (
        "kimi-k2.6",
        rates(9.5e-7, 4e-6, Some(1.1875e-6), Some(1.6e-7)),
    ),
    // Z.ai GLM-5.1 list price ($1.40 / $4.40 per 1M).
    ("glm-5.1", rates(1.4e-6, 4.4e-6, None, None)),
    // DeepSeek V4 (api-docs.deepseek.com/quick_start/pricing); cache
    // writes carry no surcharge, so write = input rate.
    (
        "deepseek-v4-pro",
        rates(4.35e-7, 8.7e-7, Some(4.35e-7), Some(3.625e-9)),
    ),
    (
        "deepseek-v4-flash",
        rates(1.4e-7, 2.8e-7, Some(1.4e-7), Some(2.8e-9)),
    ),
    // MiniMax M2.7 list price ($0.30 / $1.20, cache read $0.059 per 1M).
    ("MiniMax-M2.7", rates(3e-7, 1.2e-6, None, Some(5.9e-8))),
    // StepFun Step-3.5-Flash ($0.10 / $0.30, cache read $0.02 per 1M);
    // also matches dated variants like step-3.5-flash-2603.
    ("step-3.5-flash", rates(1e-7, 3e-7, None, Some(2e-8))),
    // Meituan LongCat hosted list price ($0.20 / $0.80 per 1M).
    ("LongCat-Flash-Chat", rates(2e-7, 8e-7, None, None)),
];

impl PricingMap {
    /// Load embedded snapshot, then overlay a cached online refresh if present.
    pub fn load(cache_dir: Option<PathBuf>) -> Self {
        let mut entries: HashMap<String, ModelPricing> =
            parse_litellm(EMBEDDED_PRICING).unwrap_or_default();
        if let Some(dir) = cache_dir {
            let cache_file = dir.join("litellm-pricing.json");
            let baseline = serde_json::from_str::<serde_json::Value>(EMBEDDED_PRICING)
                .ok()
                .and_then(|v| v["_tokbar_snapshot_timestamp"].as_u64())
                .unwrap_or(0);
            let cache_is_newer = std::fs::metadata(&cache_file)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .is_some_and(|t| t.as_secs() >= baseline);
            if let Ok(text) = std::fs::read_to_string(&cache_file).and_then(|text| {
                if cache_is_newer {
                    Ok(text)
                } else {
                    Err(std::io::ErrorKind::InvalidData.into())
                }
            }) {
                if let Ok(map) = parse_litellm(&text) {
                    entries.extend(map);
                }
            }
        }
        for (model, pricing) in BUILTIN_PRICING {
            entries
                .entry((*model).to_string())
                .or_insert_with(|| pricing.clone());
        }
        // 新装或离线时也能在同一会话内切换标准、Fast 和 Ultrafast。
        // https://developers.openai.com/api/docs/pricing
        for (model, input) in [
            ("gpt-6.2-astra", 8e-6),
            ("gpt-6.2-sol", 2e-6),
            ("gpt-6.3-astra", 8e-6),
        ] {
            entries.entry(model.into()).or_insert_with(|| {
                let mut p = rates(input, input * 5., Some(input * 1.25), Some(input * 0.05));
                for (key, factor) in [
                    ("input_cost_per_token_priority", 2.),
                    ("output_cost_per_token_priority", 10.),
                    ("input_cost_per_token_above_272k_tokens", 2.),
                    ("output_cost_per_token_above_272k_tokens", 7.5),
                ] {
                    p.extra.insert(key.into(), serde_json::json!(input * factor));
                }
                p
            });
        }
        let corrections: serde_json::Value =
            serde_json::from_str(include_str!("../data/pricing-corrections.json"))
                .expect("valid bundled official corrections");
        if let Some(corrections) = corrections.as_object() {
            for (model, periods) in corrections {
                if !periods.is_array() {
                    continue;
                }
                let entry = entries.entry(model.clone()).or_insert_with(|| {
                    serde_json::from_value(periods[0].clone()).expect("valid correction rates")
                });
                entry
                    .extra
                    .insert("tokbar_rate_periods".into(), periods.clone());
            }
        }
        // Auto-review uses Luna for API-equivalent estimates. Resolve after the
        // cache overlay so daily updates propagate, while explicit rates win.
        // https://github.com/openai/codex/blob/main/codex-rs/model-provider/src/provider.rs
        if !entries.contains_key("codex-auto-review") {
            if let Some(luna) = entries.get("gpt-5.6-luna").cloned() {
                entries.insert("codex-auto-review".into(), luna);
            }
        }
        Self { entries }
    }

    /// Fetch latest LiteLLM pricing and write it to the cache dir.
    /// Returns the number of models on success.
    pub fn refresh_online(cache_dir: &PathBuf) -> Result<usize, String> {
        let mut last_err = String::from("no pricing source configured");
        let body = LITELLM_URLS
            .iter()
            .find_map(|url| {
                match ureq::get(url)
                    .timeout(std::time::Duration::from_secs(15))
                    .call()
                    .map_err(|e| e.to_string())
                    .and_then(|resp| resp.into_string().map_err(|e| e.to_string()))
                {
                    Ok(body) => Some(body),
                    Err(e) => {
                        last_err = format!("{url}: {e}");
                        None
                    }
                }
            })
            .ok_or(last_err)?;
        std::fs::create_dir_all(cache_dir).map_err(|e| e.to_string())?;
        let subset: serde_json::Map<String, serde_json::Value> =
            serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(&body)
                .map_err(|e| e.to_string())?
                .into_iter()
                .filter(|(_, v)| valid_price(v))
                .collect();
        let count = subset.len();
        if count == 0 {
            return Err("Price download contains no valid token prices".into());
        }
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|e| e.to_string())?
            .as_nanos();
        let temporary = cache_dir.join(format!(
            "litellm-pricing-{}-{nonce}.tmp",
            std::process::id()
        ));
        std::fs::write(
            &temporary,
            serde_json::to_string(&subset).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
        std::fs::rename(temporary, cache_dir.join("litellm-pricing.json"))
            .map_err(|e| e.to_string())?;
        Ok(count)
    }

    /// Resolve effective pricing for a model. A "-fast" suffix (set by the
    /// adapters for fast/priority service-tier usage) resolves to the base
    /// model's rates scaled by the fast multiplier.
    pub fn resolve(&self, model: &str) -> Option<ModelPricing> {
        if let Some(base) = model.strip_suffix("-fast") {
            return self.find(base).and_then(|p| {
                if p.extra
                    .get("input_cost_per_token_priority")
                    .and_then(|v| v.as_f64())
                    .is_some()
                    && p.extra
                        .get("output_cost_per_token_priority")
                        .and_then(|v| v.as_f64())
                        .is_some()
                {
                    let mut p = p.clone();
                    p.priority = true;
                    Some(p)
                } else {
                    let multiplier = fast_multiplier_for(base);
                    (multiplier != 1.0).then(|| p.clone().scaled(multiplier))
                }
            });
        }
        self.find(model).cloned()
    }

    /// Exact provider prices first, then provider aliases, normalized names,
    /// and dated snapshots. Never infer the price of a new named variant.
    pub fn find(&self, model: &str) -> Option<&ModelPricing> {
        if model.is_empty() || model == "<synthetic>" {
            return None;
        }
        if let Some(p) = self.entries.get(model) {
            return Some(p);
        }
        let normalized = normalize_model(model);
        if let Some(p) = self.entries.get(&normalized) {
            return Some(p);
        }
        if let Some((_, bare)) = model.rsplit_once('/') {
            if let Some(p) = self.find(bare) {
                return Some(p);
            }
        }
        // Antigravity's thinking level changes token consumption, not the
        // price per token. Exact names (including any provider rate) win.
        if model.starts_with("gemini-") {
            let base = match model.rsplit_once('-') {
                Some((base, "low" | "medium" | "high" | "xhigh")) => base,
                _ => model,
            };
            if let Some(p) = self.entries.get(base) {
                return Some(p);
            }
            if base == "gemini-3.1-pro" {
                return self.entries.get("gemini-3.1-pro-preview");
            }
        }
        let mut matches: Vec<_> = self
            .entries
            .iter()
            .filter(|(key, _)| {
                let key = normalize_model(key);
                if key == normalized {
                    return true;
                }
                normalized.strip_prefix(&(key + "-")).is_some_and(|suffix| {
                    // Only date snapshots inherit a price. New named variants must have their own entry.
                    (suffix.len() == 4 || suffix.len() == 8 || suffix.len() == 10)
                        && suffix.chars().all(|c| c.is_ascii_digit() || c == '-')
                })
            })
            .collect();
        matches.sort_by(|(a, _), (b, _)| b.len().cmp(&a.len()).then(a.cmp(b)));
        matches.first().map(|(_, p)| *p)
    }
}

fn valid_price(v: &serde_json::Value) -> bool {
    let Some(obj) = v.as_object() else {
        return false;
    };
    ["input_cost_per_token", "output_cost_per_token"]
        .iter()
        .all(|k| {
            obj.get(*k)
                .and_then(|v| v.as_f64())
                .is_some_and(|n| n.is_finite() && n >= 0.0)
        })
        && obj
            .iter()
            .filter(|(k, _)| k.contains("cost_per_token") || k.starts_with("cache_"))
            .filter(|(_, v)| v.is_number())
            .all(|(_, v)| v.as_f64().is_some_and(|n| n.is_finite() && n >= 0.0))
}

fn parse_litellm(text: &str) -> Result<HashMap<String, ModelPricing>, serde_json::Error> {
    let raw: serde_json::Map<String, serde_json::Value> = serde_json::from_str(text)?;
    let mut out = HashMap::new();
    for (k, v) in raw {
        if !valid_price(&v) {
            continue;
        }
        if let Ok(p) = serde_json::from_value::<ModelPricing>(v) {
            if p.input_cost_per_token.is_some() || p.output_cost_per_token.is_some() {
                out.insert(k, p);
            }
        }
    }
    Ok(out)
}

fn normalize_model(model: &str) -> String {
    model.replace(['.', '@'], "-")
}

/// Substring match where both ends land on non-alphanumeric boundaries,
/// protecting YYYYMMDD date suffixes from being split (ccusage behavior).
fn contains_at_boundary(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() || needle.len() > haystack.len() {
        return false;
    }
    let hay = haystack.as_bytes();
    let mut start = 0usize;
    while let Some(pos) = haystack[start..].find(needle) {
        let idx = start + pos;
        let left_ok = idx == 0 || !hay[idx - 1].is_ascii_alphanumeric();
        let end = idx + needle.len();
        let right_ok = end == hay.len() || !hay[end].is_ascii_alphanumeric();
        if left_ok && right_ok {
            return true;
        }
        start = idx + 1;
        if start >= haystack.len() {
            break;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn antigravity_effort_aliases_and_flash_rate_transition() {
        let map = PricingMap::load(None);
        let cutoff = chrono::DateTime::parse_from_rfc3339("2027-01-01T00:00:00Z")
            .unwrap()
            .timestamp_millis();
        for name in [
            "antigravity/gemini-3.6-flash-high",
            "gemini-3.7-flash-medium",
            "gemini-3.8-flash-high",
        ] {
            let p = map.resolve(name).unwrap();
            let before = p.at_timestamp(cutoff - 1);
            let after = p.at_timestamp(cutoff);
            assert_eq!(
                (before.input(), before.cache_read(), before.output()),
                (0.75e-6, 0.075e-6, 3.75e-6)
            );
            assert_eq!(
                (after.input(), after.cache_read(), after.output()),
                (1.5e-6, 0.15e-6, 7.5e-6)
            );
        }
        let pro = map.resolve("gemini-3.1-pro-low").unwrap();
        assert_eq!(pro.for_prompt(200_000).input(), 2e-6);
        assert_eq!(pro.for_prompt(200_001).input(), 4e-6);
        let neon = map.resolve("gemini-4-neon-xhigh").unwrap();
        assert_eq!(
            (neon.input(), neon.cache_read(), neon.output()),
            (3e-6, 0.15e-6, 15e-6)
        );
        assert!(map.resolve("gemini-3.8-flash-unknown").is_none());
        assert!(map.resolve("gemini-4-unreleased-high").is_none());
    }

    #[test]
    fn codex_ultrafast_uses_request_time_and_full_context() {
        let pricing = PricingMap::load(None);
        // 2027-03-01 00:00 PST，小于此时刻的历史调用仍享受推广价。
        let cutoff = 1_803_888_000_000;
        for (model, standard) in [("gpt-6.2-astra", 8e-6), ("gpt-6.2-sol", 2e-6)] {
            let ultra = pricing.resolve(&format!("{model}-ultrafast")).unwrap();
            let promo = ultra.at_timestamp(cutoff - 1).for_prompt(272_000);
            let long = ultra.at_timestamp(cutoff - 1).for_prompt(272_001);
            let regular = ultra.at_timestamp(cutoff).for_prompt(272_000);
            assert!((promo.input() - standard * 3.).abs() < 1e-12);
            assert!((long.cache_read() - promo.cache_read() * 2.).abs() < 1e-12);
            assert!((long.cache_create() - promo.cache_create() * 2.).abs() < 1e-12);
            assert!((long.output() - promo.output() * 1.5).abs() < 1e-12);
            assert!((regular.input() - standard * 6.).abs() < 1e-12);
        }
        assert!(pricing.resolve("gpt-6.3-astra-ultrafast").is_none());
    }

    #[test]
    fn auto_review_inherits_luna_standard_fast_and_long_context() {
        let map = PricingMap::load(None);
        for suffix in ["", "-fast"] {
            for prompt in [0, 272_001] {
                let review = map.resolve(&format!("codex-auto-review{suffix}")).unwrap().for_prompt(prompt);
                let luna = map.resolve(&format!("gpt-5.6-luna{suffix}")).unwrap().for_prompt(prompt);
                assert_eq!(review.input_cost_per_token, luna.input_cost_per_token);
                assert_eq!(review.output_cost_per_token, luna.output_cost_per_token);
                assert_eq!(review.cache_read_input_token_cost, luna.cache_read_input_token_cost);
                assert_eq!(review.cache_creation_input_token_cost, luna.cache_creation_input_token_cost);
                assert_eq!(review.extra, luna.extra);
            }
        }
    }

    #[test]
    fn old_cache_cannot_override_new_snapshot_but_new_vendors_can_refresh() {
        let dir = std::env::temp_dir().join(format!("tokbar-price-cache-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("litellm-pricing.json");
        std::fs::write(
            &file,
            r#"{"gpt-5.6-sol":{"input_cost_per_token":0.000005,"output_cost_per_token":0.00003}}"#,
        )
        .unwrap();
        std::fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(std::time::UNIX_EPOCH))
            .unwrap();
        assert_eq!(
            PricingMap::load(Some(dir.clone()))
                .resolve("gpt-5.6-sol")
                .unwrap()
                .input(),
            4e-6
        );
        std::fs::write(&file, r#"{"new-vendor-model":{"input_cost_per_token":0.000007,"output_cost_per_token":0.00001}}"#).unwrap();
        assert_eq!(
            PricingMap::load(Some(dir.clone()))
                .resolve("new-vendor-model")
                .unwrap()
                .input(),
            7e-6
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn one_hour_cache_uses_published_long_context_rate() {
        let p: ModelPricing = serde_json::from_str(
            r#"{
            "input_cost_per_token":1,"output_cost_per_token":2,
            "cache_creation_input_token_cost_above_1hr":3,
            "cache_creation_input_token_cost_above_1hr_above_200k_tokens":7
        }"#,
        )
        .unwrap();
        assert_eq!(
            p.for_prompt(200_000).extra["tokbar_cache_1h"].as_f64(),
            Some(3.0)
        );
        assert_eq!(
            p.for_prompt(200_001).extra["tokbar_cache_1h"].as_f64(),
            Some(7.0)
        );
    }

    #[test]
    fn unknown_variants_do_not_inherit_unrelated_prices() {
        let map = PricingMap::load(None);
        assert!(map.resolve("gpt-6-astra-unreleased").is_none());
        assert!(map.resolve("gpt-99-new").is_none());
        assert!(map.resolve("claude-sonnet").is_none());
        assert!(map.resolve("gpt-6-astra-2026-09-01").is_some());
        let map = PricingMap {
            entries: HashMap::from([("new-model".into(), rates(1.0, 2.0, None, None))]),
        };
        assert!(map.resolve("new-model-fast").is_none());
    }

    #[test]
    fn future_vendor_priority_and_threshold_are_data_driven() {
        let entries = parse_litellm(
            r#"{"future-vendor-model":{
            "input_cost_per_token":1,"output_cost_per_token":3,
            "input_cost_per_token_priority":2,"output_cost_per_token_priority":9,
            "cache_read_input_token_cost_priority":0.2,
            "input_cost_per_token_above_350k_tokens_priority":4,
            "output_cost_per_token_above_350k_tokens_priority":12
        }}"#,
        )
        .unwrap();
        let map = PricingMap { entries };
        let p = map.resolve("future-vendor-model-fast").unwrap();
        assert_eq!(p.for_prompt(350_000).input(), 2.0);
        assert_eq!(p.for_prompt(350_001).input(), 4.0);
        assert_eq!(p.for_prompt(350_001).output(), 12.0);
        assert_eq!(p.for_prompt(350_001).cache_create(), 5.0);
    }

    #[test]
    fn invalid_price_entries_are_not_treated_as_free() {
        let entries = parse_litellm(
            r#"{
            "bad":{"input_cost_per_token":-1,"output_cost_per_token":1},
            "missing":{"input_cost_per_token":1},
            "free":{"input_cost_per_token":0,"output_cost_per_token":0}
        }"#,
        )
        .unwrap();
        assert_eq!(entries.len(), 1);
        assert!(entries.contains_key("free"));
    }

    #[test]
    fn current_fast_rates_and_long_context_fallback() {
        let map = PricingMap::load(None);
        for name in [
            "gpt-6-astra",
            "gpt-5.6-sol",
            "gpt-5.6-terra",
            "gpt-5.6-luna",
        ] {
            let standard = map.resolve(name).unwrap().for_prompt(0);
            let fast = map.resolve(&format!("{name}-fast")).unwrap();
            assert!((fast.for_prompt(0).input() - standard.input() * 2.0).abs() < 1e-12);
            assert!((fast.for_prompt(272_001).input() - standard.input() * 4.0).abs() < 1e-12);
            assert!((fast.for_prompt(272_001).output() - standard.output() * 3.0).abs() < 1e-12);
        }
        // Older tables carry priority base prices but only standard long-context fields.
        let p = map.resolve("gpt-5.5-fast").unwrap().for_prompt(272_001);
        assert!((p.input() - 25e-6).abs() < 1e-12);
        assert!((p.output() - 112.5e-6).abs() < 1e-12);
    }

    #[test]
    fn fast_multiplier_covers_codex_suffixed_names() {
        // Exact family names.
        assert_eq!(fast_multiplier_for("gpt-5.6"), 2.0);
        assert_eq!(fast_multiplier_for("gpt-5.5"), 2.5);
        assert_eq!(fast_multiplier_for("gpt-5.4"), 2.0);
        // Codex / variant suffixes must inherit the base multiplier.
        assert_eq!(fast_multiplier_for("gpt-5.6-sol"), 2.0);
        assert_eq!(fast_multiplier_for("gpt-5.6-luna"), 2.0);
        assert_eq!(fast_multiplier_for("gpt-5.6-terra"), 2.0);
        assert_eq!(fast_multiplier_for("gpt-5.5-codex"), 2.5);
        assert_eq!(fast_multiplier_for("gpt-5.4-codex"), 2.0);
        // Unlisted models carry no published multiplier.
        assert_eq!(fast_multiplier_for("gpt-5"), 1.0);
        assert_eq!(fast_multiplier_for("gpt-5.1-codex"), 1.0);
    }

    #[test]
    fn embedded_snapshot_parses_and_has_current_models() {
        // Guards against a malformed snapshot and against the offline
        // baseline silently lacking the gpt-5.6 family users run today.
        let map = PricingMap::load(None);
        let sol = map.find("gpt-5.6-sol").expect("gpt-5.6-sol in snapshot");
        assert_eq!(sol.input(), 4e-6);
        assert_eq!(sol.output(), 2e-5);
        assert!(map.find("gpt-5.6-luna").is_some());
    }

    #[test]
    fn builtin_prices_claude_5_family() {
        // opus-5 / sonnet-5 ship in neither the snapshot nor LiteLLM yet, so
        // the builtin table must price them (else cache-heavy usage bills $0).
        let map = PricingMap::load(None);
        let opus = map.resolve("claude-opus-5").expect("opus-5 priced");
        assert_eq!(opus.input(), 5e-6);
        assert_eq!(opus.output(), 2.5e-5);
        assert_eq!(opus.cache_read(), 5e-7);
        let sonnet = map.resolve("claude-sonnet-5").expect("sonnet-5 priced");
        assert_eq!(sonnet.input(), 2e-6);
        assert_eq!(sonnet.output(), 1e-5);
        assert_eq!(sonnet.cache_read(), 2e-7);
    }

    #[test]
    fn resolve_scales_base_price_by_fast_multiplier() {
        let mut entries = HashMap::new();
        entries.insert("gpt-5.6-sol".to_string(), rates(5e-6, 3e-5, None, None));
        let map = PricingMap { entries };

        let base = map.resolve("gpt-5.6-sol").unwrap();
        let fast = map.resolve("gpt-5.6-sol-fast").unwrap();
        assert_eq!(fast.input(), base.input() * 2.0);
        assert_eq!(fast.output(), base.output() * 2.0);
    }
}
