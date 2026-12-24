//! 识别客户端会话，并在允许时为单次请求生成独立标识

use base64::{Engine as _, engine::general_purpose::STANDARD};
use gateway_protocol::{anthropic, openai};
use serde_json::{Map, Value};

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
        .or_else(|| body_session(body))
}

fn valid_id(value: Option<String>) -> Option<String> {
    value.as_deref().and_then(usable_session).map(str::to_owned)
}

/// Kimi Code 把 `sessionContext.sessionId` 写入缓存键，不发送会话头
fn body_session(body: &Map<String, Value>) -> Option<String> {
    body.get("prompt_cache_key")
        .and_then(Value::as_str)
        .and_then(usable_session)
        .map(str::to_owned)
        .or_else(|| valid_id(kimi_message_session(body)))
}

fn kimi_message_session(body: &Map<String, Value>) -> Option<String> {
    let user_id = body.get("metadata")?.get("user_id")?.as_str()?.trim();
    // Claude 的普通用户标识和 `_session_` 复合身份由专用解析处理，这里只认 Kimi 的会话号
    user_id.starts_with("session_").then(|| user_id.to_owned())
}

fn header_text(context: &Map<String, Value>, name: &str) -> Option<String> {
    let headers = context.get("opaque_request_headers")?.as_array()?;
    headers.iter().find_map(|entry| {
        let pair = entry.as_array()?;
        if !pair.first()?.as_str()?.eq_ignore_ascii_case(name) {
            return None;
        }
        let decoded = STANDARD.decode(pair.get(1)?.as_str()?).ok()?;
        usable_session(std::str::from_utf8(&decoded).ok()?).map(str::to_owned)
    })
}
