//! Command Code 管理端口

use std::sync::Arc;
use std::time::SystemTime;

use async_trait::async_trait;
use gateway_admin::model::observability::DashboardWireProfile;
use gateway_admin::model::{
    accounts::ProviderAccountCapabilities,
    pricing::ProviderPricingCatalog,
    provider_credentials::{
        AccountUsageLookback, AuthorizationStarted, CompleteAuthorization,
        ConsumeProviderResetCredit, PrepareCredentialImport, PrepareCredentialRefresh,
        PrepareCredentialRotation, PreparedAuthorizationCommit, PreparedCredentialImport,
        PreparedCredentialRotation, ProviderDocument, ProviderExport,
        ProviderExportCredentialInput, ProviderModel, ProviderModelCatalogDocument, ProviderModels,
        ProviderProfileAvatar, ProviderProfileStatistics, ProviderQuota, ProviderQuotaRequest,
        ProviderResetCreditResult, ProviderResetCredits, ProviderSubscription,
    },
};
use gateway_admin::ports::provider::{ProviderAdmin, ProviderAdminError, ProviderAdminErrorKind};
use gateway_core::account::{
    OpaqueProviderData, PlaintextCredential, ProviderAccountId, ProviderAccountStore,
    QuotaObservation, QuotaWriteOutcome,
};
use gateway_core::operation::Operation;
use gateway_core::routing::{ProviderKind, UpstreamModelId};
use serde_json::Value;

use super::import::{prepare_accounts, prepare_rotation};
use crate::billing::pricing_catalog;
use crate::catalog::CatalogCache;
use crate::credential::{
    CredentialMaterial, QuotaSnapshot, project_quota, snapshot_from_document,
    snapshot_from_upstream,
};
use crate::profile::{API_ORIGIN, AUTHENTICATION_KIND, PROVIDER_NAME};
use crate::transport::AccountHttp;

pub(crate) struct CommandCodeAdmin {
    provider_kind: ProviderKind,
    accounts: Arc<dyn ProviderAccountStore>,
    catalog: Arc<CatalogCache>,
}

impl CommandCodeAdmin {
    pub(crate) fn new(
        accounts: Arc<dyn ProviderAccountStore>,
        catalog: Arc<CatalogCache>,
    ) -> Result<Self, ProviderAdminError> {
        Ok(Self {
            provider_kind: ProviderKind::new(PROVIDER_NAME).map_err(|_| internal())?,
            accounts,
            catalog,
        })
    }
}

#[async_trait]
impl ProviderAdmin for CommandCodeAdmin {
    fn provider_kind(&self) -> &ProviderKind {
        &self.provider_kind
    }

    fn account_capabilities(
        &self,
        _account_id: &ProviderAccountId,
        authentication_kind: &str,
    ) -> ProviderAccountCapabilities {
        let enabled = authentication_kind == AUTHENTICATION_KIND;
        ProviderAccountCapabilities {
            credential_refresh: false,
            reauthorize: false,
            credential_export: enabled,
            model_catalog_download: false,
            quota_settings_supported: false,
            quota_credits: enabled,
            quota: enabled,
            quota_refresh: enabled,
            quota_forecast: false,
            profile: false,
            subscription: false,
            avatar: false,
            reset_credits: false,
            consume_reset_credit: false,
        }
    }

    fn plan_type_display(&self, plan_type: &str) -> Option<String> {
        Some(crate::credential::plan_display(plan_type))
    }

    fn pricing_catalog(&self) -> ProviderPricingCatalog {
        pricing_catalog()
    }

