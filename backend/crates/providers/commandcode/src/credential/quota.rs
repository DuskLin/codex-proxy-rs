//! 将官方额度响应投影为管理端窗口、账号可用性和调度信号

use chrono::{DateTime, TimeZone, Utc};
use gateway_admin::model::{
    provider_credentials::{
        ProviderQuota, ProviderQuotaCredits, ProviderQuotaWindow, ProviderQuotaWindowRole,
        QuotaLocalUsageAttribution,
    },
    upstream_info::{UpstreamQuotaAmount, UpstreamQuotaWindow},
};
use gateway_core::account::{
    AccountQuotaResetWindow, AccountQuotaSignals, QuotaEvidence, QuotaResetPeriod, QuotaState,
};
use serde_json::{Value, json};
use std::time::{Duration, SystemTime};

#[derive(Clone, Debug, PartialEq)]
pub struct QuotaSnapshot {
    pub(crate) plan_id: Option<String>,
    pub(crate) subscription_status: Option<String>,
    pub(crate) monthly_remaining: Option<String>,
    pub(crate) extra_credits: Option<String>,
    pub(crate) period_end: Option<DateTime<Utc>>,
    pub(crate) limited: bool,
    pub(crate) five_hour: Option<WindowSnapshot>,
    pub(crate) weekly: Option<WindowSnapshot>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct WindowSnapshot {
    pub(crate) used: String,
    pub(crate) cap: String,
    pub(crate) remaining: String,
    pub(crate) reset_at: Option<DateTime<Utc>>,
    pub(crate) exceeded: bool,
}

pub fn snapshot_from_upstream(credits: &Value, subscription: Option<&Value>) -> QuotaSnapshot {
    let balances = credits
        .get("credits")
        .cloned()
        .unwrap_or_else(|| credits.clone());
    let limits = credits.get("windowLimits").cloned().unwrap_or(Value::Null);
    let limited = limits.get("limited").and_then(Value::as_bool) != Some(false);
    let monthly = decimal_text(balances.get("monthlyCredits"));
    let purchased = decimal_text(balances.get("purchasedCredits"));
    let free = decimal_text(balances.get("freeCredits"));
    let extra = match (purchased, free) {
        (Some(purchased), Some(free)) => Some(add_decimal(&purchased, &free)),
        (Some(value), None) | (None, Some(value)) => Some(value),
        (None, None) => None,
    };
    let subscription_data = subscription
        .and_then(|value| value.get("data"))
        .unwrap_or(&Value::Null);
    QuotaSnapshot {
        plan_id: text(balances.get("planId")).or_else(|| text(subscription_data.get("planId"))),
        subscription_status: text(subscription_data.get("status")),
        monthly_remaining: monthly,
        extra_credits: extra,
        period_end: timestamp(subscription_data.get("currentPeriodEnd")),
        limited,
        five_hour: limited.then(|| window(limits.get("fiveHour"))).flatten(),
        weekly: limited.then(|| window(limits.get("weekly"))).flatten(),
    }
}

pub(crate) const REFRESH_INTERVAL: Duration = Duration::from_secs(5 * 60);

impl QuotaSnapshot {
    fn monthly_exhausted(&self) -> bool {
        self.monthly_remaining
            .as_deref()
            .and_then(FixedDecimal::parse)
            .is_some_and(|v| !v.is_positive())
    }

    /// 多个限制同时生效时，等待最后一个限制解除，缺少重置时间时只拦到下一次复查
    #[must_use]
    pub fn access_state(&self, observed: SystemTime, use_credits: bool) -> QuotaState {
        let mut blocked_until = None;
        let mut reset_at = None;
        let mut block = |reset: Option<DateTime<Utc>>| {
            let reset = reset.map(SystemTime::from);
            let until = reset.unwrap_or(observed + REFRESH_INTERVAL);
            if until > observed && blocked_until.is_none_or(|previous| until > previous) {
                blocked_until = Some(until);
                reset_at = reset;
            }
        };
        if self.limited {
            for window in [&self.five_hour, &self.weekly].into_iter().flatten() {
                if window.exceeded {
                    block(window.reset_at);
                }
            }
        }
        if self.monthly_exhausted() {
            block(self.period_end);
        }
        if blocked_until.is_none() {
            if self.monthly_remaining.is_none() && self.five_hour.is_none() && self.weekly.is_none()
            {
                return QuotaState::observed_unknown(observed);
            }
            return QuotaState::allowed(observed);
        }
        let state = if use_credits && self.extra_credits.as_deref().is_some_and(decimal_positive) {
            QuotaState::credits_only(observed, reset_at)
        } else {
            QuotaState::exhausted(QuotaEvidence::AccountLimitReached, observed, reset_at)
        };
        state.with_exhaustion_deadline(blocked_until)
    }

