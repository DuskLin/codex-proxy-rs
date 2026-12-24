//! 从已保存账号读取订阅密钥

use gateway_core::account::{ProviderAccountId, ProviderAccountStore};
use gateway_core::routing::ProviderKind;

use super::CredentialMaterial;
use crate::profile::PROVIDER_NAME;

pub(crate) async fn subscription_key_for(
    accounts: &dyn ProviderAccountStore,
    account_id: &ProviderAccountId,
) -> Option<String> {
    let current = accounts.load_current_credential(account_id).await.ok()?;
    let material = CredentialMaterial::decode(&current.credential).ok()?;
    Some(material.api_key).filter(|key| !key.is_empty())
}

pub(crate) async fn any_subscription_key(accounts: &dyn ProviderAccountStore) -> Option<String> {
    let accounts_list = accounts
        .list_for_provider(provider_kind(), false)
        .await
        .ok()?;
    for account in accounts_list {
        if let Some(api_key) = subscription_key_for(accounts, account.id()).await {
            return Some(api_key);
        }
    }
    None
}

fn provider_kind() -> &'static ProviderKind {
    use std::sync::OnceLock;
    static KIND: OnceLock<ProviderKind> = OnceLock::new();
    KIND.get_or_init(|| ProviderKind::new(PROVIDER_NAME).expect("provider"))
}
