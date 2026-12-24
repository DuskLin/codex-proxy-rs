//! 使用账号出口访问 Command Code 官方接口

use std::time::Duration;

use bytes::Bytes;
use gateway_core::account::OutboundProxy;
use gateway_core::upstream::UpstreamSendState;
use gateway_egress::http_client;
use reqwest::StatusCode;
use serde_json::Value;

pub(crate) struct AccountHttp {
    proxy: Option<OutboundProxy>,
}

pub(crate) struct UpstreamResponse {
    pub(crate) status: StatusCode,
    pub(crate) bytes: Bytes,
}

impl AccountHttp {
    pub(crate) fn new(proxy: Option<OutboundProxy>) -> Self {
        Self { proxy }
    }

    pub(crate) async fn get_json(
        &self,
        url: &str,
        api_key: &str,
    ) -> Result<Value, UpstreamFailure> {
        let response = self
            .send("GET", url, api_key, None, Some(Duration::from_secs(20)))
            .await?;
        if !response.status.is_success() {
            return Err(UpstreamFailure::status(response.status, &response.bytes));
        }
        serde_json::from_slice(&response.bytes)
            .map_err(|_| UpstreamFailure::protocol(UpstreamSendState::Sent))
    }

    pub(crate) async fn send(
        &self,
        method: &str,
        url: &str,
        api_key: &str,
        body: Option<Bytes>,
        timeout: Option<Duration>,
    ) -> Result<UpstreamResponse, UpstreamFailure> {
        let mut builder =
            http_client(self.proxy.as_ref()).map_err(|_| UpstreamFailure::not_sent())?;
        builder = builder.connect_timeout(Duration::from_secs(15));
        if let Some(timeout) = timeout {
            builder = builder.timeout(timeout);
        }
        let client = builder.build().map_err(|_| UpstreamFailure::not_sent())?;
        let method = reqwest::Method::from_bytes(method.as_bytes())
            .map_err(|_| UpstreamFailure::not_sent())?;
        let mut request = client.request(method, url).header("user-agent", "cli");
        if !api_key.is_empty() {
            request = request.bearer_auth(api_key);
        }
        if let Some(body) = body {
            request = request
                .header("content-type", "application/json")
                .body(body);
        }
        let response = request.send().await.map_err(classify_transport)?;
        let status = response.status();
        let bytes = response
            .bytes()
            .await
            .map_err(|_| UpstreamFailure::ambiguous())?;
        Ok(UpstreamResponse { status, bytes })
    }

    pub(crate) async fn open_stream(
        &self,
        url: &str,
        api_key: &str,
        session_id: &str,
        zdr: bool,
        body: Bytes,
    ) -> Result<reqwest::Response, UpstreamFailure> {
        let client = http_client(self.proxy.as_ref())
            .map_err(|_| UpstreamFailure::not_sent())?
            .connect_timeout(Duration::from_secs(15))
            .build()
            .map_err(|_| UpstreamFailure::not_sent())?;
        let mut request = client
            .post(url)
            .header("user-agent", "cli")
            .bearer_auth(api_key)
            .header("content-type", "application/json")
            .header("accept", "text/event-stream, application/json")
            .header("CommandCode-Session-Id", session_id);
        if zdr {
            request = request.header("x-cmd-zdr", "1");
        }
        request.body(body).send().await.map_err(classify_transport)
    }
}

#[derive(Debug)]
pub(crate) struct UpstreamFailure {
    pub(crate) kind: gateway_core::error::ProviderErrorKind,
    pub(crate) send_state: UpstreamSendState,
}

impl UpstreamFailure {
    fn not_sent() -> Self {
        Self {
            kind: gateway_core::error::ProviderErrorKind::Transport,
            send_state: UpstreamSendState::NotSent,
        }
    }
    fn ambiguous() -> Self {
        Self {
            kind: gateway_core::error::ProviderErrorKind::Transport,
            send_state: UpstreamSendState::Ambiguous,
        }
    }
    fn protocol(send_state: UpstreamSendState) -> Self {
        Self {
            kind: gateway_core::error::ProviderErrorKind::Protocol,
            send_state,
        }
    }
    pub(crate) fn status(status: StatusCode, body: &[u8]) -> Self {
        let value: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
        let code = value
            .pointer("/error/code")
            .or_else(|| value.pointer("/error/type"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let kind = match status.as_u16() {
            401 => gateway_core::error::ProviderErrorKind::Unauthorized,
            403 if code.as_deref() == Some("upgrade_required") => {
                gateway_core::error::ProviderErrorKind::PermissionDenied
            }
            403 | 429
                if code
                    .as_deref()
                    .is_some_and(|code| code.contains("usage") || code.contains("quota")) =>
            {
                gateway_core::error::ProviderErrorKind::QuotaExhausted
            }
            429 => gateway_core::error::ProviderErrorKind::RateLimited,
            400 | 413 | 422 => gateway_core::error::ProviderErrorKind::InvalidRequest,
            _ if status.is_server_error() => gateway_core::error::ProviderErrorKind::Unavailable,
            _ => gateway_core::error::ProviderErrorKind::Protocol,
        };
        Self {
            kind,
            send_state: UpstreamSendState::Sent,
        }
    }
}

fn classify_transport(error: reqwest::Error) -> UpstreamFailure {
    if error.is_timeout() {
        UpstreamFailure {
            kind: gateway_core::error::ProviderErrorKind::Timeout,
            send_state: UpstreamSendState::Ambiguous,
        }
    } else if error.is_connect() {
        UpstreamFailure::not_sent()
    } else {
        UpstreamFailure::ambiguous()
    }
}

pub(crate) fn with_org(url: &str, org_id: Option<&str>) -> String {
    match org_id {
        Some(org_id) if !org_id.is_empty() => format!("{url}?orgId={}", escape_query(org_id)),
        _ => url.to_owned(),
    }
}

pub(crate) fn escape_query(value: &str) -> String {
    let mut output = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.') {
            output.push(byte as char);
        } else {
            output.push_str(&format!("%{byte:02X}"));
        }
    }
    output
}