    /// 每个窗口使用自己的剩余基点，智能调度按最紧张的有效窗口评分
    #[must_use]
    pub fn scheduling_signals(
        &self,
        observed: SystemTime,
        now: SystemTime,
    ) -> Option<AccountQuotaSignals> {
        if observed > now {
            return None;
        }
        let mut windows = Vec::new();
        let mut remaining = None;
        let mut next_reset = None;
        let mut add = |period, reset: Option<DateTime<Utc>>, used: Option<f64>| {
            let reset = reset.map(SystemTime::from);
            if reset.unwrap_or(observed + REFRESH_INTERVAL) <= now {
                return;
            }
            let rank = used.map(|percent| ((100.0 - percent) * 100.0).round() as u64);
            if let Some(rank) = rank {
                remaining = Some(remaining.map_or(rank, |previous: u64| previous.min(rank)));
            }
            if let Some(reset_at) = reset {
                next_reset = Some(
                    next_reset.map_or(reset_at, |previous: SystemTime| previous.min(reset_at)),
                );
                windows.push(AccountQuotaResetWindow {
                    period,
                    reset_at,
                    remaining_rank: rank,
                });
            }
        };
        if self.limited {
            for (period, window) in [
                (QuotaResetPeriod::FiveHour, &self.five_hour),
                (QuotaResetPeriod::Weekly, &self.weekly),
            ] {
                if let Some(window) = window {
                    let used = if window.exceeded {
                        Some(100.0)
                    } else {
                        percent(&window.used, &window.cap)
                    };
                    add(period, window.reset_at, used);
                }
            }
        }
        if let Some(monthly) = total_window(self, observed.into()) {
            add(
                QuotaResetPeriod::Monthly,
                monthly.reset_at,
                monthly.used_percent,
            );
        }
        (remaining.is_some() || next_reset.is_some())
            .then(|| AccountQuotaSignals::new(next_reset, remaining).with_reset_windows(windows))
    }
}

pub fn project_quota(snapshot: &QuotaSnapshot, observed_at: DateTime<Utc>) -> ProviderQuota {
    let mut windows = Vec::new();
    if let Some(window) = &snapshot.five_hour {
        windows.push(project_window(
            "commandcode:18000s",
            "5小时",
            ProviderQuotaWindowRole::Primary,
            18_000,
            window,
            observed_at,
        ));
    }
    if let Some(window) = &snapshot.weekly {
        windows.push(project_window(
            "commandcode:604800s",
            "7天",
            ProviderQuotaWindowRole::Secondary,
            604_800,
            window,
            observed_at,
        ));
    }
    if let Some(window) = total_window(snapshot, observed_at) {
        windows.push(window);
    }
    let extra = snapshot
        .extra_credits
        .clone()
        .unwrap_or_else(|| "0".to_owned());
    ProviderQuota {
        shift_usage: None,
        paused_windows: Vec::new(),
        upstream: None,
        plan_type: snapshot.plan_id.clone(),
        plan_type_display: snapshot.plan_id.as_deref().map(super::plan_display),
        observed_at: Some(observed_at),
        refresh_token_expires_at: None,
        windows,
        credits: Some(ProviderQuotaCredits {
            has_credits: decimal_positive(&extra),
            unlimited: false,
            balance: Some(extra),
        }),
        limit_reached: snapshot.monthly_exhausted()
            || snapshot
                .five_hour
                .as_ref()
                .is_some_and(|window| window.exceeded)
            || snapshot
                .weekly
                .as_ref()
                .is_some_and(|window| window.exceeded),
        provider_data: None,
    }
}

pub(crate) fn snapshot_document(snapshot: &QuotaSnapshot) -> serde_json::Map<String, Value> {
    let value = serde_json::to_value(json!({
        "planId": snapshot.plan_id,
        "subscriptionStatus": snapshot.subscription_status,
        "monthlyRemaining": snapshot.monthly_remaining,
        "extraCredits": snapshot.extra_credits,
        "periodEnd": snapshot.period_end.map(|value| value.to_rfc3339()),
        "limited": snapshot.limited,
        "fiveHour": window_json(snapshot.five_hour.as_ref()),
        "weekly": window_json(snapshot.weekly.as_ref()),
    }))
    .expect("quota snapshot");
    match value {
        Value::Object(fields) => fields,
        _ => serde_json::Map::new(),
    }
}

pub fn snapshot_from_document(value: &serde_json::Map<String, Value>) -> Option<QuotaSnapshot> {
    let value = Value::Object(value.clone());
    Some(QuotaSnapshot {
        plan_id: text(value.get("planId")),
        subscription_status: text(value.get("subscriptionStatus")),
        monthly_remaining: text(value.get("monthlyRemaining")),
        extra_credits: text(value.get("extraCredits")),
        period_end: text(value.get("periodEnd"))
            .and_then(|value| DateTime::parse_from_rfc3339(&value).ok())
            .map(|value| value.with_timezone(&Utc)),
        limited: value
            .get("limited")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        five_hour: window(value.get("fiveHour")),
        weekly: window(value.get("weekly")),
    })
}

fn project_window(
    key: &str,
    label: &str,
    role: ProviderQuotaWindowRole,
    seconds: u64,
    window: &WindowSnapshot,
    observed_at: DateTime<Utc>,
) -> ProviderQuotaWindow {
    ProviderQuotaWindow {
        upstream: Some(UpstreamQuotaWindow {
            account_id: None,
            observed_at: Some(observed_at),
            stale: false,
            amount: Some(UpstreamQuotaAmount {
                unit: "USD".to_owned(),
                used: window.used.clone(),
                remaining: Some(window.remaining.clone()),
                total: Some(window.cap.clone()),
            }),
        }),
        key: key.to_owned(),
        group: "commandcode".to_owned(),
        label: label.to_owned(),
        limit_id: None,
        limit_name: None,
        role: Some(role),
        local_usage_attribution: QuotaLocalUsageAttribution::AccountWide,
        window_seconds: Some(seconds),
        used_percent: percent(&window.used, &window.cap),
        reset_at: window.reset_at,
        limit_reached: window.exceeded,
        local_usage: None,
        provider_data: None,
    }
}

/// Command Code CLI 1.100.2 的套餐月度目录
/// 官方 credits 只返回月余额，总额按前缀长度从长到短匹配
const PLAN_ALLOWANCES: &[(&str, &str)] = &[
    ("individual-provider", "15"),
    ("individual-pro-v1", "80"),
    ("individual-ultra", "300"),
    ("individual-goat", "70"),
    ("individual-go-v1", "10"),
    ("individual-max", "150"),
    ("individual-pro", "30"),
    ("individual-go", "10"),
    ("teams-pro", "40"),
];

fn total_window(
    snapshot: &QuotaSnapshot,
    observed_at: DateTime<Utc>,
) -> Option<ProviderQuotaWindow> {
    let allowance = plan_allowance(
        snapshot.plan_id.as_deref(),
        snapshot.subscription_status.as_deref(),
    )?;
    let monthly = FixedDecimal::parse(snapshot.monthly_remaining.as_deref()?)?.non_negative();
    let extra = snapshot
        .extra_credits
        .as_deref()
        .and_then(FixedDecimal::parse)
        .unwrap_or_else(FixedDecimal::zero)
        .non_negative();
    let allowance = FixedDecimal::parse(allowance)?;
    let base = if monthly.scaled > allowance.scaled {
        monthly
    } else {
        allowance
    };
    let total = base.saturating_add(extra);
    let remaining = monthly.saturating_add(extra);
    let used = total.saturating_sub(remaining);
    Some(ProviderQuotaWindow {
        upstream: Some(UpstreamQuotaWindow {
            account_id: None,
            observed_at: Some(observed_at),
            stale: false,
            amount: Some(UpstreamQuotaAmount {
                unit: "USD".to_owned(),
                used: used.format(),
                remaining: Some(remaining.format()),
                total: Some(total.format()),
            }),
        }),
        key: "commandcode:monthly".to_owned(),
        group: "commandcode".to_owned(),
        label: "总额度".to_owned(),
        limit_id: None,
        limit_name: None,
        role: Some(ProviderQuotaWindowRole::Monthly),
        local_usage_attribution: QuotaLocalUsageAttribution::AccountWide,
        window_seconds: None,
        used_percent: used.percent_of(total),
        reset_at: snapshot.period_end,
        limit_reached: !remaining.is_positive(),
        local_usage: None,
        provider_data: None,
    })
}

fn plan_allowance(plan_id: Option<&str>, status: Option<&str>) -> Option<&'static str> {
    if status.is_some_and(|status| status != "active") {
        return None;
    }
    let plan_id = plan_id?.trim().to_ascii_lowercase().replace('_', "-");
    PLAN_ALLOWANCES
        .iter()
        .find(|(prefix, _)| plan_id.starts_with(prefix))
        .map(|(_, allowance)| *allowance)
}

