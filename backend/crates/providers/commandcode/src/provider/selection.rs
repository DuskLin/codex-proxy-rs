//! 按客户端会话选择订阅账号，等待并发并在发送前认领绑定

use super::{CommandCodeProvider, provider_error as unsent};
use crate::{
    credential::{CredentialMaterial, snapshot_from_document},
    profile::AUTHENTICATION_KIND,
    transport::{generated_session_id, outbound_session_id, requests_zdr, resolve_identity},
};
use gateway_core::{
    account::{
        AccountCandidate, AccountSelectionContext, CredentialState, ProviderAccount,
        ProviderAccountId,
    },
    engine::{
        AttemptContext,
        account_admission::{AccountAdmission, AdmissionCandidates, AffinityTarget},
        provider::ProviderSelectionObservation,
    },
    error::{ProviderError, ProviderErrorKind as Kind},
    operation::Operation,
    provider_ports::{
        ProviderConcurrencyPool, ProviderCooldownScope, ProviderLeaseGuard,
        session_migration_blocked,
    },
    routing::{ProviderKind, UpstreamModelId},
};
use std::{collections::BTreeMap, time::SystemTime};

pub(super) struct SelectedRequest {
    pub(super) observation: ProviderSelectionObservation,
    pub(super) account: ProviderAccount,
    pub(super) api_key: String,
    pub(super) session_id: String,
    pub(super) zdr: bool,
    pub(super) independent: bool,
    pub(super) lease: Box<dyn ProviderLeaseGuard>,
}

fn unavailable(error: impl Into<gateway_core::error::ErrorSource>) -> ProviderError {
    unsent(Kind::ProviderInfrastructureUnavailable).with_source(error)
}

impl CommandCodeProvider {
    pub(super) async fn select(
        &self,
        operation: &Operation,
        model: &UpstreamModelId,
        kind: &ProviderKind,
        ctx: &AttemptContext,
    ) -> Result<SelectedRequest, ProviderError> {
        let Operation::Generate(generate) = operation else {
            return Err(unsent(Kind::Unsupported));
        };
        let started = std::time::Instant::now();
        let payload = generate.protocol_payload();
        let inbound = resolve_identity(payload.body(), payload.context());
        let key = inbound
            .as_ref()
            .filter(|_| !ctx.is_diagnostic_required_account())
            .map(|session| session.affinity_key(ctx.client_api_key_ref(), payload.protocol()))
            .transpose()
            .map_err(unavailable)?;
        let independent = inbound.is_none() && !ctx.is_diagnostic_required_account();
        let admitted = AccountAdmission {
            kind,
            model,
            ctx,
            leases: self.leases.as_ref(),
            waiting: &self.waiting,
            session_affinity: self.session_affinity.as_ref(),
            target: key.as_ref().map(|key| {
                if inbound.as_ref().is_some_and(|session| session.cache_only) {
                    AffinityTarget::CachePreference(key)
                } else {
                    AffinityTarget::Session(key)
                }
            }),
        }
        .select(
            |bound| async move {
                self.candidates(ctx, kind, model, bound.as_ref(), independent)
                    .await
            },
            |account, ()| async move {
                let current = self
                    .accounts
                    .load_current_credential(account.id())
                    .await
                    .map_err(unavailable)?;
                if current.account.revision() != account.revision()
                    || !account_matches(&current.account, model, ctx)
                {
                    return Err(unsent(Kind::NoEligibleAccount));
                }
                if !ctx.is_diagnostic_required_account()
                    && current.account.quota().is_exhausted_at(SystemTime::now())
                {
                    return Err(unsent(Kind::QuotaExhausted));
                }
                let material = CredentialMaterial::decode(&current.credential)
                    .map_err(|_| unsent(Kind::NoEligibleAccount))?;
                if independent && !material.allow_independent_requests {
                    return Err(unsent(Kind::SessionPolicyRestricted));
                }
                Ok((current.account, material.api_key))
            },
        )
        .await?;
        let (account, api_key) = admitted.validated;
        let generated = inbound.is_none();
        let session = inbound.map_or_else(
            || generated_session_id(ctx.request_id().as_str()),
            |identity| identity.id,
        );
        let session_id =
            outbound_session_id(ctx.client_api_key_ref(), account.id(), &session, generated);
        Ok(SelectedRequest {
            observation: ProviderSelectionObservation::new(
                u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                admitted.capacity,
            ),
            account,
            api_key,
            session_id,
            zdr: requests_zdr(payload.context()),
            independent,
            lease: admitted.lease,
        })
    }

