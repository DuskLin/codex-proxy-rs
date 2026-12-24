//! 从 Provider API 的模型条目识别可用端点

use gateway_protocol::{
    anthropic::ANTHROPIC_PROTOCOL, chat_completions::CHAT_PROTOCOL, openai::OPENAI_PROTOCOL,
};
use serde_json::Value;

#[must_use]
pub fn model_protocols(value: Option<&Value>) -> Vec<&'static str> {
    let Some(endpoints) = value.and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut protocols = Vec::new();
    for endpoint in endpoints {
        let Some(endpoint) = endpoint.as_str() else {
            continue;
        };
        let protocol = match endpoint.trim_start_matches('/') {
            "chat/completions" => Some(CHAT_PROTOCOL),
            "responses" => Some(OPENAI_PROTOCOL),
            "messages" => Some(ANTHROPIC_PROTOCOL),
            _ => None,
        };
        if let Some(protocol) = protocol
            && !protocols.contains(&protocol)
        {
            protocols.push(protocol);
        }
    }
    protocols
}
