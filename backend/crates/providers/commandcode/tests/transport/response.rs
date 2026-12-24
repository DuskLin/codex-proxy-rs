//! 原生 Chat、Responses、Messages 响应生命周期、计时和计费

use bytes::Bytes;
use chrono::{DateTime, Utc};
use gateway_core::{
    event::{EventSequenceValidator, GatewayEvent, ProviderEvent, ProviderResponseObservation},
    metering::ModelPriceOverride,
    upstream::UpstreamTransport,
};
use gateway_protocol::{
    anthropic::ANTHROPIC_PROTOCOL, chat_completions::CHAT_PROTOCOL, openai::OPENAI_PROTOCOL,
};
use provider_commandcode::transport::ResponseDecoder;
use serde_json::json;
use std::time::{Duration, Instant, SystemTime};

const MODEL: &str = "deepseek/deepseek-v4.1-flash";
const DOCUMENT: &[u8] = br#"{ "id":"chatcmpl-1", "object":"chat.completion", "created":1, "model":"upstream-alias", "choices":[{"index":0,"message":{"role":"assistant","content":"hi"},"finish_reason":"stop"}],"usage":{"prompt_tokens":1000,"prompt_tokens_details":{"cached_tokens":800},"completion_tokens":100,"completion_tokens_details":{"reasoning_tokens":50},"total_tokens":1100},"extension":true }"#;

fn time(value: &str) -> SystemTime {
    value.parse::<DateTime<Utc>>().unwrap().into()
}

fn decoder(protocol: &str, model: &str, requested: SystemTime) -> ResponseDecoder {
    ResponseDecoder::new(
        protocol,
        model,
        Instant::now() - Duration::from_millis(50),
        requested,
        None,
        ProviderResponseObservation::new(UpstreamTransport::new("http_sse").unwrap())
            .with_status_code(200),
    )
}

fn default_decoder(protocol: &str) -> ResponseDecoder {
    decoder(protocol, MODEL, time("2026-12-24T04:00:00Z"))
}

fn validate(events: &[ProviderEvent]) {
    let mut validator = EventSequenceValidator::new();
    for event in events {
        assert!(event.wire_event().is_some());
        for fact in event.canonical_facts() {
            validator.observe(fact).unwrap();
        }
    }
    validator.finish().unwrap();
}

fn cost(event: &ProviderEvent) -> Option<String> {
    event.canonical_facts().iter().find_map(|fact| match fact {
        GatewayEvent::CalculatedCost(value) => Some(value.total().amount().canonical()),
        _ => None,
    })
}

#[test]
fn buffered_chat_delivers_one_document_with_ordered_facts_even_without_usage() {
    let raw = Bytes::from_static(DOCUMENT);
    let mut no_usage = serde_json::from_slice::<serde_json::Value>(DOCUMENT).unwrap();
    no_usage.as_object_mut().unwrap().remove("usage");
    for bytes in [raw, Bytes::from(no_usage.to_string())] {
        let event = default_decoder(CHAT_PROTOCOL)
            .buffered(bytes.clone())
            .unwrap();
        validate(std::slice::from_ref(&event));
        assert_eq!(event.wire_event().unwrap().raw_json_body(), Some(&bytes));
        assert!(
            matches!(event.canonical_facts().first(), Some(GatewayEvent::Started(meta)) if meta.response_id()=="chatcmpl-1")
        );
        let timings = event.response_observation().unwrap().timings();
        assert!(timings.first_token_ms.unwrap() >= 50);
        assert_eq!(timings.first_token_ms, timings.first_text_ms);
    }
}

#[test]
fn chat_cost_uses_request_time_sent_model_and_excludes_cached_and_reasoning_duplicates() {
    for (timestamp, expected) in [
        ("2026-12-24T01:00:00Z", "0.0001848"),
        ("2026-12-24T04:00:00Z", "0.0000924"),
        ("2026-12-24T06:00:00Z", "0.0001848"),
        ("2026-12-24T10:00:00Z", "0.0000924"),
        ("2026-12-26T06:00:00Z", "0.0000924"),
    ] {
        let event = decoder(CHAT_PROTOCOL, MODEL, time(timestamp))
            .buffered(Bytes::from_static(DOCUMENT))
            .unwrap();
        assert_eq!(cost(&event).as_deref(), Some(expected));
    }
    let event = decoder(CHAT_PROTOCOL, "unknown", SystemTime::now())
        .buffered(Bytes::from_static(DOCUMENT))
        .unwrap();
    assert!(cost(&event).is_none());
    let mut body: serde_json::Value = serde_json::from_slice(DOCUMENT).unwrap();
    for usage in [
        json!({"prompt_tokens": 9}),
        json!({"prompt_tokens":9, "completion_tokens":1,"cached_tokens":10}),
        json!({"prompt_tokens":9, "completion_tokens":1,"total_tokens":8}),
    ] {
        body["usage"] = usage;
        let event = default_decoder(CHAT_PROTOCOL)
            .buffered(body.to_string().into())
            .unwrap();
        assert!(cost(&event).is_none());
    }
}