fn window(value: Option<&Value>) -> Option<WindowSnapshot> {
    let value = value?;
    if value.is_null() {
        return None;
    }
    let used = decimal_text(value.get("used"))?;
    let cap = decimal_text(value.get("cap"))?;
    let exceeded = value
        .get("exceeded")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let remaining = if exceeded {
        "0".to_owned()
    } else {
        subtract_decimal(&cap, &used)
    };
    Some(WindowSnapshot {
        used,
        cap,
        remaining,
        reset_at: timestamp(value.get("resetAt")),
        exceeded,
    })
}

fn window_json(window: Option<&WindowSnapshot>) -> Value {
    window.map_or(Value::Null, |window| {
        json!({
            "used": window.used,
            "cap": window.cap,
            "resetAt": window.reset_at.map(|value| value.timestamp()),
            "exceeded": window.exceeded,
        })
    })
}

fn timestamp(value: Option<&Value>) -> Option<DateTime<Utc>> {
    let value = value?;
    if let Some(number) = value
        .as_i64()
        .or_else(|| value.as_u64().and_then(|number| i64::try_from(number).ok()))
    {
        return unix_time(number);
    }
    if let Some(number) = value
        .as_f64()
        .filter(|number| number.is_finite() && *number > 0.0)
    {
        return unix_time(number as i64);
    }
    value
        .as_str()
        .and_then(|text| DateTime::parse_from_rfc3339(text).ok())
        .map(|value| value.with_timezone(&Utc))
}

