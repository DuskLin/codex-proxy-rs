//! 导入前核验订阅身份，拒绝无订阅和 Go 套餐

use chrono::Utc;
use gateway_admin::model::{
    Revision,
    provider_credentials::{
        CredentialCommitGuard, PreparedCredentialCreate, PreparedCredentialRotation,
        PreparedCredentialRotationFacts, ProviderDocument,
    },
};
use gateway_admin::ports::provider::{ProviderAdminError, ProviderAdminErrorKind};
use gateway_core::account::{
    CredentialState, LoadedCredential, OpaqueProviderData, OutboundProxy, ProviderAccountId,
    ProviderAccountIdentity,
};
use gateway_core::routing::ProviderKind;
use serde_json::Value;
use uuid::Uuid;

use super::super::credential::{CredentialMaterial, parse_import, parse_update, subscription_plan};
use super::super::profile::{API_ORIGIN, AUTHENTICATION_KIND, PROVIDER_NAME};
use super::super::transport::{AccountHttp, with_org};

struct CommitGuard;
impl CredentialCommitGuard for CommitGuard {
    fn finish(self: Box<Self>) {}
}

pub(super) async fn prepare_accounts(
    document: ProviderDocument,
    proxy: Option<OutboundProxy>,
) -> Result<Vec<PreparedCredentialCreate>, ProviderAdminError> {
    let imports = parse_import(serde_json::Value::Object(
        document.into_provider_data().into_inner(),
    ))
    .map_err(|_| invalid())?;
    let mut prepared = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for account in imports {
        let verified = verify_key(&account.material.api_key, proxy.as_ref()).await?;
        let identity = (verified.user_id.clone(), verified.org_id.clone());
        if !seen.insert(identity) {
            prepared.retain(|item: &PreparedCredentialCreate| {
                item.upstream_user_id.as_deref() != Some(verified.user_id.as_str())
                    || item.upstream_account_id.as_deref() != verified.org_id.as_deref()
            });
        }
        prepared.push(create_account(
            account.name,
            account.material,
            verified,
            proxy.clone(),
        )?);
    }
    if prepared.is_empty() {
        return Err(invalid());
    }
    Ok(prepared)
}

pub(super) async fn prepare_rotation(
    current: LoadedCredential,
    document: ProviderDocument,
) -> Result<PreparedCredentialRotation, ProviderAdminError> {
    let old = CredentialMaterial::decode(&current.credential).map_err(|_| invalid())?;
    let update = parse_update(Value::Object(document.into_provider_data().into_inner()))
        .map_err(|_| invalid())?;
    let api_key = update.api_key.unwrap_or_else(|| old.api_key.clone());
    let allow = update
        .allow_independent_requests
        .unwrap_or(old.allow_independent_requests);
    let material = CredentialMaterial::new(api_key, allow).map_err(|_| invalid())?;
    let key_changed = material.api_key != old.api_key;
    let verified = if key_changed {
        Some(verify_key(&material.api_key, current.account.outbound_proxy()).await?)
    } else {
        None
    };
    let facts = rotation_facts(&current, &material, verified, !key_changed, !key_changed)?;
    Ok(PreparedCredentialRotation::new(
        facts,
        Box::new(CommitGuard),
    ))
}

struct VerifiedAccount {
    user_id: String,
    org_id: Option<String>,
    email: Option<String>,
    name: String,
    plan_id: String,
}

async fn verify_key(
    api_key: &str,
    proxy: Option<&OutboundProxy>,
) -> Result<VerifiedAccount, ProviderAdminError> {
    let http = AccountHttp::new(proxy.cloned());
    let whoami = http
        .get_json(&format!("{API_ORIGIN}/v1/whoami?limits=1"), api_key)
        .await
        .map_err(map_failure)?;
    let user = whoami.get("user").cloned().unwrap_or(Value::Null);
    let org = whoami.get("org").cloned().unwrap_or(Value::Null);
    let user_id = text(user.get("id")).ok_or_else(|| {
        public(
            ProviderAdminErrorKind::Invalid,
            "Command Code 账号身份不完整",
        )
    })?;
    let org_id = text(org.get("id"));
    let subscription_url = with_org(
        &format!("{API_ORIGIN}/v1/billing/subscriptions"),
        org_id.as_deref(),
    );
    let subscription = http
        .get_json(&subscription_url, api_key)
        .await
        .map_err(map_failure)?;
    let data = subscription.get("data").cloned().unwrap_or(Value::Null);
    let plan_id = text(data.get("planId")).ok_or_else(|| {
        public(
            ProviderAdminErrorKind::Invalid,
            "该密钥没有可用的 Command Code 订阅",
        )
    })?;
    let status = text(data.get("status")).unwrap_or_default();
    if subscription_plan(&plan_id, &status).is_none() {
        return Err(public(
            ProviderAdminErrorKind::Invalid,
            "该密钥没有可用的 Command Code 订阅",
        ));
    }
    let name = text(user.get("name"))
        .or_else(|| text(user.get("userName")))
        .unwrap_or_else(|| "订阅账号".to_owned());
    Ok(VerifiedAccount {
        user_id,
        org_id,
        email: text(user.get("email")),
        name,
        plan_id,
    })
}

