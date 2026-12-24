//! 按账号和上游模型记录短期限流，保留原始上游错误

use gateway_core::{
    account::ProviderAccount,
    error::{ProviderError, ProviderErrorKind},
    provider_ports::{ProviderCooldownPort, ProviderCooldownScope, ProviderScopedCooldown},
    routing::UpstreamModelId,
};
use std::time::{Duration, SystemTime};

pub(super) async fn record_limit(
    cooldowns: &dyn ProviderCooldownPort,
    account: &ProviderAccount,
    model: &UpstreamModelId,
    error: &ProviderError,
) {
    // 普通 429 不能证明整号套餐耗尽，整号状态由额度快照决定
    if error.upstream_status() != Some(429) && error.kind() != ProviderErrorKind::QuotaExhausted {
        return;
    }
    let delay = error
        .retry_after()
        .unwrap_or(Duration::from_secs(120))
        .min(Duration::from_secs(24 * 60 * 60));
    if delay.is_zero() {
        return;
    }
    let until = SystemTime::now() + delay;
    let cooldown = ProviderScopedCooldown::new(
        account.id().clone(),
        account.revision(),
        ProviderCooldownScope::upstream_model(model.clone()),
        until,
    )
    .with_rate_limited_until(Some(until));
    let write = cooldowns.put_scoped_if_later(cooldown);
    if !matches!(
        tokio::time::timeout(Duration::from_millis(100), write).await,
        Ok(Ok(_))
    ) {
        tracing::warn!("Command Code 模型冷却未能写入共享状态");
    }
}
