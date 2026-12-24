//! 基于会话绑定的账号准入，统一处理策略选号、并发等待、租约和版本冲突

use crate::{
    account::{
        AccountAffinity, AccountCandidate, AccountCapacitySnapshot, AccountSelectionContext,
        AccountSelector, PreferredAccountSelection, ProviderAccount, ProviderAccountId,
        RotationStrategy,
    },
    concurrency::{CapacityWait, ConcurrencyQueuePolicy, ConcurrencyWaitQueue, QueueRejection},
    engine::{
        AttemptContext,
        policy::{AccountPolicyError, AccountScheduleOwnership},
    },
    error::{ProviderDiagnostic, ProviderError, ProviderErrorKind as Kind},
    provider_ports::{
        ProviderAccountAdmission, ProviderLeaseAcquisition, ProviderLeaseGuard, ProviderLeasePort,
        ProviderLeaseRequest, ProviderSchedulingLeaseRequest, ProviderSessionAffinityKey,
        ProviderSessionAffinityPort, ProviderSessionAffinityState,
    },
    routing::{ProviderKind, UpstreamModelId},
    upstream::UpstreamSendState,
};
use futures::FutureExt;
use std::time::Duration;

fn unsent(kind: Kind) -> ProviderError {
    ProviderError::new(kind, UpstreamSendState::NotSent)
}
fn unavailable(error: impl Into<crate::error::ErrorSource>) -> ProviderError {
    unsent(Kind::ProviderInfrastructureUnavailable).with_source(error)
}

pub enum AffinityTarget<'a> {
    Session(&'a ProviderSessionAffinityKey),
    CachePreference(&'a ProviderSessionAffinityKey),
}

/// 每次重查由 Provider 返回当前合格账号及与本轮候选对应的私有数据
pub struct AdmissionCandidates<T> {
    pub accounts: Vec<AccountCandidate>,
    pub selection: AccountSelectionContext,
    pub data: T,
}

pub struct AdmittedAccount<T> {
    pub validated: T,
    pub lease: Box<dyn ProviderLeaseGuard>,
    pub capacity: Option<AccountCapacitySnapshot>,
    pub account_switch: bool,
}

pub struct AccountAdmission<'a> {
    pub kind: &'a ProviderKind,
    pub model: &'a UpstreamModelId,
    pub ctx: &'a AttemptContext,
    pub leases: &'a dyn ProviderLeasePort,
    pub waiting: &'a ConcurrencyWaitQueue<ProviderAccountId>,
    pub session_affinity: &'a dyn ProviderSessionAffinityPort,
    pub target: Option<AffinityTarget<'a>>,
}