    fn supported_pricing_bands(&self) -> &'static [&'static str] {
        &["standard", "long_standard"]
    }

    fn evaluate_usage_pricing(
        &self,
        input: &gateway_admin::ports::provider::ProviderUsagePricingInput,
        pricing: Option<&gateway_core::metering::ModelPriceOverride>,
    ) -> Result<Option<gateway_core::metering::CalculatedCostBreakdown>, ProviderAdminError> {
        Ok(crate::billing::calculate(
            &input.upstream_model_id,
            &input.usage,
            pricing,
            SystemTime::now(),
        ))
    }

    fn account_usage_lookback(&self) -> AccountUsageLookback {
        AccountUsageLookback::RollingDay
    }

    async fn account_unavailable(&self, _account_id: &ProviderAccountId) {}

    async fn connection_test_operation(
        &self,
        upstream_model: &UpstreamModelId,
        input_text: &str,
    ) -> Result<Operation, ProviderAdminError> {
        if self
            .catalog
            .protocols_for(upstream_model.as_str())
            .is_none()
            && let Some(api_key) =
                crate::credential::any_subscription_key(self.accounts.as_ref()).await
        {
            let _ = self.catalog.refresh(&api_key).await;
        }
        crate::catalog::connection_test_operation(self.catalog.as_ref(), upstream_model, input_text)
            .map_err(|_| invalid())
    }

    fn dashboard_wire_profile(&self) -> Option<DashboardWireProfile> {
        None
    }

    fn calculated_billing(
        &self,
        _input: &gateway_admin::model::observability::ProviderBillingInput,
    ) -> Result<
        Option<gateway_admin::model::observability::CalculatedBillingBreakdown>,
        ProviderAdminError,
    > {
        Ok(None)
    }

    async fn prepare_import(
        &self,
        command: PrepareCredentialImport,
    ) -> Result<PreparedCredentialImport, ProviderAdminError> {
        Ok(PreparedCredentialImport {
            provider_kind: self.provider_kind.clone(),
            credentials: prepare_accounts(command.document, command.default_outbound_proxy).await?,
        })
    }

    async fn start_authorization(
        &self,
        _pending: gateway_admin::model::provider_credentials::PendingAuthorizationMutation,
    ) -> Result<AuthorizationStarted, ProviderAdminError> {
        Err(ProviderAdminError::new(ProviderAdminErrorKind::Unsupported))
    }

    async fn complete_authorization(
        &self,
        _command: CompleteAuthorization,
    ) -> Result<PreparedAuthorizationCommit, ProviderAdminError> {
        Err(ProviderAdminError::new(ProviderAdminErrorKind::Unsupported))
    }

    async fn prepare_rotation(
        &self,
        command: PrepareCredentialRotation,
    ) -> Result<PreparedCredentialRotation, ProviderAdminError> {
        let account_id =
            ProviderAccountId::new(command.account.id.clone()).map_err(|_| invalid())?;
        let current = self
            .accounts
            .load_current_credential(&account_id)
            .await
            .map_err(|_| invalid())?;
        prepare_rotation(current, command.provider_material).await
    }

    async fn prepare_refresh(
        &self,
        _command: PrepareCredentialRefresh,
    ) -> Result<PreparedCredentialRotation, ProviderAdminError> {
        Err(ProviderAdminError::new(ProviderAdminErrorKind::Unsupported))
    }

    async fn account_configuration(
        &self,
        account_id: &ProviderAccountId,
    ) -> Result<Option<ProviderDocument>, ProviderAdminError> {
        let current = self
            .accounts
            .load_current_credential(account_id)
            .await
            .map_err(|_| invalid())?;
        let material = CredentialMaterial::decode(&current.credential).map_err(|_| invalid())?;
        Ok(Some(ProviderDocument::new(OpaqueProviderData::new(
            material.configuration(),
        ))))
    }

    async fn quota(
        &self,
        request: ProviderQuotaRequest,
    ) -> Result<ProviderQuota, ProviderAdminError> {
        if request.refresh {
            Self::refresh_account_quota(self.accounts.as_ref(), &request.account_id).await
        } else {
            self.read_quota(&request.account_id).await
        }
    }

    async fn models(
        &self,
        account_id: &ProviderAccountId,
        refresh: bool,
    ) -> Result<ProviderModels, ProviderAdminError> {
        if refresh || self.catalog.is_empty() {
            let api_key =
                crate::credential::subscription_key_for(self.accounts.as_ref(), account_id)
                    .await
                    .ok_or_else(unavailable)?;
            self.catalog
                .refresh(&api_key)
                .await
                .map_err(|_| unavailable())?;
        }
        let observed_at = self.catalog.observed_at();
        Ok(ProviderModels {
            models: self
                .catalog
                .model_list()
                .into_iter()
                .filter_map(|(id, name)| {
                    UpstreamModelId::new(id).ok().map(|id| ProviderModel {
                        daybreak: Vec::new(),
                        id,
                        name,
                    })
                })
                .collect(),
            observed_at,
        })
    }

    async fn model_catalog_document(
        &self,
        _account_id: &ProviderAccountId,
    ) -> Result<ProviderModelCatalogDocument, ProviderAdminError> {
        Err(ProviderAdminError::new(ProviderAdminErrorKind::Unsupported))
    }

    async fn export_credentials(
        &self,
        credentials: Vec<ProviderExportCredentialInput>,
    ) -> Result<ProviderExport, ProviderAdminError> {
        let mut account_ids = Vec::new();
        let mut accounts = Vec::new();
        for input in credentials {
            account_ids.push(
                gateway_core::account::ProviderAccountId::new(input.account.id.clone())
                    .map_err(|_| invalid())?,
            );
            let material = CredentialMaterial::decode(&PlaintextCredential::new(
                input.provider_material.into_provider_data().into_inner(),
            ))
            .map_err(|_| invalid())?;
            accounts.push(export_account(&input.account, &material));
        }
        let Value::Object(document) = serde_json::json!({"accounts": accounts}) else {
            return Err(internal());
        };
        Ok(ProviderExport {
            provider_kind: self.provider_kind.clone(),
            account_ids,
            document: ProviderDocument::new(OpaqueProviderData::new(document)),
        })
    }

    async fn subscription(
        &self,
        _account_id: &ProviderAccountId,
    ) -> Result<Option<ProviderSubscription>, ProviderAdminError> {
        Err(ProviderAdminError::new(ProviderAdminErrorKind::Unsupported))
    }
    async fn profile_statistics(
        &self,
        _account_id: &ProviderAccountId,
    ) -> Result<ProviderProfileStatistics, ProviderAdminError> {
        Err(ProviderAdminError::new(ProviderAdminErrorKind::Unsupported))
    }
    async fn profile_avatar(
        &self,
        _account_id: &ProviderAccountId,
    ) -> Result<ProviderProfileAvatar, ProviderAdminError> {
        Err(ProviderAdminError::new(ProviderAdminErrorKind::Unsupported))
    }
    async fn reset_credits(
        &self,
        _account_id: &ProviderAccountId,
    ) -> Result<ProviderResetCredits, ProviderAdminError> {
        Err(ProviderAdminError::new(ProviderAdminErrorKind::Unsupported))
    }
    async fn consume_reset_credit(
        &self,
        _command: ConsumeProviderResetCredit,
    ) -> Result<ProviderResetCreditResult, ProviderAdminError> {
        Err(ProviderAdminError::new(ProviderAdminErrorKind::Unsupported))
    }
}