fn unix_time(number: i64) -> Option<DateTime<Utc>> {
    if number <= 0 {
        return None;
    }
    let millis = if number < 1_000_000_000_000 {
        number.saturating_mul(1000)
    } else {
        number
    };
    Utc.timestamp_millis_opt(millis).single()
}

fn text(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::String(value) if !value.trim().is_empty() => Some(value.trim().to_owned()),
        Value::Number(value) => Some(value.to_string()),
        Value::Null => None,
        _ => None,
    }
}

fn decimal_text(value: Option<&Value>) -> Option<String> {
    text(value).filter(|value| {
        value
            .chars()
            .all(|char| char.is_ascii_digit() || matches!(char, '.' | '-'))
    })
}

fn decimal_positive(value: &str) -> bool {
    FixedDecimal::parse(value).is_some_and(FixedDecimal::is_positive)
}

fn percent(used: &str, cap: &str) -> Option<f64> {
    FixedDecimal::parse(used)?.percent_of(FixedDecimal::parse(cap)?)
}

fn add_decimal(left: &str, right: &str) -> String {
    match (FixedDecimal::parse(left), FixedDecimal::parse(right)) {
        (Some(left), Some(right)) => left.saturating_add(right).format(),
        (Some(value), None) | (None, Some(value)) => value.format(),
        (None, None) => "0".to_owned(),
    }
}