#[derive(Debug, thiserror::Error)]
enum SelectionError {
    #[error(transparent)]
    Queue(#[from] QueueRejection),
    #[error(transparent)]
    Provider(#[from] ProviderError),
}

impl AccountAdmission<'_> {
    /// 先加载候选，取得租约后再复核凭据，两个步骤都可随绑定冲突重新执行
    pub async fn select<D, T, L, V>(
        &self,
        load: impl Fn(Option<ProviderAccountId>) -> L,
        validate: impl Fn(ProviderAccount, D) -> V,
    ) -> Result<AdmittedAccount<T>, ProviderError>
    where
        L: Future<Output = Result<AdmissionCandidates<D>, ProviderError>>,
        V: Future<Output = Result<T, ProviderError>>,
    {
        let ctx = self.ctx;
        let policy = ctx.account_selection_policy();
        let select = |queue| self.select_with_queue(queue, &load, &validate);
        let result = match select(policy.queue_policy()).await {
            Err(SelectionError::Queue(reason)) if ctx.required_account().is_none() => {
                policy
                    .reselect_after_queue_rejection(
                        reason,
                        ctx.deadline().remaining(),
                        select,
                        |error| match error {
                            SelectionError::Provider(error) => matches!(
                                error.kind(),
                                Kind::NoEligibleAccount | Kind::AccountCapacityUnavailable
                            ),
                            SelectionError::Queue(_) => false,
                        },
                    )
                    .await
            }
            result => result,
        };
        result.map_err(|error| match error {
            SelectionError::Queue(reason) => unsent(reason.provider_kind()),
            SelectionError::Provider(error) => error,
        })
    }

    async fn select_with_queue<D, T, L, V>(
        &self,
        queue: ConcurrencyQueuePolicy,
        load: &impl Fn(Option<ProviderAccountId>) -> L,
        validate: &impl Fn(ProviderAccount, D) -> V,
    ) -> Result<AdmittedAccount<T>, SelectionError>
    where
        L: Future<Output = Result<AdmissionCandidates<D>, ProviderError>>,
        V: Future<Output = Result<T, ProviderError>>,
    {
        let ctx = self.ctx;
        let model = self.model;
        let (affinity_key, cache_only) = match self.target {
            Some(AffinityTarget::Session(key)) => (Some(key), false),
            Some(AffinityTarget::CachePreference(key)) => (Some(key), true),
            None => (None, false),
        };
        let mut waiting = CapacityWait::new(
            self.waiting,
            queue,
            ctx.deadline().at(),
            ctx.concurrency_wait_budget(),
        )
        .with_periodic_recheck(ctx.required_account().is_none());
        'refresh: loop {
            if ctx.cancellation().is_cancelled() {
                return Err(unsent(Kind::Cancelled).into());
            }
            if ctx.deadline().is_elapsed() {
                return Err(unsent(Kind::Timeout).into());
            }
            let affinity = match affinity_key.filter(|_| !ctx.is_diagnostic_required_account()) {
                Some(key) => Some(ProviderSessionAffinityState::new(
                    key,
                    self.session_affinity
                        .load(self.kind, key)
                        .await
                        .map_err(unavailable)?,
                    if cache_only {
                        ctx.account_selection_policy()
                            .with_account_affinity(AccountAffinity::Preferred)
                    } else {
                        ctx.account_selection_policy()
                    },
                )),
                None => None,
            };

            let bound = affinity
                .as_ref()
                .and_then(ProviderSessionAffinityState::bound_account)
                .filter(|_| !cache_only);
            let AdmissionCandidates {
                accounts,
                mut selection,
                data,
            } = load(bound.cloned()).await?;
            if let Some(affinity) = &affinity {
                affinity.apply_preference(&mut selection);
            }
            for candidate in &accounts {
                if !waiting.can_try(candidate.account.id()) {
                    selection
                        .busy_accounts
                        .insert(candidate.account.id().clone());
                }
            }
            selection.prefer_retained_shift_owner(&accounts);
            let binding_eligible = affinity
                .as_ref()
                .is_some_and(|affinity| affinity.binding_eligible(&accounts, &selection));
            // 分配游标只读，排队重查和亲和命中不消耗新分配的位置
            let assignment_cursor = if selection.policy.strategy() == RotationStrategy::RoundRobin
                && ctx.required_account().is_none()
            {
                let cursor = self
                    .session_affinity
                    .round_robin_cursor(self.kind, ctx.client_api_key_ref())
                    .await
                    .map_err(unavailable)?;
                selection.round_robin_cursor = cursor;
                Some(cursor)
            } else {
                None
            };
            let excluded = std::mem::take(&mut selection.excluded_accounts);
            let mut retry_after: Option<Duration> = None;
            loop {
                // 每次策略求值都从相同的授权、冷却和重试排除集合开始
                selection.excluded_accounts.clone_from(&excluded);
                let selected = ctx
                    .select_account(
                        self.kind,
                        Some(model.as_str()),
                        &accounts,
                        &mut selection,
                        AccountScheduleOwnership {
                            bound_account: bound,
                            pinned_account: ctx.required_account(),
                            ..Default::default()
                        },
                    )
                    .await;
                let choice = match selected {
                    Ok(Some(selected)) => {
                        if !selected.is_policy_choice()
                            && ctx.required_account().is_none()
                            && affinity
                                .as_ref()
                                .and_then(|affinity| {
                                    affinity.wait_account(
                                        &accounts,
                                        &selection,
                                        queue.max_waiting > 0,
                                    )
                                })
                                .is_some_and(|bound| bound != selected.candidate().account.id())
                        {
                            break;
                        }
                        selected
                    }
                    Ok(None) => break,
                    Err(AccountPolicyError::StaleCandidate) => continue 'refresh,
                    Err(AccountPolicyError::Filtered) => {
                        return Err(unsent(Kind::RequestPolicyDenied)
                            .with_diagnostic(
                                ProviderDiagnostic::new(AccountPolicyError::Filtered.to_string())
                                    .with_classification(
                                        "account_selection",
                                        "account_policy_filtered",
                                    ),
                            )
                            .into());
                    }
                    Err(AccountPolicyError::Rejected) => {
                        return Err(unsent(Kind::RequestPolicyDenied).into());
                    }
                    Err(AccountPolicyError::Fault) => {
                        return Err(unsent(Kind::ProviderInfrastructureUnavailable).into());
                    }
                };
                let candidate = choice.candidate();
                let account = &candidate.account;
                let acquire = ProviderSchedulingLeaseRequest::new(
                    self.kind.clone(),
                    account.id().clone(),
                    account.revision(),
                    selection.concurrency_limit(candidate),
                    ctx.deadline(),
                )
                .with_metadata(ctx.lease_metadata())
                .with_cancellation(ctx.cancellation().clone());
                match self
                    .leases
                    .try_acquire(ProviderLeaseRequest::Scheduling(acquire))
                    .await
                    .map_err(unavailable)?
                {
                    ProviderLeaseAcquisition::Acquired(lease) => {
                        let capacity = AccountSelector
                            .capacity_snapshot(&accounts, &selection)
                            .map(AccountCapacitySnapshot::with_acquired_request);
                        // 在认领迁移前保留原绑定事实，临时分流也按实际出站账号判断
                        let account_switch = affinity
                            .as_ref()
                            .and_then(ProviderSessionAffinityState::bound_account)
                            .is_some_and(|bound| bound != account.id())
                            || ctx
                                .account_state_owner()
                                .is_some_and(|owner| !owner.matches(self.kind, account.id()));

                        let validated = validate(account.clone(), data).await?;
                        let claim = affinity.as_ref().map(|affinity| {
                            affinity.claim(
                                account.id(),
                                binding_eligible,
                                ctx.required_account().is_some(),
                            )
                        });
                        // 保留主绑定的临时分流、亲和命中和插件显式选号均不占轮询位置
                        let admission = match assignment_cursor {
                            Some(cursor)
                                if !choice.is_policy_choice()
                                    && choice.preferred() != PreferredAccountSelection::Hit
                                    && claim.is_none_or(|claim| claim.account == account.id()) =>
                            {
                                Some(ProviderAccountAdmission::RoundRobin {
                                    client_key: ctx.client_api_key_ref(),
                                    cursor,
                                    session: claim,
                                })
                            }
                            _ => claim.map(ProviderAccountAdmission::Session),
                        };
                        if let Some(admission) = admission
                            && !self
                                .session_affinity
                                .admit_account(self.kind, admission)
                                .await
                                .map_err(unavailable)?
                        {
                            lease.release().await.map_err(unavailable)?;

                            // 竞争者可能仍在同一个执行器上运行，让出一次调度机会
                            futures_timer::Delay::new(Duration::ZERO).await;
                            continue 'refresh;
                        }

                        return Ok(AdmittedAccount {
                            validated,
                            capacity,
                            lease,
                            account_switch,
                        });
                    }
                    ProviderLeaseAcquisition::Busy { retry_after: delay } => {
                        if let Some(delay) = delay {
                            retry_after =
                                Some(retry_after.map_or(delay, |current| current.min(delay)));
                        }
                        selection.busy_accounts.insert(account.id().clone());
                    }
                }
            }
            let mut keys = AccountSelector.wait_candidates(&accounts, &selection);
            if ctx.required_account().is_none()
                && let Some(bound) = affinity.as_ref().and_then(|affinity| {
                    affinity.wait_account(&accounts, &selection, queue.max_waiting > 0)
                })
            {
                keys.retain(|account| account == bound);
            }
            if keys.is_empty() {
                return Err(unsent(Kind::NoEligibleAccount).into());
            }
            if queue.max_waiting == 0 || ctx.is_diagnostic_required_account() {
                let mut error = unsent(Kind::AccountCapacityUnavailable);
                if let Some(delay) = retry_after {
                    error = error.with_retry_after(delay);
                }
                return Err(error.into());
            }

            futures::select_biased! {
                () = ctx.cancellation().cancelled().fuse() => return Err(unsent(Kind::Cancelled).into()),
                result = AccountSelector.wait_for_capacity(&mut waiting, &keys, &accounts, &selection).fuse() => result?,
            }
        }
    }
}
