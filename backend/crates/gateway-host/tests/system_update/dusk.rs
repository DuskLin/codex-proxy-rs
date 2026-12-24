//! 个人 Docker 更新源、发布身份、修订号排序及整组安装测试

use super::*;
use gateway_admin::model::system::SystemUpdateChannel as Channel;

const REPO: &str = "/repos/DuskLin/codex-proxy-rs/releases";
const TAG: &str = "dusk-v3.68.1.10";
const TARGET: &str = "3.68.1+dusk.10";

fn service(fixture: &Fixture, server: &MockServer) -> ProcessSystemOperations {
    let mut config = fixture.config(&format!("{}/repos", server.uri()));
    config.version = "3.68.1+dusk.9".to_owned();
    config.deployment_mode = "docker".to_owned();
    config.update_repository = Some("zyycn/codex-proxy-rs".to_owned());
    ProcessSystemOperations::new(CancellationToken::new(), config)
}

fn release(tag: &str) -> serde_json::Value {
    serde_json::json!({"tag_name":tag,"draft":false,"prerelease":false, "body":"Dusk"})
}

async fn mount(server: &MockServer, suffix: &str, data: serde_json::Value) {
    Mock::given(method("GET"))
        .and(path(format!("{REPO}/{suffix}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(data))
        .mount(server)
        .await;
}

#[tokio::test]
async fn personal_docker_updates_by_numeric_revision_and_rolls_back_as_a_group() {
    let fixture = Fixture::new();
    let server = MockServer::start().await;
    let service = service(&fixture, &server);
    let archive = release_archive(ArchiveKind::Safe);
    let name = archive_name("3.68.1-dusk.10");
    let checksums = format!("{}  {name}\n", hex::encode(Sha256::digest(&archive)));
    let mut data = release(TAG);
    data["assets"] = serde_json::json!([
        {"name":name,"size":archive.len(),"browser_download_url":format!("{}/archive",server.uri())},
        {"name":"checksums.txt","size":checksums.len(),"browser_download_url":format!("{}/checksums",server.uri())}
    ]);
    mount(&server, "latest", release(TAG)).await;
    mount(&server, &format!("tags/{TAG}"), data).await;
    for (endpoint, bytes) in [
        ("/archive", archive),
        ("/checksums", checksums.into_bytes()),
    ] {
        Mock::given(path(endpoint))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(bytes))
            .mount(&server)
            .await;
    }
    let detail = service
        .update_detail(SystemUpdateCheck::Refresh, None)
        .await
        .unwrap();
    assert_eq!(detail.policy.available_channels, [Channel::Stable]);
    assert!(detail.has_update);
    assert_eq!(detail.latest_version.as_deref(), Some(TARGET));
    assert_eq!(detail.notes.as_deref(), Some("Dusk"));
    assert!(service.version().await.unwrap().has_update);
    let status = complete_update(&service, TARGET).await;
    assert_eq!(
        status.operation.status,
        SystemOperationStatus::Succeeded,
        "{status:?}"
    );
    assert!(status.need_restart);
    assert_eq!(fs::read(fixture.executable()).unwrap(), b"new-binary");
    assert_eq!(
        fs::read(fixture.web().join("index.html")).unwrap(),
        b"new-web"
    );
    assert_eq!(
        fs::read(fixture.official().join("plugin-release-manifest.json")).unwrap(),
        b"new-manifest"
    );
    service
        .rollback(Arc::new(AllowingUpdatePreflight))
        .await
        .unwrap();
    assert_eq!(fs::read(fixture.executable()).unwrap(), b"old-binary");
    assert_eq!(
        fs::read(fixture.web().join("index.html")).unwrap(),
        b"old-web"
    );
    assert_eq!(
        fs::read(fixture.official().join("plugin-release-manifest.json")).unwrap(),
        OLD_RELEASE_MANIFEST.as_bytes()
    );
}

#[tokio::test]
async fn rejects_other_channels_and_non_upgrade_targets_before_network_access() {
    let fixture = Fixture::new();
    let server = MockServer::start().await;
    let dusk = service(&fixture, &server);
    assert!(
        dusk.update_detail(SystemUpdateCheck::Refresh, Some(Channel::Beta))
            .await
            .is_err()
    );
    for target in [
        "3.68.1+dusk.8",
        "3.68.1+dusk.9",
        "3.68.0+dusk.100",
        "3.68.2",
        "3.68.2+dusk.0",
        "3.68.2+dusk.01",
        "3.68.2-rc.1+dusk.1",
        "4.0.0+dusk.1",
    ] {
        assert!(
            dusk.perform_test_update(Some(target.to_owned()))
                .await
                .is_err(),
            "{target}"
        );
    }
    assert!(
        fixture
            .service(&server)
            .perform_test_update(Some("1.1.0+dusk.1".to_owned()))
            .await
            .is_err()
    );
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn latest_requires_a_public_personal_tag_and_exact_matching_assets() {
    for (tag, draft, pre) in [
        ("v3.68.2", false, false),
        ("dusk-v3.68.2.01", false, false),
        ("dusk-v4.0.0.1", false, false),
        (TAG, true, false),
        (TAG, false, true),
        (TAG, false, false),
    ] {
        let server = MockServer::start().await;
        let fixture = Fixture::new();
        let mut data = release(tag);
        data["draft"] = draft.into();
        data["prerelease"] = pre.into();
        mount(&server, "latest", data).await;
        mount(&server, &format!("tags/{TAG}"), release("v3.68.1")).await;
        let detail = service(&fixture, &server)
            .update_detail(SystemUpdateCheck::Refresh, None)
            .await
            .unwrap();
        assert!(!detail.has_update);
        assert!(detail.warning.is_some());
    }
}

#[tokio::test]
async fn next_base_resets_revision_but_install_still_requires_the_confirmed_target() {
    let fixture = Fixture::new();
    let server = MockServer::start().await;
    let service = service(&fixture, &server);
    let tag = "dusk-v3.68.2.1";
    let mut data = release(tag);
    data["assets"] = available_assets("3.68.2-dusk.1").into();
    mount(&server, "latest", release(tag)).await;
    mount(&server, &format!("tags/{tag}"), data).await;
    let detail = service
        .update_detail(SystemUpdateCheck::Refresh, None)
        .await
        .unwrap();
    assert!(detail.has_update);
    assert_eq!(detail.latest_version.as_deref(), Some("3.68.2+dusk.1"));
    server.reset().await;
    mount(&server, "latest", release("dusk-v3.68.2.2")).await;
    let status = complete_update(&service, "3.68.2+dusk.1").await;
    assert_eq!(status.operation.status, SystemOperationStatus::Failed);
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
    assert_eq!(fs::read(fixture.executable()).unwrap(), b"old-binary");
}
