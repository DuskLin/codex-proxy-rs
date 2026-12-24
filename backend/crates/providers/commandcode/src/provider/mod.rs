//! Command Code 推理执行、目录与后台额度刷新

mod execute;
mod feedback;
mod selection;
mod workers;

use std::sync::Arc;

use async_trait::async_trait;
use gateway_admin::ports::provider::ProviderBundle;
use gateway_core::account::{AccountHistorySnapshot, ProviderAccountId, ProviderAccountStore};
use gateway_core::concurrency::ConcurrencyWaitQueue;
use gateway_core::engine::AttemptContext;
use gateway_core::engine::provider::{
    Provider, ProviderCallMetadata, ProviderRequest, ProviderStream,
};
use gateway_core::error::{ProviderError, ProviderErrorKind};
use gateway_core::provider_ports::{
    ProviderCooldownPort, ProviderLeasePort, ProviderSessionAffinityPort, ProviderStorePorts,
};
use gateway_core::routing::{ProviderCatalogGeneration, ProviderModelCapabilities};
use gateway_core::upstream::UpstreamSendState;

use crate::admin::CommandCodeAdmin;
use crate::catalog::CatalogCache;
use crate::profile::PROVIDER_NAME;

pub async fn initialize(
    ports: ProviderStorePorts,
) -> Result<ProviderBundle, crate::InitializeError> {
    let catalog = Arc::new(CatalogCache::default());
    let accounts = ports.accounts();
    let provider = Arc::new(CommandCodeProvider {
        accounts: Arc::clone(&accounts),
        leases: ports.leases(),
        cooldowns: ports.cooldowns(),
        session_affinity: ports.session_affinity(),
        waiting: Default::default(),
        catalog: Arc::clone(&catalog),
    });
    let admin =
        Arc::new(CommandCodeAdmin::new(accounts, Arc::clone(&catalog)).expect("provider kind"));
    let workers = workers::contributions(Arc::clone(&provider), Arc::clone(&catalog))?;
    Ok(ProviderBundle {
        core: provider,
        admin,
        workers,
    })
}

pub(crate) struct CommandCodeProvider {
    pub(crate) accounts: Arc<dyn ProviderAccountStore>,
    cooldowns: Arc<dyn ProviderCooldownPort>,
    session_affinity: Arc<dyn ProviderSessionAffinityPort>,
    waiting: ConcurrencyWaitQueue<ProviderAccountId>,
    pub(crate) leases: Arc<dyn ProviderLeasePort>,
    pub(crate) catalog: Arc<CatalogCache>,
}

#[async_trait]
impl Provider for CommandCodeProvider {
    fn name(&self) -> &str {
        PROVIDER_NAME
    }

    fn catalog_generation(&self) -> ProviderCatalogGeneration {
        self.catalog.generation()
    }

    async fn query_model_capabilities(
        &self,
    ) -> Result<Vec<ProviderModelCapabilities>, ProviderError> {
        if self.catalog.is_empty()
            && let Some(api_key) =
                crate::credential::any_subscription_key(self.accounts.as_ref()).await
        {
            self.catalog
                .refresh(&api_key)
                .await
                .map_err(|_| provider_unavailable())?;
        }
        Ok(self.catalog.capabilities())
    }

    async fn execute(
        self: Arc<Self>,
        request: ProviderRequest,
        context: AttemptContext,
    ) -> Result<ProviderStream, ProviderError> {
        if request.candidate().provider().as_str() != PROVIDER_NAME {
            return Err(provider_error(ProviderErrorKind::InvalidRequest));
        }
        execute::execute(self, request, context).await
    }
}

pub(crate) fn provider_error(kind: ProviderErrorKind) -> ProviderError {
    ProviderError::new(kind, UpstreamSendState::NotSent)
}

fn provider_unavailable() -> ProviderError {
    ProviderError::new(ProviderErrorKind::Unavailable, UpstreamSendState::NotSent)
}

pub(crate) fn call_metadata(
    account: &gateway_core::account::ProviderAccount,
    model: &gateway_core::routing::UpstreamModelId,
    transport: gateway_core::upstream::UpstreamTransport,
) -> ProviderCallMetadata {
    let mut snapshot = AccountHistorySnapshot::from_account(account);
    snapshot.plan_type_display_snapshot = account.plan_type().map(crate::credential::plan_display);
    ProviderCallMetadata::new(
        account.provider().clone(),
        model.clone(),
        account.id().clone(),
        transport,
    )
    .with_account_snapshot(Some(snapshot))
    .with_credential_revision(account.revision())
}
