//! 用订阅密钥读取模型目录，并按模型协议构造连接测试

use std::collections::BTreeSet;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use chrono::{DateTime, Utc};
use gateway_core::operation::{Feature, OperationKind};
use gateway_core::routing::{
    ModelCapabilities, ModelPresentation, ProviderCatalogGeneration, ProviderModelCapabilities,
    SupportLevel, UpstreamModelId,
};
use gateway_protocol::{
    anthropic::ANTHROPIC_PROTOCOL, chat_completions::CHAT_PROTOCOL, openai::OPENAI_PROTOCOL,
};
use serde_json::Value;

use crate::profile::API_ORIGIN;
use crate::transport::AccountHttp;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CatalogModel {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) context_length: Option<u64>,
    pub(crate) protocols: Vec<&'static str>,
}

pub(crate) struct CatalogCache {
    generation: AtomicU64,
    observed_at: Mutex<Option<SystemTime>>,
    models: Mutex<Vec<CatalogModel>>,
}

impl Default for CatalogCache {
    fn default() -> Self {
        Self {
            generation: AtomicU64::new(1),
            observed_at: Mutex::new(None),
            models: Mutex::new(Vec::new()),
        }
    }
}

impl CatalogCache {
    pub(crate) fn generation(&self) -> ProviderCatalogGeneration {
        ProviderCatalogGeneration::new(self.generation.load(Ordering::Relaxed))
    }

    pub(crate) fn observed_at(&self) -> Option<DateTime<Utc>> {
        self.observed_at
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .map(DateTime::<Utc>::from)
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.models
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .is_empty()
    }

    pub(crate) async fn refresh(&self, api_key: &str) -> Result<(), ()> {
        let models = fetch_models(api_key).await?;
        *self
            .models
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = models;
        *self
            .observed_at
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(SystemTime::now());
        self.generation.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    pub(crate) fn model_list(&self) -> Vec<(String, String)> {
        self.models
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .iter()
            .map(|model| (model.id.clone(), model.name.clone()))
            .collect()
    }

    pub(crate) fn protocols_for(&self, model: &str) -> Option<Vec<&'static str>> {
        self.models
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .iter()
            .find(|item| item.id == model)
            .map(|model| model.protocols.clone())
    }

    pub(crate) fn capabilities(&self) -> Vec<ProviderModelCapabilities> {
        self.models
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .iter()
            .filter_map(|model| {
                let id = UpstreamModelId::from_client_wire(model.id.clone()).ok()?;
                let operations = BTreeSet::from([OperationKind::Generate]);
                let capabilities = ModelCapabilities::new(operations, None)
                    .with_native_generation_protocols(model.protocols.iter().copied())
                    .with_upstream_feature_validation()
                    .with_feature(Feature::Tools, SupportLevel::Unknown)
                    .with_feature(Feature::Vision, SupportLevel::Unknown);
                Some(
                    ProviderModelCapabilities::new(id, capabilities).with_presentation(
                        ModelPresentation::new(Some(model.name.clone()), None)
                            .with_context_window_tokens(model.context_length),
                    ),
                )
            })
            .collect()
    }
}

async fn fetch_models(api_key: &str) -> Result<Vec<CatalogModel>, ()> {
    if api_key.is_empty() {
        return Err(());
    }
    let http = AccountHttp::new(None);
    let mut models = Vec::new();
    let mut next = format!("{API_ORIGIN}/provider/v1/models");
    for _ in 0..20 {
        let page = http.get_json(&next, api_key).await.map_err(|_| ())?;
        let Some(items) = page.get("data").and_then(Value::as_array) else {
            return Err(());
        };
        for item in items {
            let Some(id) = item.get("id").and_then(Value::as_str) else {
                continue;
            };
            let protocols = crate::transport::model_protocols(item.get("supported_endpoints"));
            if protocols.is_empty() {
                continue;
            }
            models.push(CatalogModel {
                id: id.to_owned(),
                name: item
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or(id)
                    .to_owned(),
                context_length: item.get("context_length").and_then(Value::as_u64),
                protocols,
            });
        }
        if page.get("has_more").and_then(Value::as_bool) != Some(true) {
            break;
        }
        let Some(cursor) = page.get("last_id").and_then(Value::as_str) else {
            break;
        };
        next = format!(
            "{API_ORIGIN}/provider/v1/models?after={}",
            crate::transport::escape_query(cursor)
        );
    }
    if models.is_empty() {
        Err(())
    } else {
        Ok(models)
    }
}

pub(crate) fn connection_test_operation(
    catalog: &CatalogCache,
    model: &UpstreamModelId,
    input: &str,
) -> Result<gateway_core::operation::Operation, ()> {
    use gateway_core::operation::{GenerateRequest, ProtocolPayload};
    let protocols = catalog
        .protocols_for(model.as_str())
        .unwrap_or_else(|| vec![CHAT_PROTOCOL]);
    let Some(protocol) = protocols
        .iter()
        .copied()
        .find(|item| *item == CHAT_PROTOCOL)
        .or_else(|| protocols.first().copied())
    else {
        return Err(());
    };
    let body = if protocol == ANTHROPIC_PROTOCOL {
        serde_json::json!({"model": model.as_str(), "max_tokens": 16, "stream": true, "messages": [{"role": "user", "content": input}]})
    } else if protocol == OPENAI_PROTOCOL {
        serde_json::json!({"model": model.as_str(), "stream": true, "input": input})
    } else {
        serde_json::json!({"model": model.as_str(), "stream": true, "messages": [{"role": "user", "content": input}]})
    };
    let bytes = bytes::Bytes::from(serde_json::to_vec(&body).map_err(|_| ())?);
    let payload = ProtocolPayload::from_json_bytes(protocol, bytes).map_err(|_| ())?;
    Ok(gateway_core::operation::Operation::Generate(
        GenerateRequest::from_protocol_payload(payload),
    ))
}