fn subtract_decimal(total: &str, used: &str) -> String {
    let Some(total) = FixedDecimal::parse(total) else {
        return "0".to_owned();
    };
    let Some(used) = FixedDecimal::parse(used) else {
        return if total.negative {
            "0".to_owned()
        } else {
            total.format()
        };
    };
    let remaining = total.saturating_sub(used);
    if remaining.negative {
        "0".to_owned()
    } else {
        remaining.format()
    }
}

/// 最多六位小数的十进制金额，避免用二进制浮点展示余额
#[derive(Clone, Copy)]
struct FixedDecimal {
    negative: bool,
    scaled: u128,
}

impl FixedDecimal {
    const SCALE: u32 = 6;

    fn parse(value: &str) -> Option<Self> {
        let value = value.trim();
        let (negative, digits) = if let Some(rest) = value.strip_prefix('-') {
            (true, rest)
        } else {
            (false, value.strip_prefix('+').unwrap_or(value))
        };
        if digits.is_empty() {
            return None;
        }
        let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
        if !whole.chars().all(|char| char.is_ascii_digit())
            || !fraction.chars().all(|char| char.is_ascii_digit())
            || (whole.is_empty() && fraction.is_empty())
        {
            return None;
        }
        let scale = usize::try_from(Self::SCALE).unwrap_or(usize::MAX);
        let mut round_up = false;
        let fraction = if fraction.len() > scale {
            round_up = fraction[scale..]
                .chars()
                .next()
                .is_some_and(|digit| digit.to_digit(10).unwrap_or(0) >= 5);
            &fraction[..scale]
        } else {
            fraction
        };
        let whole_value: u128 = if whole.is_empty() {
            0
        } else {
            whole.parse().ok()?
        };
        let factor = 10u128.checked_pow(Self::SCALE)?;
        let mut scaled = whole_value.checked_mul(factor)?;
        if !fraction.is_empty() {
            let missing = Self::SCALE - u32::try_from(fraction.len()).ok()?;
            let fraction_value: u128 = fraction.parse().ok()?;
            scaled =
                scaled.checked_add(fraction_value.checked_mul(10u128.checked_pow(missing)?)?)?;
        }
        if round_up {
            scaled = scaled.saturating_add(1);
        }
        Some(Self {
            negative: negative && scaled > 0,
            scaled,
        })
    }

    fn zero() -> Self {
        Self {
            negative: false,
            scaled: 0,
        }
    }

    fn non_negative(self) -> Self {
        if self.negative { Self::zero() } else { self }
    }

    fn is_positive(self) -> bool {
        !self.negative && self.scaled > 0
    }

    fn signed(self) -> i128 {
        let magnitude = i128::try_from(self.scaled).unwrap_or(i128::MAX);
        if self.negative { -magnitude } else { magnitude }
    }

    fn from_signed(value: i128) -> Self {
        Self {
            negative: value < 0,
            scaled: value.unsigned_abs(),
        }
    }

    fn saturating_add(self, other: Self) -> Self {
        Self::from_signed(self.signed().saturating_add(other.signed()))
    }

    fn saturating_sub(self, other: Self) -> Self {
        self.saturating_add(Self {
            negative: !other.negative && other.scaled > 0,
            scaled: other.scaled,
        })
    }

    fn percent_of(self, cap: Self) -> Option<f64> {
        if cap.scaled == 0 || cap.negative {
            return None;
        }
        if self.negative || self.scaled == 0 {
            return Some(0.0);
        }
        let percent =
            (self.scaled.min(u128::MAX / 100).saturating_mul(100) as f64) / cap.scaled as f64;
        Some(percent.clamp(0.0, 100.0))
    }

    fn format(self) -> String {
        if self.scaled == 0 {
            return "0".to_owned();
        }
        let factor = 10u128.pow(Self::SCALE);
        let whole = self.scaled / factor;
        let fraction = self.scaled % factor;
        let mut text = if fraction == 0 {
            whole.to_string()
        } else {
            format!("{whole}.{fraction:06}")
                .trim_end_matches('0')
                .trim_end_matches('.')
                .to_owned()
        };
        if self.negative {
            text.insert(0, '-');
        }
        text
    }
}