fn create_account(
    requested_name: String,
    material: CredentialMaterial,
    verified: VerifiedAccount,
    proxy: Option<OutboundProxy>,
) -> Result<PreparedCredentialCreate, ProviderAdminError> {
    let name = if requested_name.trim().is_empty() {
        verified.name
    } else {
        requested_name
    };
    Ok(PreparedCredentialCreate {
        preserve_catalog_etag: None,
        model_access: None,
        outbound_proxy: proxy,
        account_id: ProviderAccountId::new(format!("acct_{}", Uuid::now_v7().simple()))
            .map_err(|_| internal())?,
        provider_kind: ProviderKind::new(PROVIDER_NAME).map_err(|_| internal())?,
        name,
        email: verified.email,
        upstream_user_id: Some(verified.user_id),
        upstream_account_id: verified.org_id,
        plan_type: Some(verified.plan_id),
        authentication_kind: AUTHENTICATION_KIND.to_owned(),
        provider_material: ProviderDocument::new(OpaqueProviderData::new(
            material.encode().into_inner(),
        )),
        has_refresh_token: false,
        access_token_expires_at: None,
        next_refresh_at: None,
        enabled: true,
        credential_state: CredentialState::Ready,
        credential_observed_at: Utc::now(),
    })
}

fn rotation_facts(
    current: &LoadedCredential,
    material: &CredentialMaterial,
    verified: Option<VerifiedAccount>,
    preserve_profile: bool,
    preserve_state: bool,
) -> Result<PreparedCredentialRotationFacts, ProviderAdminError> {
    let replacement = verified.as_ref().map(|verified| {
        ProviderAccountIdentity::new(verified.user_id.clone(), verified.org_id.clone())
    });
    Ok(PreparedCredentialRotationFacts {
        account_id: current.account.id().clone(),
        provider_kind: current.account.provider().clone(),
        expected_credential_revision: Revision::new(current.account.revision().get())
            .map_err(|_| internal())?,
        replacement_identity: replacement,
        name: current.account.name().to_owned(),
        email: verified
            .as_ref()
            .and_then(|verified| verified.email.clone())
            .or_else(|| current.account.email().map(str::to_owned)),
        plan_type: verified
            .as_ref()
            .map(|verified| verified.plan_id.clone())
            .or_else(|| current.account.plan_type().map(str::to_owned)),
        preserve_profile,
        preserve_catalog_etag: None,
        preserve_credential_state: preserve_state,
        preserve_access_token_expiry: false,
        provider_material: ProviderDocument::new(OpaqueProviderData::new(
            material.encode().into_inner(),
        )),
        has_refresh_token: false,
        access_token_expires_at: None,
        next_refresh_at: None,
    })
}

fn text(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn map_failure(failure: crate::transport::UpstreamFailure) -> ProviderAdminError {
    match failure.kind {
        gateway_core::error::ProviderErrorKind::Unauthorized => {
            public(ProviderAdminErrorKind::Invalid, "Command Code 密钥无效")
        }
        gateway_core::error::ProviderErrorKind::PermissionDenied => public(
            ProviderAdminErrorKind::Invalid,
            "该密钥没有可用的 Command Code 订阅",
        ),
        _ => public(
            ProviderAdminErrorKind::Unavailable,
            "暂时无法验证 Command Code 订阅",
        ),
    }
}

fn invalid() -> ProviderAdminError {
    ProviderAdminError::new(ProviderAdminErrorKind::Invalid)
}
fn internal() -> ProviderAdminError {
    ProviderAdminError::new(ProviderAdminErrorKind::Internal)
}
fn public(kind: ProviderAdminErrorKind, message: &'static str) -> ProviderAdminError {
    ProviderAdminError::new(kind).with_public_message(message)
}
