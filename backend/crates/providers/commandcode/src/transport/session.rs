//! 识别客户端会话，并在允许时为单次请求生成独立标识

use base64::{Engine as _, engine::general_purpose::STANDARD};
use gateway_core::{
    account::ProviderAccountId,
    policy::ClientApiKeyId,
    provider_ports::{ProviderSessionAffinityKey, ProviderStoreError},
};
use gateway_protocol::{anthropic, openai};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

const SESSION_HEADERS: &[&str] = &[
    "session-id",
    "session_id",
    "x-session-affinity",
    "x-deepseek-harness-session-id",
    "agent-session-id",
    "x-session-id",
    // Zcode 访问 OpenCode Go 时与 x-session-id 同时发送
    "x-opencode-session",
    // Grok Build 的采样客户端把会话放在这个头里
    "x-grok-session-id",
];

/// 官方接受 1 到 256 个可打印 ASCII 字符，排除未赋值占位文本
#[must_use]
pub fn usable_session(value: &str) -> Option<&str> {
    let value = value.trim();
    if value.is_empty()
        || value.len() > 256
        || value.eq_ignore_ascii_case("null")
        || value.eq_ignore_ascii_case("undefined")
        || !value.bytes().all(|byte| (0x20..=0x7e).contains(&byte))
    {
        None
    } else {
        Some(value)
    }
}

#[must_use]
pub fn generated_session_id(request_id: &str) -> String {
    let mut value = format!("cpr-{request_id}");
    value.retain(|symbol| symbol.is_ascii_graphic());
    if value.len() > 256 {
        value.truncate(256);
    }
    if usable_session(&value).is_none() {
        "cpr-independent-request".to_owned()
    } else {
        value
    }
}

#[must_use]
pub fn resolve_session(body: &Map<String, Value>, context: &Map<String, Value>) -> Option<String> {
    resolve_identity(body, context).map(|identity| identity.id)
}

pub(crate) struct SessionIdentity {
    pub(crate) id: String,
    pub(crate) cache_only: bool,
}

impl SessionIdentity {
    /// 同一协议下切换模型时沿用绑定，缓存提示与显式会话独立
    pub(crate) fn affinity_key(
        &self,
        client: &ClientApiKeyId,
        protocol: &str,
    ) -> Result<ProviderSessionAffinityKey, ProviderStoreError> {
        ProviderSessionAffinityKey::try_new(digest(
            b"commandcode-affinity-v1",
            self.cache_only,
            [client.as_str(), protocol, &self.id],
        ))
    }
}

/// 选号前用逻辑会话读绑定，选号后按实际订阅账号隔离上游会话
pub(crate) fn outbound_session_id(
    client: &ClientApiKeyId,
    account: &ProviderAccountId,
    session: &str,
    generated: bool,
) -> String {
    digest(
        b"commandcode-upstream-v1",
        generated,
        [client.as_str(), account.as_str(), session],
    )
}

fn digest(domain: &[u8], variant: bool, fields: [&str; 3]) -> String {
    let mut hash = Sha256::new();
    hash.update(domain);
    hash.update([u8::from(variant)]);
    for field in fields {
        hash.update((field.len() as u64).to_be_bytes());
        hash.update(field.as_bytes());
    }
    hex::encode(hash.finalize())
}

pub(crate) fn resolve_identity(
    body: &Map<String, Value>,
    context: &Map<String, Value>,
) -> Option<SessionIdentity> {
    // 逐项校验，避免空值或占位文本遮住同一请求里的有效会话
    header_text(context, "commandcode-session-id")
        .or_else(|| header_text(context, "x-claude-code-session-id"))
        .or_else(|| {
            context
                .get("session_id")
                .and_then(Value::as_str)
                .and_then(usable_session)
                .map(str::to_owned)
        })
        .or_else(|| valid_id(anthropic::claude_session_id(body, None)))
        .or_else(|| valid_id(openai::codex_account_session_id(body, context)))
        .or_else(|| {
            SESSION_HEADERS
                .iter()
                .find_map(|name| header_text(context, name))
        })
        .map(|id| SessionIdentity {
            id,
            cache_only: false,
        })
        .or_else(|| body_session(body))
}

fn valid_id(value: Option<String>) -> Option<String> {
    value.as_deref().and_then(usable_session).map(str::to_owned)
}

/// Kimi Code 把 `sessionContext.sessionId` 写入缓存键，不发送会话头
fn body_session(body: &Map<String, Value>) -> Option<SessionIdentity> {
    body.get("prompt_cache_key")
        .and_then(Value::as_str)
        .and_then(usable_session)
        .map(|id| SessionIdentity {
            id: id.to_owned(),
            cache_only: true,
        })
        .or_else(|| {
            valid_id(kimi_message_session(body)).map(|id| SessionIdentity {
                id,
                cache_only: false,
            })
        })
}

fn kimi_message_session(body: &Map<String, Value>) -> Option<String> {
    let user_id = body.get("metadata")?.get("user_id")?.as_str()?.trim();
    // Claude 的普通用户标识和 `_session_` 复合身份由专用解析处理，这里只认 Kimi 的会话号
    user_id.starts_with("session_").then(|| user_id.to_owned())
}

fn header_values<'a>(
    context: &'a Map<String, Value>,
    name: &'a str,
) -> impl Iterator<Item = Vec<u8>> + 'a {
    context
        .get("opaque_request_headers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(move |entry| {
            let pair = entry.as_array()?;
            if !pair.first()?.as_str()?.eq_ignore_ascii_case(name) {
                return None;
            }
            STANDARD.decode(pair.get(1)?.as_str()?).ok()
        })
}

fn header_text(context: &Map<String, Value>, name: &str) -> Option<String> {
    header_values(context, name)
        .find_map(|decoded| usable_session(std::str::from_utf8(&decoded).ok()?).map(str::to_owned))
}

/// 同名请求头中只要有显式启用值就按零留存发送
pub(crate) fn requests_zdr(context: &Map<String, Value>) -> bool {
    header_values(context, "x-cmd-zdr").any(|value| value.trim_ascii() == b"1")
}
