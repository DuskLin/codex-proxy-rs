//! 按各协议的实际输出记录首字，忽略角色、心跳、空增量和计量帧

use gateway_core::event::ProviderResponseTimings;
use gateway_protocol::{
    anthropic::ANTHROPIC_PROTOCOL, chat_completions::CHAT_PROTOCOL, openai::OPENAI_PROTOCOL,
};
use serde_json::Value;

pub(super) fn observe(
    timings: &mut ProviderResponseTimings,
    protocol: &str,
    value: &Value,
    kind: Option<&str>,
    elapsed: u64,
) {
    timings.first_event_ms.get_or_insert(elapsed);
    if timings.first_text_ms.is_some() && timings.first_reasoning_ms.is_some() {
        return;
    }
    let mut text = false;
    let mut reasoning = false;
    let mut tool = false;
    match protocol {
        CHAT_PROTOCOL => {
            let Some(message) = value
                .pointer("/choices/0/delta")
                .or_else(|| value.pointer("/choices/0/message"))
            else {
                return;
            };
            text = nonempty(&message["content"]) || nonempty(&message["refusal"]);
            reasoning = nonempty(&message["reasoning_content"]) || nonempty(&message["reasoning"]);
            tool = function_output(&message["function_call"])
                || message["tool_calls"].as_array().is_some_and(|calls| {
                    calls.iter().any(|call| function_output(&call["function"]))
                });
        }
        OPENAI_PROTOCOL => {
            if nonempty(&value["delta"]) {
                match kind {
                    Some("response.output_text.delta" | "response.refusal.delta") => text = true,
                    Some(
                        "response.reasoning_summary_text.delta" | "response.reasoning_text.delta",
                    ) => reasoning = true,
                    Some(
                        "response.function_call_arguments.delta"
                        | "response.custom_tool_call_input.delta",
                    ) => tool = true,
                    _ => {}
                }
            }
            let items = value
                .get("item")
                .into_iter()
                .chain(value["output"].as_array().into_iter().flatten());
            for item in items {
                match item["type"].as_str() {
                    Some("message") => {
                        text |= item["content"].as_array().is_some_and(|parts| {
                            parts
                                .iter()
                                .any(|part| nonempty(&part["text"]) || nonempty(&part["refusal"]))
                        })
                    }
                    Some("reasoning") => {
                        reasoning |= item["summary"]
                            .as_array()
                            .is_some_and(|parts| parts.iter().any(|part| nonempty(&part["text"])))
                    }
                    Some("function_call" | "custom_tool_call") => {
                        tool |= function_output(item) || nonempty(&item["input"])
                    }
                    _ => {}
                }
            }
        }
        ANTHROPIC_PROTOCOL => {
            let blocks = value
                .get("delta")
                .into_iter()
                .chain(value.get("content_block"))
                .chain(value["content"].as_array().into_iter().flatten());
            for block in blocks {
                match block["type"].as_str() {
                    Some("text" | "text_delta") => text |= nonempty(&block["text"]),
                    Some("thinking" | "thinking_delta") => {
                        reasoning |= nonempty(&block["thinking"])
                    }
                    Some("tool_use" | "server_tool_use") => tool |= nonempty(&block["name"]),
                    Some("input_json_delta") => tool |= nonempty(&block["partial_json"]),
                    _ => {}
                }
            }
        }
        _ => return,
    }
    if text {
        timings.first_text_ms.get_or_insert(elapsed);
    }
    if reasoning {
        timings.first_reasoning_ms.get_or_insert(elapsed);
    }
    if text || reasoning || tool {
        timings.first_token_ms.get_or_insert(elapsed);
    }
}

fn nonempty(value: &Value) -> bool {
    value.as_str().is_some_and(|s| !s.is_empty())
}

fn function_output(value: &Value) -> bool {
    nonempty(&value["name"]) || nonempty(&value["arguments"])
}