impl CommandCodeAdmin {
    async fn read_quota(
        &self,
        account_id: &ProviderAccountId,
    ) -> Result<ProviderQuota, ProviderAdminError> {
        let Some(observation) = Self::stored_quota(self.accounts.as_ref(), account_id).await?
        else {
            return Ok(ProviderQuota::default());
        };
        Ok(project_observation(&observation))
    }

    async fn stored_quota(
        accounts: &dyn ProviderAccountStore,
        account_id: &ProviderAccountId,
    ) -> Result<Option<QuotaObservation>, ProviderAdminError> {
        Ok(accounts
            .get_quotas(std::slice::from_ref(account_id))
            .await
            .map_err(|_| unavailable())?
            .into_iter()
            .next())
    }

    pub(crate) async fn refresh_account_quota(
        accounts: &dyn ProviderAccountStore,
        account_id: &ProviderAccountId,
    ) -> Result<ProviderQuota, ProviderAdminError> {
        let current = accounts
            .load_current_credential(account_id)
            .await
            .map_err(|_| invalid())?;
        let material = CredentialMaterial::decode(&current.credential).map_err(|_| invalid())?;
        let http = AccountHttp::new(current.account.outbound_proxy().cloned());
        let org = current.account.upstream_account_id().map(str::to_owned);
        let credits_url =
            crate::transport::with_org(&format!("{API_ORIGIN}/v1/billing/credits"), org.as_deref());
        let subscription_url = crate::transport::with_org(
            &format!("{API_ORIGIN}/v1/billing/subscriptions"),
            org.as_deref(),
        );
        let observed_at = SystemTime::now();
        let credits = http
            .get_json(&credits_url, &material.api_key)
            .await
            .map_err(|_| unavailable())?;
        let subscription = http
            .get_json(&subscription_url, &material.api_key)
            .await
            .ok();
        let snapshot = snapshot_from_upstream(&credits, subscription.as_ref());
        let state = snapshot.access_state(observed_at, current.account.auto_use_quota_credits());
        // 缺失额度字段的响应不能解除之前确认的限制
        if state.access() == gateway_core::account::QuotaAccessState::Unknown {
            return Err(unavailable());
        }
        let observation = QuotaObservation {
            merge_base: None,
            quota_pause: None,
            expected_connection: None,
            account_id: account_id.clone(),
            expected_revision: current.account.revision(),
            quota: OpaqueProviderData::new(snapshot_document(&snapshot)),
            plan_type: snapshot.plan_id.clone(),
            observed_at,
            state,
        };
        if accounts
            .compare_and_swap_quota(observation)
            .await
            .map_err(|_| unavailable())?
            == QuotaWriteOutcome::Conflict
        {
            // 并发刷新可能已写入同一凭据的新观测，迟到结果沿用获胜快照
            let latest = Self::stored_quota(accounts, account_id)
                .await?
                .filter(|saved| {
                    saved.expected_revision == current.account.revision()
                        && saved.observed_at >= observed_at
                })
                .ok_or_else(unavailable)?;
            return Ok(project_observation(&latest));
        }
        Ok(project_quota(&snapshot, observed_at.into()))
    }
}

