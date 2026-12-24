//! 定期刷新模型目录和订阅额度

use std::sync::Arc;
use std::time::Duration;

use gateway_core::task::{
    ScheduledTask, WorkerContribution, WorkerCycleContext, WorkerDefinitionError, WorkerId,
    WorkerKind, WorkerLeaseRequest, WorkerRegistration, WorkerRunnable, WorkerSchedule,
    WorkerTaskError,
};

use super::CommandCodeProvider;
use crate::catalog::CatalogCache;
use crate::credential::any_subscription_key;
use crate::profile::PROVIDER_NAME;

pub(super) fn contributions(
    provider: Arc<CommandCodeProvider>,
    catalog: Arc<CatalogCache>,
) -> Result<Vec<WorkerContribution>, WorkerDefinitionError> {
    let id = WorkerId::try_new(WorkerKind::QuotaCatalogHealth, PROVIDER_NAME)?;
    let schedule = WorkerSchedule::try_new(
        crate::credential::REFRESH_INTERVAL,
        Duration::from_secs(1),
        Duration::from_secs(60),
        Duration::from_secs(15 * 60),
        Duration::from_secs(5 * 60),
    )?;
    let lease = WorkerLeaseRequest::try_new(id.clone(), Duration::from_secs(15 * 60))?;
    let registration = WorkerRegistration::try_new(
        id,
        WorkerRunnable::Scheduled {
            schedule,
            lease: Some(lease),
            task: Box::new(RefreshTask { provider, catalog }),
        },
    )?;
    Ok(vec![WorkerContribution::Registration(registration)])
}

struct RefreshTask {
    provider: Arc<CommandCodeProvider>,
    catalog: Arc<CatalogCache>,
}

impl ScheduledTask for RefreshTask {
    fn run_cycle(
        &self,
        context: WorkerCycleContext,
    ) -> futures::future::BoxFuture<'_, Result<(), WorkerTaskError>> {
        Box::pin(async move {
            if context.cancellation().is_cancelled() {
                return Ok(());
            }
            if let Some(api_key) = any_subscription_key(self.provider.accounts.as_ref()).await
                && self.catalog.refresh(&api_key).await.is_err()
            {
                return Err(WorkerTaskError::safe("Command Code 模型目录刷新失败"));
            }
            let accounts = self
                .provider
                .accounts
                .list_for_provider(self.provider_kind(), false)
                .await
                .map_err(|_| WorkerTaskError::safe("Command Code 账号读取失败"))?;
            for account in accounts {
                if context.cancellation().is_cancelled() {
                    break;
                }
                if crate::admin::CommandCodeAdmin::refresh_account_quota(
                    self.provider.accounts.as_ref(),
                    account.id(),
                )
                .await
                .is_err()
                {
                    continue;
                }
            }
            Ok(())
        })
    }
}

impl RefreshTask {
    fn provider_kind(&self) -> &gateway_core::routing::ProviderKind {
        static KIND: std::sync::OnceLock<gateway_core::routing::ProviderKind> =
            std::sync::OnceLock::new();
        KIND.get_or_init(|| {
            gateway_core::routing::ProviderKind::new(PROVIDER_NAME).expect("provider")
        })
    }
}
