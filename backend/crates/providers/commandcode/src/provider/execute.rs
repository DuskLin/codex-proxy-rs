//! 按模型声明的协议转发请求，并只在网关补会话时记录独立请求

use std::sync::Arc;

use async_stream::try_stream;
use bytes::Bytes;
use futures::StreamExt;
use gateway_core::engine::AttemptContext;
use gateway_core::engine::provider::{ProviderRequest, ProviderStream};
use gateway_core::error::{ProviderError, ProviderErrorKind};
use gateway_core::event::{ProviderEvent, ProviderResponseMetadata, ProviderResponseObservation};
use gateway_core::operation::{GenerateRequest, Operation, ProtocolPayload};
use gateway_core::routing::UpstreamModelId;
use gateway_core::upstream::{UpstreamSendState, UpstreamTransport};
use gateway_protocol::{
    anthropic::ANTHROPIC_PROTOCOL, chat_completions::CHAT_PROTOCOL, openai::OPENAI_PROTOCOL,
};
use serde_json::{Value, json};

use super::{CommandCodeProvider, call_metadata, provider_error, selection::SelectedRequest};
use crate::profile::{API_ORIGIN, PROVIDER_NAME};
use crate::transport::{AccountHttp, ResponseDecoder};

pub(crate) async fn execute(
    provider: Arc<CommandCodeProvider>,
    request: ProviderRequest,
    context: AttemptContext,
) -> Result<ProviderStream, ProviderError> {
    let model = request
        .candidate()
        .upstream_model()
        .cloned()
        .ok_or_else(|| provider_error(ProviderErrorKind::InvalidRequest))?;
    let kind = request.candidate().provider().clone();
    let operation = request.operation().clone();
    let selected = provider.select(&operation, &model, &kind, &context).await?;
    let account_id = selected.account.id().clone();
    let feedback = context
        .account_eligibility()
        .allows_account_state_mutation(selected.account.enabled())
        .then(|| Arc::clone(&provider.cooldowns));
    let started = context.timing_started_at();
    let requested = context.request_started_at();
    let pricing = context
        .pricing()
        .get(PROVIDER_NAME)
        .and_then(|prices| prices.get(model.as_str()))
        .cloned();
    context
        .execute_middleware(
            operation,
            kind,
            Some(model.as_str().to_owned()),
            account_id,
            Box::new(move |operation, _headers| {
                Box::pin(async move {
                    let Operation::Generate(generate) = operation else {
                        return Err(provider_error(ProviderErrorKind::Unsupported));
                    };
                    stream_generate(
                        generate, model, selected, started, requested, pricing, feedback,
                    )
                })
            }),
        )
        .await
}

fn stream_generate(
    generate: GenerateRequest,
    model: UpstreamModelId,
    selected: SelectedRequest,
    started: std::time::Instant,
    requested: std::time::SystemTime,
    pricing: Option<gateway_core::metering::ModelPriceOverride>,
    feedback: Option<Arc<dyn gateway_core::provider_ports::ProviderCooldownPort>>,
) -> Result<ProviderStream, ProviderError> {
    let payload = generate.protocol_payload();
    let protocol = payload.protocol().to_owned();
    if protocol != CHAT_PROTOCOL && protocol != OPENAI_PROTOCOL && protocol != ANTHROPIC_PROTOCOL {
        return Err(provider_error(ProviderErrorKind::Unsupported));
    }
    let body = request_body(payload, &model)?;
    let streaming = payload
        .body()
        .get("stream")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let transport = UpstreamTransport::new(if streaming { "http_sse" } else { "http" })
        .map_err(|_| provider_error(ProviderErrorKind::ProviderInfrastructureUnavailable))?;
    let metadata = call_metadata(&selected.account, &model, transport.clone())
        .with_selection_observation(selected.observation);
    let http = AccountHttp::new(selected.account.outbound_proxy().cloned());
    let url = upstream_url(&protocol);
    let mut observation = ProviderResponseObservation::new(transport);
    let events = try_stream! {
        // 会话在选号时已经确定，建连失败也要保留独立请求标记
        if selected.independent && let Some(metadata) =
            ProviderResponseMetadata::new(json!({"independentRequest": true}).to_string())
        {
            observation = observation.with_provider_metadata(metadata);
            yield ProviderEvent::observation(observation.clone());
        }
        let response = http.open_stream(&url, &selected.api_key, &selected.session_id, selected.zdr, body)
            .await.map_err(|error| ProviderError::new(error.kind, error.send_state))?;
        observation = observation.with_status_code(response.status().as_u16());
        yield ProviderEvent::observation(observation.clone());
        if !response.status().is_success() {
            let error=failed_upstream(response).await;
            if let Some(cooldowns)=feedback {
                super::feedback::record_limit(cooldowns.as_ref(),&selected.account,&model,&error).await;
            }
            Err(error)?;
            return;
        }
        let decoder = ResponseDecoder::new(&protocol, model.as_str(), started, requested, pricing, observation);
        if streaming {
            let mut decoder = decoder;
            let mut incoming = response.bytes_stream();
            while let Some(chunk) = incoming.next().await {
                let chunk = chunk.map_err(response_transport_error)?;
                for event in decoder.push(&chunk)? {
                    yield event;
                }
            }
            for event in decoder.finish()? {
                yield event;
            }
        } else {
            let bytes = response.bytes().await.map_err(response_transport_error)?;
            yield decoder.buffered(bytes)?;
        }
    };
    Ok(ProviderStream::new(metadata, events, selected.lease))
}

