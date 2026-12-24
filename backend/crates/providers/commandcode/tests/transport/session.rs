//! 会话标识约束

#[path = "../../src/transport/session.rs"]
mod identity;

use serde_json::{Map, Value};

#[test]
fn session_id_rejects_placeholders_and_stays_stable() {
    assert_eq!(identity::usable_session("  conv-1  "), Some("conv-1"));
    assert_eq!(identity::usable_session("null"), None);
    assert_eq!(identity::usable_session("undefined"), None);
    assert_eq!(identity::usable_session("你好"), None);
    let first = identity::generated_session_id("req_123");
    let second = identity::generated_session_id("req_123");
    assert_eq!(first, second);
    assert!(identity::usable_session(&first).is_some());
}

#[test]
fn resolve_session_prefers_command_code_header_and_rejects_placeholders() {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use serde_json::json;

    let headers = json!([
        ["CommandCode-Session-Id", STANDARD.encode("conv-1")],
        ["session-id", STANDARD.encode("other")],
    ]);
    let context = json!({"opaque_request_headers": headers, "session_id": "null"})
        .as_object()
        .unwrap()
        .clone();
    let body = serde_json::Map::new();
    assert_eq!(
        identity::resolve_session(&body, &context).as_deref(),
        Some("conv-1"),
    );

    let context = json!({"session_id": "undefined"})
        .as_object()
        .unwrap()
        .clone();
    assert_eq!(identity::resolve_session(&body, &context), None);
    let mut combined = header_context(&[
        ("commandcode-session-id", "null"),
        ("x-claude-code-session-id", "  "),
        ("session-id", "undefined"),
        ("X-Session-Id", "zcode-conversation"),
    ]);
    combined.insert("session_id".into(), json!("undefined"));
    assert_eq!(
        identity::resolve_session(&body, &combined).as_deref(),
        Some("zcode-conversation")
    );
}

#[test]
fn resolve_session_reads_harness_sources_without_treating_request_ids_as_sessions() {
    use serde_json::json;

    let headers = [
        ("X-Claude-Code-Session-Id", "claude-session"),
        ("session-id", "codex-session"),
        ("session_id", "codex-legacy"),
        ("x-grok-session-id", "grok-session"),
        ("x-opencode-session", "opencode-session"),
        ("x-session-affinity", "pi-session"),
        ("x-deepseek-harness-session-id", "deepseek-session"),
        ("agent-session-id", "goose-session"),
        ("x-session-id", "zcode-session"),
    ];
    for (name, expected) in headers {
        let context = header_context(&[(name, expected)]);
        assert_eq!(
            identity::resolve_session(&Map::new(), &context).as_deref(),
            Some(expected),
            "{name}",
        );
    }

    let cache_body = json!({"prompt_cache_key": "session_8fc31a75-e960-44cc-a011-cbdfebbc00a6"})
        .as_object()
        .unwrap()
        .clone();
    assert_eq!(
        identity::resolve_session(&cache_body, &Map::new()).as_deref(),
        Some("session_8fc31a75-e960-44cc-a011-cbdfebbc00a6"),
    );
    let message_body =
        json!({"metadata": {"user_id": "session_4ed2e6a3-4472-4360-af77-14d1eeb13270"}})
            .as_object()
            .unwrap()
            .clone();
    assert_eq!(
        identity::resolve_session(&message_body, &Map::new()).as_deref(),
        Some("session_4ed2e6a3-4472-4360-af77-14d1eeb13270"),
    );

    let preferred = header_context(&[("x-session-id", "header-session")]);
    let both = json!({"prompt_cache_key": "session_body"})
        .as_object()
        .unwrap()
        .clone();
    assert_eq!(
        identity::resolve_session(&both, &preferred).as_deref(),
        Some("header-session"),
    );

    let ignored = json!({
        "prompt_cache_key": "null",
        "metadata": {"user_id": "ordinary-user-id"}
    })
    .as_object()
    .unwrap()
    .clone();
    let request_id = header_context(&[("x-client-request-id", "request-only")]);
    assert_eq!(identity::resolve_session(&ignored, &request_id), None);
}

fn header_context(headers: &[(&str, &str)]) -> Map<String, Value> {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use serde_json::json;

    let encoded: Vec<Vec<String>> = headers
        .iter()
        .map(|(name, value)| vec![(*name).to_owned(), STANDARD.encode(value)])
        .collect();
    json!({"opaque_request_headers": encoded})
        .as_object()
        .unwrap()
        .clone()
}

#[test]
fn affinity_separates_clients_protocols_and_cache_hints() {
    use gateway_core::policy::ClientApiKeyId;
    let body = serde_json::json!({"prompt_cache_key":"shared"});
    let body = body.as_object().unwrap();
    let explicit =
        identity::resolve_identity(body, &header_context(&[("session-id", "shared")])).unwrap();
    let cache = identity::resolve_identity(body, &Map::new()).unwrap();
    assert_eq!(explicit.id, cache.id);
    assert!(!explicit.cache_only);
    assert!(cache.cache_only);
    let client = ClientApiKeyId::new("key_one").unwrap();
    let key = explicit.affinity_key(&client, "openai").unwrap();
    assert_ne!(key, cache.affinity_key(&client, "openai").unwrap());
    assert_ne!(key, explicit.affinity_key(&client, "anthropic").unwrap());
    assert_ne!(
        key,
        explicit
            .affinity_key(&ClientApiKeyId::new("key_two").unwrap(), "openai")
            .unwrap()
    );
    let same = identity::resolve_identity(
        &Map::new(),
        &header_context(&[("commandcode-session-id", "shared")]),
    )
    .unwrap();
    assert_eq!(key, same.affinity_key(&client, "openai").unwrap());
}

#[test]
fn outbound_session_is_stable_and_scoped_to_client_and_actual_account() {
    use gateway_core::{account::ProviderAccountId, policy::ClientApiKeyId};
    let derive = |key: &str, account: &str, session: &str, generated| {
        identity::outbound_session_id(
            &ClientApiKeyId::new(key).unwrap(),
            &ProviderAccountId::new(account).unwrap(),
            session,
            generated,
        )
    };
    let original = derive("key_one", "acct_one", "shared", false);
    assert_eq!(identity::usable_session(&original), Some(original.as_str()));
    assert_eq!(original, derive("key_one", "acct_one", "shared", false));
    for other in [
        derive("key_two", "acct_one", "shared", false),
        derive("key_one", "acct_two", "shared", false),
        derive("key_one", "acct_one", "other", false),
        derive("key_one", "acct_one", "shared", true),
    ] {
        assert_ne!(original, other);
    }
}

#[test]
fn zdr_requires_an_explicit_opt_in_even_with_duplicate_headers() {
    assert!(!identity::requests_zdr(&Map::new()));
    assert!(!identity::requests_zdr(&header_context(&[
        ("x-cmd-zdr", "0"),
        ("x-other", "1")
    ])));
    assert!(identity::requests_zdr(&header_context(&[
        ("x-cmd-zdr", "0"),
        ("X-Cmd-Zdr", " 1 ")
    ])));
}