#[test]
fn long_context_and_overrides_use_the_selected_band_and_apply_the_multiplier_once() {
    let pricing: ModelPriceOverride = serde_json::from_value(json!({
        "multiplierBps": 15000,
        "bands": {"standard": {"input": "1", "output": "2", "cacheRead": "0.5", "cacheWrite": "1.25"}}
    })).unwrap();
    let mut body: serde_json::Value = serde_json::from_slice(DOCUMENT).unwrap();
    for (input, long, expected) in [(272_000, false, "0.408003"), (272_001, true, "1.6320285")] {
        body["usage"] = json!({"prompt_tokens":input,"completion_tokens":1});
        let event = ResponseDecoder::new(
            CHAT_PROTOCOL,
            "gpt-6-sol",
            Instant::now(),
            SystemTime::now(),
            Some(pricing.clone()),
            ProviderResponseObservation::new(UpstreamTransport::new("http").unwrap()),
        )
        .buffered(body.to_string().into())
        .unwrap();
        let estimate = event
            .canonical_facts()
            .iter()
            .find_map(|fact| match fact {
                GatewayEvent::CalculatedCost(value) => Some(value.clone().into_estimate()),
                _ => None,
            })
            .unwrap();
        let breakdown = estimate.breakdown().unwrap();
        assert_eq!(breakdown.long_context_billing_applied(), long);
        assert_eq!(breakdown.custom_multiplier_bps(), 15000);
        assert_eq!(cost(&event).as_deref(), Some(expected));
    }
}

#[test]
fn chat_stream_attaches_ttft_to_first_output_and_preserves_usage_and_raw_frames() {
    let mut decoder = default_decoder(CHAT_PROTOCOL);
    let role = b"data: {\"id\":\"c\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"\"},\"finish_reason\":null}]}\n\n";
    assert!(decoder.push(b": heartbeat\n\n").unwrap().is_empty());
    let mut events = decoder.push(role).unwrap();
    let first = events[0].response_observation().unwrap().timings();
    assert!(first.first_event_ms.is_some());
    assert_eq!(first.first_token_ms, None);
    let reasoning = "data: {\"id\":\"c\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"reasoning_content\":\"think\"},\"finish_reason\":null}],\"extension\":true}\r\n\r\n";
    for bytes in reasoning.as_bytes().chunks(7) {
        events.extend(decoder.push(bytes).unwrap());
    }
    let timings = events[1].response_observation().unwrap().timings();
    assert!(timings.first_token_ms.unwrap() >= 50);
    assert_eq!(timings.first_token_ms, timings.first_reasoning_ms);
    assert_eq!(timings.first_text_ms, None);
    assert_eq!(
        events[1]
            .wire_event()
            .unwrap()
            .raw_sse_frame()
            .unwrap()
            .as_ref(),
        reasoning.as_bytes()
    );
    events.extend(decoder.push(concat!(
        "data: {\"id\":\"c\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"},\"finish_reason\":null}]}\n\n",
        "data: {\"id\":\"c\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        "data: {\"id\":\"c\",\"object\":\"chat.completion.chunk\",\"choices\":[],\"usage\":{\"prompt_tokens\":1,\"completion_tokens\":1}}\n\n",
        "data: [DONE]\n\n",
    ).as_bytes()).unwrap());
    events.extend(decoder.finish().unwrap());
    validate(&events);
    assert_eq!(events.len(), 5);
    let text = events[2].response_observation().unwrap().timings();
    assert_eq!(text.first_token_ms, timings.first_token_ms);
    assert!(text.first_text_ms.is_some());
    assert!(events[3].wire_event().unwrap().data()["choices"][0]["finish_reason"] == "stop");
    assert_eq!(cost(&events[4]).as_deref(), Some("0.00000075"));
}

#[test]
fn json_completion_can_be_delivered_as_chat_sse_and_truncation_is_rejected() {
    let mut decoder = default_decoder(CHAT_PROTOCOL);
    for part in DOCUMENT.chunks(5) {
        assert!(decoder.push(part).unwrap().is_empty());
    }
    let events = decoder.finish().unwrap();
    validate(&events);
    assert_eq!(
        events[1].wire_event().unwrap().data()["choices"][0]["delta"]["content"],
        "hi"
    );
    assert_eq!(cost(events.last().unwrap()).as_deref(), Some("0.0000924"));
    let mut decoder = default_decoder(CHAT_PROTOCOL);
    decoder
        .push(b"data: {\"id\":\"c\",\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n")
        .unwrap();
    assert!(decoder.finish().is_err());
}