fn response_transport_error(error: reqwest::Error) -> ProviderError {
    ProviderError::new(ProviderErrorKind::Transport, UpstreamSendState::Sent)
        .with_source(error.without_url())
}

fn request_body(
    payload: &ProtocolPayload,
    model: &UpstreamModelId,
) -> Result<Bytes, ProviderError> {
    let current = payload.body().get("model").and_then(Value::as_str);
    if current == Some(model.as_str())
        && let Some(raw) = payload.raw_json_body()
    {
        return Ok(raw.clone());
    }
    let mut body = payload.body().clone();
    body.insert("model".to_owned(), Value::String(model.as_str().to_owned()));
    serde_json::to_vec(&body)
        .map(Bytes::from)
        .map_err(|_| provider_error(ProviderErrorKind::InvalidRequest))
}

async fn failed_upstream(response: reqwest::Response) -> ProviderError {
    let status = response.status();
    let retry_header = response.headers().get(reqwest::header::RETRY_AFTER);
    let retry_after = retry_header
        .and_then(|header| header.to_str().ok())
        .and_then(gateway_protocol::http::parse_retry_after_seconds);
    let mut headers = Vec::new();
    if let Some(header) = retry_header.filter(|_| retry_after.is_some()) {
        headers.push(gateway_core::event::ProviderResponseHeader::new(
            "retry-after",
            Bytes::copy_from_slice(header.as_bytes()),
        ));
    }
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let bytes = response.bytes().await.unwrap_or_default();
    let failure = crate::transport::UpstreamFailure::status(status, &bytes);
    let mut error =
        ProviderError::new(failure.kind, UpstreamSendState::Sent).with_status(status.as_u16());
    if let Some(seconds) = retry_after {
        error = error.with_retry_after(std::time::Duration::from_secs(seconds));
    }
    if let Ok(text) = std::str::from_utf8(&bytes) {
        let value: Value = serde_json::from_str(text).unwrap_or(Value::Null);
        let code = pointer_text(&value, "/error/code");
        if status.as_u16() == 422 && code.as_deref() == Some("cmd_zdr_no_providers") {
            error = error.with_retry_prohibited();
        }
        let error_type = pointer_text(&value, "/error/type");
        let message = pointer_text(&value, "/error/message");
        error = error
            .with_raw_upstream_error(gateway_core::error::RawUpstreamError::new(text.to_owned()))
            .with_upstream_failure_fields(gateway_core::upstream::UpstreamFailureFields {
                status: Some(status.as_u16()),
                code: code.clone(),
                error_type: error_type.clone(),
                message: message.clone(),
            });
        if let Some(message) = message {
            error = error.with_client_visible_upstream_error(
                gateway_core::error::ClientVisibleUpstreamError::new(message, code, error_type),
            );
        }
    }
    error.with_client_visible_upstream_response(
        gateway_core::error::ClientVisibleUpstreamResponse::new(
            status.as_u16(),
            content_type.map(String::into_bytes),
            bytes,
        )
        .with_headers(headers),
    )
}

fn pointer_text(value: &Value, pointer: &str) -> Option<String> {
    value
        .pointer(pointer)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn upstream_url(protocol: &str) -> String {
    let path = if protocol == CHAT_PROTOCOL {
        "chat/completions"
    } else if protocol == ANTHROPIC_PROTOCOL {
        "messages"
    } else {
        "responses"
    };
    format!("{API_ORIGIN}/provider/v1/{path}")
}
