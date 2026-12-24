//! 模型目录只声明实际支持的协议

use provider_commandcode::transport::model_protocols as protocols;

use gateway_protocol::{
    anthropic::ANTHROPIC_PROTOCOL, chat_completions::CHAT_PROTOCOL, openai::OPENAI_PROTOCOL,
};
use serde_json::json;

#[test]
fn maps_supported_endpoints_to_gateway_protocols() {
    let value = json!([
        "/messages",
        "/chat/completions",
        "/responses",
        "/chat/completions"
    ]);
    assert_eq!(
        protocols(Some(&value)),
        vec![ANTHROPIC_PROTOCOL, CHAT_PROTOCOL, OPENAI_PROTOCOL]
    );
    assert!(protocols(None).is_empty());
}
