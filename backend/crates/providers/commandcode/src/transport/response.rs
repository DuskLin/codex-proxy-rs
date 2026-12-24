//! Command Code 原生响应交付、请求计时和累计用量观测

use std::time::{Instant, SystemTime};

use bytes::Bytes;
use gateway_core::{
    error::{ProviderError, ProviderErrorKind},
    event::{
        GatewayEvent, ProtocolWireEvent, ProviderEvent, ProviderResponseObservation, ResponseMeta,
    },
    metering::ModelPriceOverride,
    upstream::UpstreamSendState,
};
use gateway_protocol::{
    anthropic::ANTHROPIC_PROTOCOL,
    chat_completions::{CHAT_PROTOCOL, completion_chunks},
    openai::{
        OPENAI_PROTOCOL,
        sse::{SseEventDecoder, SseFrame},
    },
};
use serde_json::Value;

use super::{timings, usage::ResponseUsage};
use crate::billing;

/// 一次上游响应的解码状态，跨帧只保留计量、身份和待交付的 Chat 终帧
pub struct ResponseDecoder {
    protocol: String,
    model: String,
    started: Instant,
    requested: SystemTime,
    pricing: Option<ModelPriceOverride>,
    observation: ProviderResponseObservation,
    meta: Option<ResponseMeta>,
    usage: ResponseUsage,
    sse: SseEventDecoder,
    chat_json: Option<Vec<u8>>,
    chat_terminal: Option<ProviderEvent>,
    finished: bool,
}

impl ResponseDecoder {
    #[must_use]
    pub fn new(
        protocol: &str,
        model: &str,
        started: Instant,
        requested: SystemTime,
        pricing: Option<ModelPriceOverride>,
        observation: ProviderResponseObservation,
    ) -> Self {
        Self {
            protocol: protocol.to_owned(),
            model: model.to_owned(),
            started,
            requested,
            pricing,
            observation,
            meta: None,
            usage: ResponseUsage::default(),
            sse: SseEventDecoder::default(),
            chat_json: (protocol == CHAT_PROTOCOL).then(Vec::new),
            chat_terminal: None,
            finished: false,
        }
    }

    /// 原生 JSON 只交付一次，开始、计量、终态都随同一份正文到达
    pub fn buffered(mut self, bytes: Bytes) -> Result<ProviderEvent, ProviderError> {
        let elapsed = self.elapsed();
        let value: Value = serde_json::from_slice(&bytes).map_err(|_| protocol_error())?;
        if self.protocol == OPENAI_PROTOCOL
            && !matches!(value["status"].as_str(), Some("completed" | "incomplete"))
        {
            return Err(protocol_error());
        }
        let wire =
            ProtocolWireEvent::raw_json(&self.protocol, bytes).map_err(|_| protocol_error())?;
        let mut event =
            ProviderEvent::canonical_with_wire(self.observe(&value, None, elapsed), wire);
        event.attach_observation(self.observation.clone());
        self.complete(event)
    }

    /// 通过共享 SSE 解码器处理分片、换行和尾帧，保留原始 SSE 帧
    pub fn push(&mut self, bytes: &[u8]) -> Result<Vec<ProviderEvent>, ProviderError> {
        let elapsed = self.elapsed();
        // 少数 Chat 上游会对流式请求返回一个完整 JSON
        if let Some(json) = self.chat_json.as_mut() {
            if !json.is_empty() {
                json.extend_from_slice(bytes);
                return Ok(Vec::new());
            }
            let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
            let Some(first) = bytes.iter().position(|b| !b.is_ascii_whitespace()) else {
                return Ok(Vec::new());
            };
            if bytes[first] == b'{' {
                json.extend_from_slice(&bytes[first..]);
                return Ok(Vec::new());
            }
            self.chat_json = None;
        }
        let frames = self.sse.push_frames(bytes);
        self.frames(frames, elapsed)
    }

    /// Chat 用量可能跟在 finish_reason 后面，最后一帧必须与 Completed 一起交付
    pub fn finish(mut self) -> Result<Vec<ProviderEvent>, ProviderError> {
        let elapsed = self.elapsed();
        let mut ready = if let Some(json) = self.chat_json.take() {
            let body: Value = serde_json::from_slice(&json).map_err(|_| protocol_error())?;
            let chunks =
                completion_chunks(&body, !body["usage"].is_null()).map_err(|_| protocol_error())?;
            let mut ready = Vec::new();
            for chunk in chunks {
                let wire = ProtocolWireEvent::json(&self.protocol, None, chunk)
                    .map_err(|_| protocol_error())?;
                self.accept(wire, elapsed, &mut ready)?;
            }
            ready
        } else {
            let frames = self.sse.finish_frames();
            self.frames(frames, elapsed)?
        };
        if !self.finished {
            return Err(protocol_error());
        }
        if let Some(terminal) = self.chat_terminal.take() {
            ready.push(self.complete(terminal)?);
        }
        Ok(ready)
    }

