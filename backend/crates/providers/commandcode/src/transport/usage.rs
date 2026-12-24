//! 归一化每次响应的累计用量，Messages 的普通输入量不包含缓存

use gateway_core::metering::Usage;
use gateway_protocol::{
    anthropic::{ANTHROPIC_PROTOCOL, MessageUsage},
    openai::events::{billable_usage_is_complete, extract_usage},
};
use serde_json::Value;

#[derive(Default)]
pub(super) struct ResponseUsage {
    messages: MessageUsage,
    pub(super) tokens: Usage,
    pub(super) billable: bool,
}

impl ResponseUsage {
    pub(super) fn observe(
        &mut self,
        protocol: &str,
        envelope: &Value,
        kind: Option<&str>,
    ) -> Option<Usage> {
        let raw = envelope.get("usage").filter(|usage| usage.is_object())?;
        if protocol == ANTHROPIC_PROTOCOL {
            self.messages.merge(raw);
            self.tokens.input_tokens = self.messages.total_input_tokens();
            self.tokens.output_tokens = self.messages.output_tokens;
            self.tokens.cached_input_tokens = self.messages.cache_read_input_tokens;
            self.tokens.cache_write_input_tokens = self.messages.cache_creation_input_tokens;
            // message_start 的输出只是初始计数，不能代替结束用量
            self.billable = kind != Some("message_start")
                && self.tokens.input_tokens.is_some()
                && raw["output_tokens"].is_u64();
        } else {
            let parsed = extract_usage(envelope)?;
            let reported = |fields: &[&str], count| {
                fields
                    .iter()
                    .any(|name| raw.pointer(name).is_some_and(Value::is_u64))
                    .then_some(count)
            };
            self.tokens.merge(&Usage {
                input_tokens: reported(&["/input_tokens", "/prompt_tokens"], parsed.input_tokens),
                output_tokens: reported(
                    &["/output_tokens", "/completion_tokens"],
                    parsed.output_tokens,
                ),
                cached_input_tokens: reported(
                    &[
                        "/input_tokens_details/cached_tokens",
                        "/prompt_tokens_details/cached_tokens",
                        "/cached_tokens",
                    ],
                    parsed.cached_input_tokens,
                )
                .or_else(|| raw["cache_read_input_tokens"].as_u64()),
                cache_write_input_tokens: reported(
                    &[
                        "/input_tokens_details/cache_write_tokens",
                        "/prompt_tokens_details/cache_write_tokens",
                        "/cache_write_tokens",
                    ],
                    parsed.cache_write_input_tokens,
                )
                .or_else(|| raw["cache_creation_input_tokens"].as_u64()),
                reasoning_output_tokens: reported(
                    &[
                        "/output_tokens_details/reasoning_tokens",
                        "/completion_tokens_details/reasoning_tokens",
                        "/reasoning_tokens",
                    ],
                    parsed.reasoning_output_tokens,
                ),
                total_tokens: raw["total_tokens"].as_u64(),
                ..Usage::new()
            });
            self.billable = billable_usage_is_complete(envelope, parsed)
                && parsed.image_input_tokens == 0
                && parsed.image_output_tokens == 0;
        }
        Some(self.tokens.clone())
    }
}
