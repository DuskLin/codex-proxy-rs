//! 按入口时间和实际发送模型计价，缓存从输入中扣除，推理已包含在输出中

use chrono::{DateTime, Datelike, Timelike, Utc, Weekday};
use gateway_core::metering::{
    CalculatedCostAmounts, CalculatedCostBreakdown, CalculatedCostRates, CurrencyCode, Decimal,
    ModelPriceOverride, Money, TokenPrice, Usage,
};
use std::time::SystemTime;

use super::catalog;

pub(crate) fn calculate(
    model: &str,
    usage: &Usage,
    pricing: Option<&ModelPriceOverride>,
    requested: SystemTime,
) -> Option<CalculatedCostBreakdown> {
    let input = usage.input_tokens?;
    let output = usage.output_tokens?;
    let read = usage.cached_input_tokens.unwrap_or_default();
    let written = usage.cache_write_input_tokens.unwrap_or_default();
    let uncached = input.checked_sub(read)?.checked_sub(written)?;
    if usage
        .total_tokens
        .is_some_and(|total| input.checked_add(output) != Some(total))
        || usage
            .reasoning_output_tokens
            .is_some_and(|reasoning| reasoning > output)
        || usage.image_input_tokens.unwrap_or_default() > 0
        || usage.image_output_tokens.unwrap_or_default() > 0
    {
        return None;
    }
    let builtin = catalog::CATALOG.get(model);
    let long = builtin
        .and_then(|p| p.threshold)
        .is_some_and(|threshold| input > threshold);
    let band = if long { "long_standard" } else { "standard" };
    let rates = if let Some(custom) = pricing.and_then(|p| p.bands.get(band)) {
        custom
    } else {
        let builtin = builtin?;
        if written > 0 && !builtin.has_write_price {
            return None;
        }
        if let Some(peak) = &builtin.peak
            && is_peak(requested.into())
        {
            peak
        } else {
            builtin.base.bands.get(band)?
        }
    };
    let input = amount(uncached, rates.input)?;
    let output = amount(output, rates.output)?;
    let read = amount(read, rates.cache_read)?;
    let written = amount(written, rates.cache_write)?;
    let total = input
        .checked_add(output)?
        .checked_add(read)?
        .checked_add(written)?;
    CalculatedCostBreakdown::new(
        CalculatedCostAmounts::new(input, output, read, written, total, total),
        CalculatedCostRates::new(
            amount(1_000_000, rates.input)?,
            amount(1_000_000, rates.output)?,
            amount(1_000_000, rates.cache_read)?,
            amount(1_000_000, rates.cache_write)?,
        ),
        None,
        100,
    )
    .with_long_context_billing(long)
    .with_custom_multiplier(pricing.map_or(10_000, |p| p.multiplier_bps))
}

fn is_peak(time: DateTime<Utc>) -> bool {
    !matches!(time.weekday(), Weekday::Sat | Weekday::Sun) && matches!(time.hour(), 1..4 | 6..10)
}

fn amount(tokens: u64, price: TokenPrice) -> Option<Money> {
    let ticks = u128::from(tokens).checked_mul(price.ticks_per_token())?;
    Some(Money::new(
        Decimal::from_scaled(ticks).ok()?,
        CurrencyCode::new("USD").ok()?,
    ))
}
