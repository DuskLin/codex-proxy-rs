//! 协调 Antigravity 账号选择、并发排队和租约，取得租约后复核凭据

use super::{AntigravityProvider, candidates::CandidatePool};
use crate::{credential::Authentication, transport::unsent};
use gateway_admin::model::provider_credentials::resolve_observed_plan;
use gateway_core::{
    account::{AccountCapacitySnapshot, AccountHistorySnapshot, ProviderAccount},
    engine::{
        AttemptContext,
        account_admission::{AccountAdmission, AdmissionCandidates, AffinityTarget},
    },
    error::{ProviderError, ProviderErrorKind as Kind},
    provider_ports::{ProviderLeaseGuard, ProviderSessionAffinityKey},
    routing::UpstreamModelId,
};
pub(super) struct SelectedAccount {
    pub(super) route: Option<crate::transport::Route>,
    pub(super) reasoning_effort: Option<String>,
    pub(super) account: ProviderAccount,
    pub(super) capacity: Option<AccountCapacitySnapshot>,
    pub(super) material: Authentication,
    pub(super) snapshot: AccountHistorySnapshot,
    pub(super) lease: Box<dyn ProviderLeaseGuard>,
    pub(super) account_switch: bool,
}

impl AntigravityProvider {
    pub(super) async fn select_account(
        &self,
        model: &UpstreamModelId,
        ctx: &AttemptContext,
        affinity_key: Option<&ProviderSessionAffinityKey>,
        search: bool,
        method: &'static str,
    ) -> Result<SelectedAccount, ProviderError> {
        let admitted = AccountAdmission {
            kind: &self.kind,
            model,
            ctx,
            leases: self.leases.as_ref(),
            waiting: &self.waiting,
            session_affinity: self.session_affinity.as_ref(),
            target: affinity_key.map(AffinityTarget::Session),
        }
        .select(
            |bound| async move {
                let CandidatePool {
                    accounts,
                    selection,
                    quotas,
                    models,
                } = self
                    .load_candidates(model, ctx, search, method, bound.as_ref())
                    .await?;
                Ok(AdmissionCandidates {
                    accounts,
                    selection,
                    data: (quotas, models),
                })
            },
            |account, (mut quotas, mut models)| async move {
                let (current, material) = self.load_selected(&account, ctx).await?;
                let mut snapshot = AccountHistorySnapshot::from_account(&current);
                if let Some(quota) = quotas.remove(account.id()) {
                    snapshot.plan_type_display_snapshot = resolve_observed_plan(
                        &mut snapshot.plan_type_snapshot,
                        quota.plan_type.as_deref(),
                        quota.plan_display.as_deref(),
                    )
                    .map(str::to_owned);
                }
                let model = models
                    .remove(account.id())
                    .ok_or_else(|| unsent(Kind::NoEligibleAccount))?;

                Ok((current, material, snapshot, model))
            },
        )
        .await?;
        let (account, material, snapshot, model) = admitted.validated;
        Ok(SelectedAccount {
            account,
            material,
            snapshot,
            route: model.route,
            reasoning_effort: model.reasoning_effort,
            capacity: admitted.capacity,
            lease: admitted.lease,
            account_switch: admitted.account_switch,
        })
    }
    async fn load_selected(
        &self,
        account: &ProviderAccount,
        ctx: &AttemptContext,
    ) -> Result<(ProviderAccount, Authentication), ProviderError> {
        let current = self
            .credentials
            .current(account.id())
            .await
            .map_err(super::unavailable)?;
        if current.account.revision() != account.revision()
            || ctx.excludes_proxy(current.account.outbound_proxy())
        {
            return Err(unsent(Kind::NoEligibleAccount));
        }
        let material = self.credentials.authentication(&current)?;
        Ok((current.account, material))
    }
}