#[test]
fn messages_merge_usage_and_keep_only_the_first_output_time() {
    let mut decoder = decoder(ANTHROPIC_PROTOCOL, "claude-sonnet-5-6", SystemTime::now());
    let mut events = Vec::new();
    for value in [
        json!({"type":"message_start","message":{"id":"msg_1","usage":{"input_tokens":10,"output_tokens":1,"cache_read_input_tokens":20,"cache_creation_input_tokens":5}}}),
        json!({"type":"content_block_delta","delta":{"type":"thinking_delta","thinking":"a"}}),
        json!({"type":"content_block_delta","delta":{"type":"text_delta","text":"hi"}}),
        json!({"type":"message_delta","usage":{"output_tokens":2}}),
        json!({"type":"message_stop"}),
    ] {
        let frame = format!(
            "event: {}\r\ndata: {value}\r\n\r\n",
            value["type"].as_str().unwrap()
        );
        events.extend(decoder.push(frame.as_bytes()).unwrap());
    }
    events.extend(decoder.finish().unwrap());
    validate(&events);
    assert_eq!(
        events[0]
            .response_observation()
            .unwrap()
            .timings()
            .first_token_ms,
        None
    );
    let ttft = events[1]
        .response_observation()
        .unwrap()
        .timings()
        .first_token_ms;
    assert!(ttft.is_some());
    assert_eq!(
        ttft,
        events[2]
            .response_observation()
            .unwrap()
            .timings()
            .first_token_ms
    );
    assert!(
        matches!(&events[3].canonical_facts()[0],GatewayEvent::Usage(u) if u.input_tokens == Some(35) && u.output_tokens == Some(2))
    );
    assert_eq!(cost(&events[4]).as_deref(), Some("0.0000545"));
}

#[test]
fn messages_require_final_usage_and_ignore_unrelated_nested_extensions() {
    let message = json!({
        "id":"msg_1", "type":"message", "content":[{"type":"text","text":"hi"}],
        "usage":{"input_tokens":10,"output_tokens":1},
        "response":{"id":"extension","usage":{"input_tokens":999,"output_tokens":999}}
    });
    let buffered = default_decoder(ANTHROPIC_PROTOCOL)
        .buffered(message.to_string().into())
        .unwrap();
    validate(std::slice::from_ref(&buffered));
    assert_eq!(cost(&buffered).as_deref(), Some("0.0000021"));
    assert!(
        buffered
            .response_observation()
            .unwrap()
            .timings()
            .first_text_ms
            .is_some()
    );

    let mut stream = default_decoder(ANTHROPIC_PROTOCOL);
    let mut events = Vec::new();
    for frame in [
        json!({"type":"message_start","message":{"id":"msg_1","usage":{"input_tokens":10,"output_tokens":1}}}),
        json!({"type":"message_stop"}),
    ] {
        events.extend(
            stream
                .push(format!("data: {frame}\n\n").as_bytes())
                .unwrap(),
        );
    }
    events.extend(stream.finish().unwrap());
    validate(&events);
    assert!(events.iter().all(|event| cost(event).is_none()));
}

#[test]
fn responses_use_native_response_id_and_count_tool_arguments_and_nested_usage() {
    let mut decoder = default_decoder(OPENAI_PROTOCOL);
    let result = json!({"id":"resp_1","object":"response","status":"completed","output":[{"type":"message","content":[{"type":"output_text","text":"hi"}]}],"usage":{"input_tokens":1000,"input_tokens_details":{"cached_tokens":800},"output_tokens":100,"output_tokens_details":{"reasoning_tokens":25},"total_tokens":1100}});
    let mut events = Vec::new();
    for value in [
        json!({"type":"response.created","response":{"id":"resp_1","status":"in_progress"}}),
        json!({"type":"response.function_call_arguments.delta","delta":"{"}),
        json!({"type":"response.completed","response":result}),
    ] {
        events.extend(
            decoder
                .push(format!("data: {value}\n\n").as_bytes())
                .unwrap(),
        );
    }
    events.extend(decoder.finish().unwrap());
    validate(&events);
    assert_eq!(
        events[0]
            .response_observation()
            .unwrap()
            .timings()
            .first_token_ms,
        None
    );
    assert!(
        events[1]
            .response_observation()
            .unwrap()
            .timings()
            .first_token_ms
            .is_some()
    );
    assert_eq!(cost(&events[2]).as_deref(), Some("0.0000924"));
    assert!(
        matches!(events[2].canonical_facts().first(), Some(GatewayEvent::Usage(u)) if u.reasoning_output_tokens==Some(25))
    );
    let buffered = default_decoder(OPENAI_PROTOCOL)
        .buffered(result.to_string().into())
        .unwrap();
    validate(std::slice::from_ref(&buffered));
    assert_eq!(cost(&buffered), cost(&events[2]));
    assert!(
        buffered
            .response_observation()
            .unwrap()
            .timings()
            .first_text_ms
            .is_some()
    );
}

#[test]
fn metadata_without_content_has_no_ttft() {
    let body = json!({"id":"c","choices":[{"message":{"role":"assistant","content":""},"finish_reason":"length"}],"usage":{"prompt_tokens":1,"completion_tokens":0}});
    let event = default_decoder(CHAT_PROTOCOL)
        .buffered(body.to_string().into())
        .unwrap();
    assert_eq!(
        event
            .response_observation()
            .unwrap()
            .timings()
            .first_token_ms,
        None
    );
}