fn project_observation(observation: &QuotaObservation) -> ProviderQuota {
    snapshot_from_document(observation.quota.expose_to_provider())
        .map(|snapshot| project_quota(&snapshot, observation.observed_at.into()))
        .unwrap_or_default()
}

fn snapshot_document(snapshot: &QuotaSnapshot) -> serde_json::Map<String, serde_json::Value> {
    crate::credential::snapshot_document(snapshot)
}

fn export_account(
    account: &gateway_admin::model::accounts::AccountRecord,
    material: &CredentialMaterial,
) -> serde_json::Value {
    serde_json::json!({
        "authenticationKind": AUTHENTICATION_KIND,
        "label": account.name,
        "email": account.email,
        "userId": account.upstream_user_id,
        "accountId": account.upstream_account_id,
        "planType": account.plan_type,
        "credentials": {"schemaVersion": 2, "apiKey": material.api_key},
        "connection": {"allowIndependentRequests": material.allow_independent_requests},
    })
}

fn invalid() -> ProviderAdminError {
    ProviderAdminError::new(ProviderAdminErrorKind::Invalid)
}
fn internal() -> ProviderAdminError {
    ProviderAdminError::new(ProviderAdminErrorKind::Internal)
}
fn unavailable() -> ProviderAdminError {
    ProviderAdminError::new(ProviderAdminErrorKind::Unavailable)
}