    async fn candidates(
        &self,
        ctx: &AttemptContext,
        kind: &ProviderKind,
        model: &UpstreamModelId,
        bound: Option<&ProviderAccountId>,
        independent: bool,
    ) -> Result<AdmissionCandidates<()>, ProviderError> {
        let diagnostic = ctx.is_diagnostic_required_account();
        let store = self.accounts.as_ref();
        let accounts = store
            .list_for_provider(kind, diagnostic)
            .await
            .map_err(unavailable)?;
        if session_migration_blocked(
            ctx.account_selection_policy(),
            kind,
            bound,
            &accounts,
            store,
        )
        .await
        .map_err(unavailable)?
        {
            return Err(ProviderError::session_migration_blocked());
        }
        let mut eligible = Vec::new();
        let mut blocked_by_session = false;
        for account in accounts {
            if !account_matches(&account, model, ctx) {
                continue;
            }
            let current = store
                .load_current_credential(account.id())
                .await
                .map_err(unavailable)?;
            let Ok(material) = CredentialMaterial::decode(&current.credential) else {
                continue;
            };
            if independent && !material.allow_independent_requests {
                blocked_by_session = true;
                continue;
            }
            if account_matches(&current.account, model, ctx) {
                eligible.push(current.account);
            }
        }
        if eligible.is_empty() {
            return Err(unsent(if blocked_by_session {
                Kind::SessionPolicyRestricted
            } else {
                Kind::NoEligibleAccount
            }));
        }
        let ids: Vec<_> = eligible.iter().map(|a| a.id().clone()).collect();
        let scheduling = self
            .leases
            .load_state(
                ctx.client_api_key_ref(),
                kind,
                &ids,
                ProviderConcurrencyPool::Shared,
            )
            .await
            .map_err(unavailable)?;
        let mut candidates = Vec::with_capacity(eligible.len());
        let mut quotas = BTreeMap::new();
        let mut cooldowns = BTreeMap::new();
        let now = SystemTime::now();
        if !diagnostic {
            let scope = ProviderCooldownScope::upstream_model(model.clone());
            let (observations, local, scoped) = tokio::join!(
                store.get_quotas(&ids),
                self.cooldowns.read_many(&ids),
                self.cooldowns.read_scoped_many(&ids, &scope)
            );
            for observation in observations.map_err(unavailable)? {
                quotas.insert(observation.account_id.clone(), observation);
            }
            for ((account, local), scoped) in eligible.iter().zip(local).zip(scoped) {
                let revision = account.revision();
                let local = local.map_err(unavailable)?.filter(|c| {
                    c.credential_revision() == revision && c.scheduling_state().is_active(now)
                });
                let scoped = scoped
                    .map_err(unavailable)?
                    .filter(|c| c.credential_revision() == revision && c.until() > now);
                if let Some(until) = local.map(|c| c.until()).max(scoped.map(|c| c.until())) {
                    cooldowns.insert(account.id().clone(), until);
                }
            }
        }
        for account in eligible {
            if cooldowns.contains_key(account.id()) {
                continue;
            }
            let mut signals = scheduling
                .signals()
                .get(account.id())
                .cloned()
                .ok_or_else(|| unsent(Kind::ProviderInfrastructureUnavailable))?;
            if !diagnostic && account.quota().is_exhausted_at(now) {
                continue;
            }
            if let Some(observation) = quotas.get(account.id())
                && observation.expected_revision == account.revision()
                && let Some(snapshot) =
                    snapshot_from_document(observation.quota.expose_to_provider())
            {
                // 旧版本只写入了额度文档，重新判断仍处于有效窗口的限制
                if snapshot
                    .access_state(observation.observed_at, account.auto_use_quota_credits())
                    .is_exhausted_at(now)
                {
                    continue;
                }
                signals = signals
                    .with_provider_quota(snapshot.scheduling_signals(observation.observed_at, now));
            }
            candidates.push(AccountCandidate {
                account,
                signals,
                inherited_concurrency: None,
                planned_weekly_reset: None,
            });
        }
        if candidates.is_empty() {
            if let Some(until) = cooldowns.values().min() {
                return Err(unsent(Kind::RateLimited)
                    .with_retry_after(until.duration_since(now).unwrap_or_default()));
            }
            return Err(unsent(Kind::AccountPoolQuotaExhausted));
        }
        let selection = AccountSelectionContext {
            policy: ctx.account_selection_policy(),
            now,
            excluded_accounts: ctx.excluded_accounts().clone(),
            busy_accounts: Default::default(),
            preferred_account: ctx.required_account().cloned(),
            bound_session_account: bound.cloned(),
            preferred_account_overrides_weight: false,
            round_robin_cursor: scheduling.round_robin_cursor(),
            eligibility: ctx.account_eligibility(),
            account_scope: ctx.account_scope().cloned(),
            reserved_concurrency: 0,
        };
        Ok(AdmissionCandidates {
            accounts: candidates,
            selection,
            data: (),
        })
    }
}

fn account_matches(
    account: &ProviderAccount,
    model: &UpstreamModelId,
    context: &AttemptContext,
) -> bool {
    if account.authentication_kind() != AUTHENTICATION_KIND {
        return false;
    }
    if let Some(required) = context.required_account()
        && required != account.id()
    {
        return false;
    }
    if context.excluded_accounts().contains(account.id()) {
        return false;
    }
    if !context.is_diagnostic_required_account() {
        if context.excludes_proxy(account.outbound_proxy()) {
            return false;
        }
        if !account.enabled() || account.credential_state() != CredentialState::Ready {
            return false;
        }
        if !account.model_access().allows(model.as_str()) {
            return false;
        }
        if let Some(scope) = context.account_scope()
            && (!scope.allows(account.id()) || !scope.allows_model(account.id(), model.as_str()))
        {
            return false;
        }
    }
    true
}
