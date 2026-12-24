//! 按模型声明的协议转发请求，并只在网关补会话时记录独立请求

use std::sync::Arc;

use async_stream::try_stream;
use bytes::Bytes;
use futures::StreamExt;
use gateway_core::account::{CredentialState, ProviderAccount};
use gateway_core::engine::AttemptContext;
use gateway_core::engine::provider::{ProviderRequest, ProviderStream};
use gateway_core::error::{ProviderError, ProviderErrorKind};
use gateway_core::event::{ProviderEvent, ProviderResponseMetadata, ProviderResponseObservation};
use gateway_core::operation::{GenerateRequest, Operation, ProtocolPayload};
use gateway_core::provider_ports::{
    ProviderLeaseAcquisition, ProviderLeaseGuard, ProviderLeaseRequest,
    ProviderSchedulingLeaseRequest,
};
use gateway_core::routing::{ProviderKind, UpstreamModelId};
use gateway_core::upstream::{UpstreamSendState, UpstreamTransport};
use gateway_protocol::{
    anthropic::ANTHROPIC_PROTOCOL, chat_completions::CHAT_PROTOCOL, openai::OPENAI_PROTOCOL,
};
use serde_json::{Value, json};

use super::{CommandCodeProvider, call_metadata, provider_error};
use crate::credential::CredentialMaterial;
use crate::profile::{API_ORIGIN, AUTHENTICATION_KIND, PROVIDER_NAME};
use crate::transport::{AccountHttp, ResponseDecoder, generated_session_id, resolve_session};

struct SelectedRequest {
    account: ProviderAccount,
    api_key: String,
    session_id: String,
    independent: bool,
    lease: Box<dyn ProviderLeaseGuard>,
}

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
    let selected = select(&provider, &operation, &model, &kind, &context).await?;
    let account_id = selected.account.id().clone();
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
                    stream_generate(generate, model, selected, started, requested, pricing)
                })
            }),
        )
        .await
}

async fn select(
    provider: &CommandCodeProvider,
    operation: &Operation,
    model: &UpstreamModelId,
    kind: &ProviderKind,
    context: &AttemptContext,
) -> Result<SelectedRequest, ProviderError> {
    let Operation::Generate(generate) = operation else {
        return Err(provider_error(ProviderErrorKind::Unsupported));
    };
    let inbound = request_session(generate);
    let accounts = provider
        .accounts
        .list_for_provider(kind, context.is_diagnostic_required_account())
        .await
        .map_err(|_| provider_error(ProviderErrorKind::ProviderInfrastructureUnavailable))?;
    let mut eligible = Vec::new();
    let mut blocked_by_session = false;
    for account in accounts {
        if !account_matches(&account, model, context) {
            continue;
        }
        let current = provider
            .accounts
            .load_current_credential(account.id())
            .await
            .map_err(|_| provider_error(ProviderErrorKind::ProviderInfrastructureUnavailable))?;
        let Ok(material) = CredentialMaterial::decode(&current.credential) else {
            continue;
        };
        if inbound.is_none()
            && !context.is_diagnostic_required_account()
            && !material.allow_independent_requests
        {
            blocked_by_session = true;
            continue;
        }
        eligible.push((current.account, material));
    }
    if eligible.is_empty() {
        let kind = if blocked_by_session {
            ProviderErrorKind::SessionPolicyRestricted
        } else {
            ProviderErrorKind::NoEligibleAccount
        };
        return Err(provider_error(kind));
    }
    for (account, material) in eligible {
        let lease = ProviderSchedulingLeaseRequest::new(
            account.provider().clone(),
            account.id().clone(),
            account.revision(),
            account.effective_concurrency(
                context
                    .account_selection_policy()
                    .max_concurrent_per_account(),
            ),
            context.deadline(),
        )
        .with_cancellation(context.cancellation().clone());
        match provider
            .leases
            .try_acquire(ProviderLeaseRequest::Scheduling(lease))
            .await
        {
            Ok(ProviderLeaseAcquisition::Acquired(lease)) => {
                let independent = inbound.is_none() && !context.is_diagnostic_required_account();
                let session_id = inbound
                    .clone()
                    .unwrap_or_else(|| generated_session_id(context.request_id().as_str()));
                return Ok(SelectedRequest {
                    account,
                    api_key: material.api_key,
                    session_id,
                    independent,
                    lease,
                });
            }
            Ok(ProviderLeaseAcquisition::Busy { .. }) => continue,
            Err(_) => {
                return Err(provider_error(
                    ProviderErrorKind::ProviderInfrastructureUnavailable,
                ));
            }
        }
    }
    Err(provider_error(
        ProviderErrorKind::AccountCapacityUnavailable,
    ))
}

fn account_matches(
    account: &ProviderAccount,
    model: &UpstreamModelId,
    context: &AttemptContext,
) -> bool {
    if account.authentication_kind() != AUTHENTICATION_KIND {
        return false;
    }
    if let Some(required) = context.required_account()
        && required != account.id()
    {
        return false;
    }
    if context.excluded_accounts().contains(account.id()) {
        return false;
    }
    if !context.is_diagnostic_required_account() {
        if context.excludes_proxy(account.outbound_proxy()) {
            return false;
        }
        if !account.enabled() || account.credential_state() != CredentialState::Ready {
            return false;
        }
        if !account.model_access().allows(model.as_str()) {
            return false;
        }
        if let Some(scope) = context.account_scope()
            && (!scope.allows(account.id()) || !scope.allows_model(account.id(), model.as_str()))
        {
            return false;
        }
    }
    true
}

fn request_session(generate: &GenerateRequest) -> Option<String> {
    let payload = generate.protocol_payload();
    resolve_session(payload.body(), payload.context())
}

fn stream_generate(
    generate: GenerateRequest,
    model: UpstreamModelId,
    selected: SelectedRequest,
    started: std::time::Instant,
    requested: std::time::SystemTime,
    pricing: Option<gateway_core::metering::ModelPriceOverride>,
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
    let metadata = call_metadata(&selected.account, &model, transport.clone());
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
        let response = http.open_stream(&url, &selected.api_key, &selected.session_id, body)
            .await.map_err(|error| ProviderError::new(error.kind, error.send_state))?;
        observation = observation.with_status_code(response.status().as_u16());
        yield ProviderEvent::observation(observation.clone());
        if !response.status().is_success() {
            Err(failed_upstream(response).await)?;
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
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let bytes = response.bytes().await.unwrap_or_default();
    let failure = crate::transport::UpstreamFailure::status(status, &bytes);
    let mut error =
        ProviderError::new(failure.kind, UpstreamSendState::Sent).with_status(status.as_u16());
    if let Ok(text) = std::str::from_utf8(&bytes) {
        let value: Value = serde_json::from_str(text).unwrap_or(Value::Null);
        let code = pointer_text(&value, "/error/code");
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
        ),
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
