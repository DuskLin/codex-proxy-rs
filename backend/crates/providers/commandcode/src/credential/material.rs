//! 订阅密钥的编码与连接更新

use gateway_admin::model::credential_file::CREDENTIAL_SCHEMA_VERSION;
use gateway_core::account::PlaintextCredential;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone)]
pub(crate) struct CredentialMaterial {
    pub(crate) api_key: String,
    pub(crate) allow_independent_requests: bool,
}

pub(crate) struct ImportAccount {
    pub(crate) name: String,
    pub(crate) material: CredentialMaterial,
}

pub(crate) struct UpdateConnection {
    pub(crate) api_key: Option<String>,
    pub(crate) allow_independent_requests: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredKey {
    schema_version: u32,
    api_key: String,
    #[serde(default)]
    allow_independent_requests: bool,
}

#[derive(Serialize)]
struct StoredKeyOut<'a> {
    schema_version: u32,
    api_key: &'a str,
    allow_independent_requests: bool,
}

impl CredentialMaterial {
    pub(crate) fn new(
        api_key: String,
        allow_independent_requests: bool,
    ) -> Result<Self, &'static str> {
        if api_key.is_empty()
            || api_key.len() > 16 * 1024
            || !api_key.bytes().all(|byte| byte.is_ascii_graphic())
        {
            return Err("api_key");
        }
        Ok(Self {
            api_key,
            allow_independent_requests,
        })
    }

    pub(crate) fn decode(value: &PlaintextCredential) -> Result<Self, &'static str> {
        let wire: StoredKey =
            serde_json::from_value(Value::Object(value.expose_to_provider().clone()))
                .map_err(|_| "credential")?;
        if wire.schema_version != CREDENTIAL_SCHEMA_VERSION {
            return Err("credential");
        }
        Self::new(wire.api_key, wire.allow_independent_requests)
    }

    pub(crate) fn encode(&self) -> PlaintextCredential {
        let value = serde_json::to_value(StoredKeyOut {
            schema_version: CREDENTIAL_SCHEMA_VERSION,
            api_key: &self.api_key,
            allow_independent_requests: self.allow_independent_requests,
        })
        .expect("credential json");
        let Value::Object(fields) = value else {
            unreachable!()
        };
        PlaintextCredential::new(fields)
    }

    pub(crate) fn configuration(&self) -> serde_json::Map<String, Value> {
        serde_json::Map::from_iter([(
            "allow_independent_requests".into(),
            json!(self.allow_independent_requests),
        )])
    }
}

pub(crate) fn parse_import(value: Value) -> Result<Vec<ImportAccount>, &'static str> {
    if let Some(accounts) = value.get("accounts").cloned() {
        let Value::Array(accounts) = accounts else {
            return Err("accounts");
        };
        return accounts.into_iter().map(parse_one).collect();
    }
    parse_one(value).map(|account| vec![account])
}

fn parse_one(value: Value) -> Result<ImportAccount, &'static str> {
    if value.get("authenticationKind").is_some() || value.get("credentials").is_some() {
        return parse_file(value);
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Document {
        authentication_kind: String,
        #[serde(default)]
        name: String,
        api_key: String,
        #[serde(default)]
        allow_independent_requests: bool,
    }
    let document: Document = serde_json::from_value(value).map_err(|_| "document")?;
    if document.authentication_kind != crate::profile::AUTHENTICATION_KIND
        || invalid_name(&document.name)
    {
        return Err("document");
    }
    Ok(ImportAccount {
        name: document.name,
        material: CredentialMaterial::new(document.api_key, document.allow_independent_requests)?,
    })
}

fn parse_file(value: Value) -> Result<ImportAccount, &'static str> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct FileCredentials {
        schema_version: u32,
        api_key: String,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct FileConnection {
        #[serde(default)]
        allow_independent_requests: bool,
    }
    let file: gateway_admin::model::credential_file::FileAccount<FileCredentials, FileConnection> =
        serde_json::from_value(value).map_err(|_| "file")?;
    if file.authentication_kind != crate::profile::AUTHENTICATION_KIND
        || file.credentials.schema_version != CREDENTIAL_SCHEMA_VERSION
        || invalid_name(&file.label)
    {
        return Err("file");
    }
    let allow = file
        .connection
        .is_some_and(|connection| connection.allow_independent_requests);
    Ok(ImportAccount {
        name: file.label,
        material: CredentialMaterial::new(file.credentials.api_key, allow)?,
    })
}

pub(crate) fn parse_update(value: Value) -> Result<UpdateConnection, &'static str> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Update {
        api_key: Option<String>,
        allow_independent_requests: Option<bool>,
    }
    let update: Update = serde_json::from_value(value).map_err(|_| "connection")?;
    Ok(UpdateConnection {
        api_key: update.api_key,
        allow_independent_requests: update.allow_independent_requests,
    })
}

fn invalid_name(name: &str) -> bool {
    name.len() > 512 || name.chars().any(char::is_control)
}
