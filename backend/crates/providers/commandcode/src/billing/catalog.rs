//! Provider API 模型 ID 与官方参考价，金额单位为 USD / 百万 Token
// 2026-12-24 核对 https://commandcode.ai/docs/resources/pricing-limits 与 https://api.commandcode.ai/provider/v1/models
// 顺序为普通输入、输出、缓存读取、缓存写入，空值表示无单独写入价

use gateway_admin::model::pricing::ProviderPricingCatalog;
use gateway_core::metering::{ModelPriceOverride, TokenPriceOverride};
use std::{collections::BTreeMap, sync::LazyLock};

type Rates = [&'static str; 4];

const STANDARD: &[(&str, Rates)] = &[
    ("MiniMaxAI/MiniMax-M2.5", ["0.3", "1.2", "0.03", ""]),
    ("MiniMaxAI/MiniMax-M2.7", ["0.3", "1.2", "0.06", ""]),
    ("Qwen/Qwen3.6-Max-Preview", ["1.3", "7.8", "0.26", "1.63"]),
    ("Qwen/Qwen3.8-27B", ["0.4", "3", "0.04", ""]),
    ("Qwen/Qwen3.8-Flash", ["0.16", "0.47", "0.016", ""]),
    ("Qwen/Qwen3.8-Max", ["2", "6", "0.25", "2.5"]),
    ("Qwen/Qwen3.8-Max-0902", ["2", "6", "0.25", ""]),
    ("Qwen/Qwen3.8-Max-Prime", ["4", "12", "0.5", "5"]),
    ("Qwen/Qwen3.8-Omni-Flash", ["0.15", "0.47", "0.016", ""]),
    ("Qwen/Qwen4-Max", ["1.5", "4.5", "0.075", "1.875"]),
    ("amazon/ergo-1.0", ["1", "3", "0.03", "1.25"]),
    ("claude-fable-5", ["10", "50", "1", "12.5"]),
    ("claude-fable-5-1", ["10", "50", "0.25", "12.5"]),
    ("claude-fable-5-2", ["8", "40", "0.2", "10"]),
    ("claude-haiku-4-5-20251001", ["1", "5", "0.1", "1.25"]),
    ("claude-opus-4-7", ["5", "25", "0.5", "6.25"]),
    ("claude-opus-4-8", ["5", "25", "0.5", "6.25"]),
    ("claude-opus-5", ["5", "25", "0.5", "6.25"]),
    ("claude-opus-5-5", ["4", "20", "0.2", "5"]),
    ("claude-opus-5-6", ["4", "20", "0.2", "5"]),
    ("claude-sonnet-4-6", ["3", "15", "0.3", "3.75"]),
    ("claude-sonnet-5", ["2", "10", "0.2", "2.5"]),
    ("claude-sonnet-5-5", ["2", "10", "0.1", "2.5"]),
    ("claude-sonnet-5-6", ["2", "10", "0.1", "2.5"]),
    (
        "deepseek/deepseek-v4-flash-fast",
        ["0.28", "0.56", "0.07", ""],
    ),
    (
        "deepseek/deepseek-v4.1-flash-ultrafast",
        ["1.2", "4.8", "0.024", ""],
    ),
    ("google/gemini-3.1-flash-lite", ["0.25", "1.5", "0.03", ""]),
    ("google/gemini-3.5-flash", ["1.5", "9", "0.15", ""]),
    ("google/gemini-3.5-flash-lite", ["0.3", "2.5", "0.03", ""]),
    ("google/gemini-3.6-flash", ["1.5", "7.5", "0.15", ""]),
    ("google/gemini-3.8-flash", ["1.5", "7.5", "0.15", ""]),
    ("google/gemini-4-argon", ["2", "10", "0.1", ""]),
    ("google/gemini-4-carbon", ["2", "10", "0.1", ""]),
    ("google/gemini-4-neon", ["3", "15", "0.15", ""]),
    ("google/gemini-helium", ["1.5", "7.5", "0.075", ""]),
    ("gpt-5.3-codex", ["2", "8", "0.5", "0"]),
    ("gpt-5.4", ["2.5", "15", "0.25", "0"]),
    ("gpt-5.4-mini", ["0.75", "4.5", "0.075", "0"]),
    ("gpt-5.5", ["5", "30", "0.5", "0"]),
    ("inclusionai/ling-3.1-flash", ["0.3", "0.9", "0.06", ""]),
    (
        "inclusionai/ling-3.1-flash-1019",
        ["0.3", "0.9", "0.06", ""],
    ),
    ("meituan/LongCat-2.0", ["0.3", "1.2", "0.006", ""]),
    ("meta/muse-ember", ["0.1", "0.5", "0.004", ""]),
    ("meta/muse-ember-1.1", ["0.07", "0.35", "0.002", ""]),
    ("meta/muse-spark-1.1", ["1.25", "4.25", "0.15", ""]),
    ("meta/muse-spark-1.2", ["1.25", "4.25", "0.15", ""]),
    ("meta/muse-spark-1.3", ["1.25", "4.25", "0.15", ""]),
    ("meta/muse-spark-open", ["1.25", "4.25", "0.15", ""]),
    ("meta/muse-wonder-1.0", ["4", "20", "0.2", ""]),
    ("minimax/minimax-m3.1-flash", ["0.15", "0.6", "0.015", ""]),
    ("minimax/minimax-m4", ["0.8", "3.1", "0.05", ""]),
    ("mistral/mistral-5-flash", ["0.21", "0.6", "0.025", ""]),
    ("mistral/mistral-5-nano", ["0.105", "0.3", "0.0125", ""]),
    ("mistral/mistral-large-4", ["1.36", "4.18", "0.14", ""]),
    ("moonshotai/Kimi-K2.5", ["0.6", "3", "0.1", ""]),
    ("moonshotai/Kimi-K2.6", ["0.95", "4", "0.16", ""]),
    ("moonshotai/Kimi-K2.7-Code", ["0.95", "4", "0.19", ""]),
    (
        "moonshotai/Kimi-K2.7-Code-Highspeed",
        ["1.9", "8", "0.38", ""],
    ),
    ("moonshotai/Kimi-K3", ["3", "15", "0.3", ""]),
    ("moonshotai/Kimi-K3.1-Pro", ["2", "10", "0.2", ""]),
    (
        "nvidia/nemotron-3-ultra-550b-a55b",
        ["0.6", "2.4", "0.12", ""],
    ),
    ("nvidia/nemotron-3.5-super-vl", ["0.2", "0.5", "0.04", ""]),
    ("ornith/ornith-1.5-122b", ["0.16", "0.64", "0.02", ""]),
    ("recursive/flint-v1.1:free", ["0", "0", "0", ""]),
    ("reflection/beam-contributor:free", ["0", "0", "0", ""]),
    ("sakana/fugu-ultra", ["5", "30", "0.5", ""]),
    ("stealth/glyph-cluster:free", ["0", "0", "0", ""]),
    ("stepfun/Step-3.5-Flash", ["0.09", "0.3", "0.02", ""]),
    ("stepfun/Step-3.7-Flash", ["0.2", "1.15", "0.04", ""]),
    ("stepfun/Step-5", ["1", "2.7", "0.1", ""]),
    ("subquadratic/subq-savant-1.4", ["0.1", "0.5", "0.01", ""]),
    ("subquadratic/subq-savant-1.5", ["0.1", "0.5", "0.01", ""]),
    ("tencent/hy3-paid", ["0.14", "0.58", "0.035", ""]),
    ("tencent/hy4", ["0.834", "2.501", "0.042", ""]),
    ("tencent/hy4-flash", ["0.07", "0.281", "0.003", ""]),
    ("tencent/hy4-preview", ["0.834", "2.501", "0.042", ""]),
    ("thinkingmachines/inkling", ["1", "4.05", "0.17", ""]),
    (
        "thinkingmachines/inkling-2-mini",
        ["0.075", "0.3", "0.015", ""],
    ),
    ("thinkingmachines/inkling-2-small", ["0.3", "1", "0.03", ""]),
    ("thinkingmachines/inkling-small", ["0.5", "1.2", "0.1", ""]),
    ("xai/grok-4.5", ["2", "6", "0.5", ""]),
    ("xiaomi/mimo-v2.6-flash", ["0.14", "0.28", "0.0028", ""]),
    ("xiaomi/mimo-v2.6-pro", ["0.435", "0.87", "0.0036", ""]),
    (
        "xiaomi/mimo-v2.6-pro-ultraspeed",
        ["4.35", "8.7", "0.036", ""],
    ),
    ("z-ai/glm-5.3-flash", ["0.15", "0.5", "0.03", ""]),
    ("z-ai/glm-5.3-flashx", ["0.37", "1.25", "0.075", ""]),
    ("zai-org/GLM-5", ["1", "3.2", "0.2", ""]),
    ("zai-org/GLM-5.1", ["1.4", "4.4", "0.26", ""]),
    ("zai-org/GLM-5.2", ["1.4", "4.4", "0.26", ""]),
    ("zai-org/GLM-5.2-Fast", ["3", "10.25", "0.5", ""]),
    ("zai-org/GLM-5.3", ["1.4", "4.4", "0.26", ""]),
    ("zai-org/GLM-5.4", ["1.4", "4.4", "0.26", ""]),
];

const LONG_CONTEXT: &[(&str, u64, Rates, Rates)] = &[
    (
        "Qwen/Qwen3.6-Plus",
        256_000,
        ["0.5", "3", "0.1", ""],
        ["2", "6", "0.2", ""],
    ),
    (
        "Qwen/Qwen3.7-Plus",
        256_000,
        ["0.4", "1.6", "0.08", "0.5"],
        ["1.2", "4.8", "0.24", "1.5"],
    ),
    (
        "claude-haiku-5-5",
        100_000,
        ["0.1", "0.5", "0.01", "0.125"],
        ["0.5", "2.5", "0.05", "0.625"],
    ),
    (
        "gpt-5.6-luna",
        272_000,
        ["0.2", "1.2", "0.02", "0.25"],
        ["0.4", "1.8", "0.04", "0.5"],
    ),
    (
        "gpt-5.6-sol",
        272_000,
        ["5", "30", "0.5", "6.25"],
        ["10", "45", "1", "12.5"],
    ),
    (
        "gpt-5.6-terra",
        272_000,
        ["2", "12", "0.2", "2.5"],
        ["4", "18", "0.4", "5"],
    ),
    (
        "gpt-6-astra",
        272_000,
        ["10", "50", "1", "12.5"],
        ["20", "75", "2", "25"],
    ),
    (
        "gpt-6-luna",
        272_000,
        ["0.1", "0.5", "0.01", "0.125"],
        ["0.2", "0.75", "0.02", "0.25"],
    ),
    (
        "gpt-6-sol",
        272_000,
        ["2", "10", "0.2", "2.5"],
        ["4", "15", "0.4", "5"],
    ),
    (
        "gpt-6.1-sol",
        272_000,
        ["2", "10", "0.1", "2.5"],
        ["4", "15", "0.2", "5"],
    ),
    (
        "gpt-6.1-terra",
        272_000,
        ["1", "5", "0.05", "1.25"],
        ["2", "7.5", "0.1", "2.5"],
    ),
    (
        "gpt-6.2-astra",
        272_000,
        ["8", "40", "0.4", "10"],
        ["16", "60", "0.8", "20"],
    ),
    (
        "gpt-6.2-sol",
        272_000,
        ["2", "10", "0.1", "2.5"],
        ["4", "15", "0.2", "5"],
    ),
    (
        "gpt-6.3-astra",
        272_000,
        ["8", "40", "0.4", "10"],
        ["16", "60", "0.8", "20"],
    ),
    (
        "xai/grok-4.6",
        200_000,
        ["2", "6", "0.5", ""],
        ["4", "12", "1", ""],
    ),
    (
        "xai/grok-4.7",
        200_000,
        ["2", "6", "0.5", ""],
        ["4", "12", "1", ""],
    ),
];

const TIME_OF_DAY: &[(&str, Rates, Rates)] = &[
    (
        "deepseek/deepseek-v4-flash",
        ["0.15", "0.6", "0.003", ""],
        ["0.3", "1.2", "0.006", ""],
    ),
    (
        "deepseek/deepseek-v4-flash-vision-exp",
        ["0.15", "0.6", "0.003", ""],
        ["0.3", "1.2", "0.006", ""],
    ),
    (
        "deepseek/deepseek-v4-pro",
        ["0.66", "1.98", "0.022", ""],
        ["1.32", "3.96", "0.044", ""],
    ),
    (
        "deepseek/deepseek-v4.1-flash",
        ["0.15", "0.6", "0.003", ""],
        ["0.3", "1.2", "0.006", ""],
    ),
    (
        "deepseek/deepseek-v4.1-flash-fast",
        ["0.16", "0.58", "0.016", ""],
        ["0.32", "1.16", "0.032", ""],
    ),
];

pub(super) struct Price {
    pub(super) base: ModelPriceOverride,
    pub(super) threshold: Option<u64>,
    pub(super) peak: Option<TokenPriceOverride>,
    pub(super) has_write_price: bool,
}

impl Price {
    fn new(standard: Rates) -> Self {
        Self {
            base: ModelPriceOverride {
                multiplier_bps: 10_000,
                bands: [("standard".into(), parse(standard))].into(),
            },
            threshold: None,
            peak: None,
            has_write_price: !standard[3].is_empty(),
        }
    }
}

pub(super) static CATALOG: LazyLock<BTreeMap<&str, Price>> = LazyLock::new(|| {
    let mut models = BTreeMap::new();
    for &(id, rates) in STANDARD {
        models.insert(id, Price::new(rates));
    }
    for &(id, threshold, rates, long) in LONG_CONTEXT {
        let mut price = Price::new(rates);
        price.threshold = Some(threshold);
        price.base.bands.insert("long_standard".into(), parse(long));
        models.insert(id, price);
    }
    for &(id, rates, peak) in TIME_OF_DAY {
        let mut price = Price::new(rates);
        price.peak = Some(parse(peak));
        models.insert(id, price);
    }
    models
});

pub(crate) fn pricing_catalog() -> ProviderPricingCatalog {
    CATALOG
        .iter()
        .map(|(&id, price)| (id.to_owned(), price.base.clone()))
        .collect()
}

fn parse([input, output, cache_read, cache_write]: Rates) -> TokenPriceOverride {
    let price = |value: &str| {
        value
            .to_owned()
            .try_into()
            .expect("valid builtin token price")
    };
    TokenPriceOverride {
        input: price(input),
        output: price(output),
        cache_read: price(cache_read),
        cache_write: price(if cache_write.is_empty() {
            input
        } else {
            cache_write
        }),
    }
}