    fn frames(
        &mut self,
        frames: Vec<SseFrame>,
        elapsed: u64,
    ) -> Result<Vec<ProviderEvent>, ProviderError> {
        let mut ready = Vec::new();
        for frame in frames {
            let (raw, events) = frame.into_parts();
            let mut data = events
                .into_iter()
                .filter(|event| !event.data.trim().is_empty());
            let Some(event) = data.next() else {
                if self.protocol != CHAT_PROTOCOL {
                    let wire = ProtocolWireEvent::raw_sse(&self.protocol, raw.into())
                        .map_err(|_| protocol_error())?;
                    ready.push(ProviderEvent::wire(wire));
                }
                continue;
            };
            if data.next().is_some() {
                return Err(protocol_error());
            }
            if event.data.trim() == "[DONE]" {
                continue;
            }
            let value: Value = serde_json::from_str(&event.data).map_err(|_| protocol_error())?;
            if !value.is_object() {
                return Err(protocol_error());
            }
            let wire = ProtocolWireEvent::json_with_raw_sse_metadata(
                &self.protocol,
                event.event,
                value,
                raw.into(),
                event.id,
                event.retry,
            )
            .map_err(|_| protocol_error())?;
            self.accept(wire, elapsed, &mut ready)?;
        }
        Ok(ready)
    }

    fn accept(
        &mut self,
        wire: ProtocolWireEvent,
        elapsed: u64,
        ready: &mut Vec<ProviderEvent>,
    ) -> Result<(), ProviderError> {
        let value = wire.data();
        let kind = value["type"].as_str().or_else(|| wire.event_type());
        let chat = self.protocol == CHAT_PROTOCOL;
        let terminal = match self.protocol.as_str() {
            CHAT_PROTOCOL => value
                .pointer("/choices/0/finish_reason")
                .is_some_and(Value::is_string),
            ANTHROPIC_PROTOCOL => kind == Some("message_stop"),
            OPENAI_PROTOCOL => matches!(kind, Some("response.completed" | "response.incomplete")),
            _ => return Err(protocol_error()),
        };
        let usage_tail = chat && value["choices"].as_array().is_some_and(Vec::is_empty);
        let failure =
            matches!(kind, Some("response.failed" | "error")) || value["error"].is_object();
        if self.finished && !usage_tail {
            return Err(protocol_error());
        }
        let previous = self.observation.timings();
        let facts = self.observe(value, kind, elapsed);
        let mut event = ProviderEvent::canonical_with_wire(facts, wire);
        if self.observation.timings() != previous {
            event.attach_observation(self.observation.clone());
        }
        self.finished |= terminal || failure;
        if chat && (terminal || usage_tail) {
            if let Some(held) = self.chat_terminal.replace(event) {
                ready.push(held);
            }
        } else if terminal {
            ready.push(self.complete(event)?);
        } else {
            ready.push(event);
        }
        Ok(())
    }

    fn observe(&mut self, value: &Value, kind: Option<&str>, elapsed: u64) -> Vec<GatewayEvent> {
        // 仅在协议定义的事件里读取嵌套响应，其他同名扩展字段仍原样交付
        let response = match (self.protocol.as_str(), kind) {
            (ANTHROPIC_PROTOCOL, Some("message_start")) => &value["message"],
            (OPENAI_PROTOCOL, Some(_)) => value.get("response").unwrap_or(value),
            _ => value,
        };
        let mut timings = self.observation.timings();
        timings::observe(&mut timings, &self.protocol, response, kind, elapsed);
        if timings != self.observation.timings() {
            self.observation = self.observation.clone().with_timings(timings);
        }
        let mut facts = Vec::new();
        if self.meta.is_none()
            && let Some(id) = response["id"].as_str().filter(|id| !id.is_empty())
        {
            let meta = ResponseMeta::new(id, &self.model);
            facts.push(GatewayEvent::Started(meta.clone()));
            self.meta = Some(meta);
        }
        if let Some(usage) = self.usage.observe(&self.protocol, response, kind) {
            facts.push(GatewayEvent::Usage(usage));
        }
        facts
    }

    fn complete(&mut self, mut event: ProviderEvent) -> Result<ProviderEvent, ProviderError> {
        let meta = self.meta.take().ok_or_else(protocol_error)?;
        if self.usage.billable
            && let Some(cost) = billing::calculate(
                &self.model,
                &self.usage.tokens,
                self.pricing.as_ref(),
                self.requested,
            )
        {
            event = event.with_fact(GatewayEvent::CalculatedCost(cost.calculated_cost()));
        }
        Ok(event.with_fact(GatewayEvent::Completed(meta)))
    }

    fn elapsed(&self) -> u64 {
        u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX)
    }
}

fn protocol_error() -> ProviderError {
    ProviderError::new(ProviderErrorKind::Protocol, UpstreamSendState::Sent)
}
