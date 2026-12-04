use super::*;
use crate::{network::*, pairing::Invitation, storage};
use iroh::SecretKey;
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

struct Fixture(std::path::PathBuf);
impl Fixture {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("loki-mobile-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn workspace(&self) -> Workspace {
        Workspace::open(WorkspaceOptions::new(&self.0)).unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn huawei_steps_are_saved_by_source_and_date_without_an_account_store() {
    use crate::health::{HealthStepTotal, Metric, RecordQuery, SourceKind};

    let fixture = Fixture::new();
    let health = fixture.workspace().health();
    let record = |date: &str, steps| HealthStepTotal {
        date: date.into(),
        steps,
    };
    let date = "2026-12-01";

    assert_eq!(health.write("account-a", vec![record(date, 0)]).unwrap(), 1);
    assert_eq!(health.write("account-a", vec![record(date, 0)]).unwrap(), 0);
    assert_eq!(
        health.write("account-a", vec![record(date, 99)]).unwrap(),
        1
    );
    assert_eq!(
        health.write("account-b", vec![record(date, 37)]).unwrap(),
        1
    );
    assert!(
        health
            .write(
                "account-a",
                vec![record("2026-12-02", 8), record("2026-02-30", 10)]
            )
            .is_err()
    );

    let history = fixture.workspace().health();
    assert_eq!(history.pending_count().unwrap(), 2);
    let mut records = history
        .query(RecordQuery {
            metric: Some(Metric::Steps),
            ..Default::default()
        })
        .unwrap();
    records.sort_by(|a, b| a.value.partial_cmp(&b.value).unwrap());
    assert_eq!(records.len(), 2);
    assert!(records.iter().all(|row| row.date == date
        && row.source.id.starts_with("huawei_health:")
        && row.source.kind == SourceKind::HuaweiHealth));
    assert_ne!(records[0].source.id, records[1].source.id);
    assert_eq!([records[0].value, records[1].value], [37.0, 99.0]);
}

#[test]
fn trends_follow_metric_fixed_algorithms_and_report_insufficient_records() {
    use crate::health::{
        HealthStepTotal, Metric, RecordEntry, RecordKey, SourceKind, TrendDirection,
    };

    let fixture = Fixture::new();
    let health = fixture.workspace().health();

    // 步数：前 7 天日均 1000、后 7 天日均 2000，7 天窗口对比 → Up
    let base = chrono::NaiveDate::from_ymd_opt(2026, 11, 1).unwrap();
    let totals: Vec<HealthStepTotal> = (0..14)
        .map(|offset| HealthStepTotal {
            date: (base + chrono::Duration::days(offset)).to_string(),
            steps: if offset < 7 { 1000 } else { 2000 },
        })
        .collect();
    health.write("trend-account", totals).unwrap();

    // 血糖：5.0 → 5.2，变化 4% 低于 10% 阈值 → Flat
    let entry = |metric: Metric, key: &str, date: &str, value_scaled: i64| RecordEntry {
        key: RecordKey {
            source_id: "device-1".into(),
            stream_key: String::new(),
            source_record_key: key.into(),
        },
        source_kind: SourceKind::BleDevice,
        source_name: "测试设备".into(),
        metric,
        record_date: chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d").unwrap(),
        measured_at_ms: None,
        received_at_ms: 1,
        value_scaled,
        original_value: value_scaled.to_string(),
        original_unit: metric.scaled_unit().into(),
        measurement_key: None,
    };
    health
        .write_records(&[
            entry(Metric::BloodGlucose, "g1", "2026-11-01", 5000),
            entry(Metric::BloodGlucose, "g2", "2026-11-08", 5200),
            entry(Metric::UricAcid, "u1", "2026-11-08", 300),
        ])
        .unwrap();

    let trends = health.trends().unwrap();
    let direction = |metric: Metric| {
        trends
            .iter()
            .find(|trend| trend.metric == metric)
            .unwrap()
            .direction
    };
    assert_eq!(direction(Metric::Steps), Some(TrendDirection::Up));
    assert_eq!(direction(Metric::BloodGlucose), Some(TrendDirection::Flat));
    // 尿酸仅 1 条、睡眠与体重无记录 → 记录不足
    assert_eq!(direction(Metric::UricAcid), None);
    assert_eq!(direction(Metric::SleepDuration), None);
    assert_eq!(direction(Metric::BodyWeight), None);
}

#[tokio::test]
async fn health_device_session_serializes_fragmented_readings_and_commit() {
    use crate::health::{DeviceRegistration, SessionAction, device::DeviceSessionHandle};

    let fixture = Fixture::new();
    let health = fixture.workspace().health();
    let device = health
        .bind_device(DeviceRegistration {
            device_id: "ea19".into(),
            device_type: "sinocare_sn".into(),
            name: "血糖尿酸仪".into(),
        })
        .unwrap();
    let session =
        DeviceSessionHandle::new(health.start_device_session(&device.device_id).unwrap()).unwrap();
    assert_eq!(session.device().unwrap().device_id, device.device_id);
    // 握手请求
    assert!(matches!(session.step().unwrap(), SessionAction::Write(_)));

    // 以下帧取自 2026-12-03 真机抓包；概要帧分两片喂入，验证跨 feed 的帧缓冲。
    let handshake_response: [u8; 13] = [
        0x53, 0x4e, 0x0a, 0x20, 0x00, 0x0c, 0x1a, 0x0c, 0x03, 0x0f, 0x0a, 0x09, 0x81,
    ];
    let clock_ack: [u8; 15] = [
        0x53, 0x4e, 0x0c, 0x20, 0x00, 0x06, 0x1a, 0x0c, 0x03, 0x0f, 0x0a, 0x0a, 0x00, 0x01, 0x7f,
    ];
    let summary: [u8; 23] = [
        0x53, 0x4e, 0x14, 0x20, 0x02, 0x05, 0x01, 0x02, 0x00, 0x00, 0x04, 0x00, 0x01, 0x00, 0x1d,
        0x00, 0x01, 0x04, 0x00, 0x01, 0x00, 0x36, 0x9c,
    ];
    let detail: [u8; 31] = [
        0x53, 0x4e, 0x1c, 0x20, 0x02, 0x05, 0x02, 0x00, 0x36, 0x1a, 0x0c, 0x03, 0x0a, 0x2a, 0x0a,
        0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x01, 0x01, 0x16, 0x00, 0x02, 0xf0, 0x28, 0x02, 0x0d,
        0x24,
    ];
    // 详情响应时刻清零：模拟设备对已无记录的序号的无效回报
    let exhausted: [u8; 31] = [
        0x53, 0x4e, 0x1c, 0x20, 0x02, 0x05, 0x02, 0x00, 0x36, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x01, 0x01, 0x16, 0x00, 0x02, 0xf0, 0x28, 0x02, 0x0d,
        0xbd,
    ];

    session.feed(handshake_response.to_vec()).unwrap();
    assert!(matches!(session.step().unwrap(), SessionAction::Write(_))); // 校时
    session.feed(clock_ack.to_vec()).unwrap();
    assert!(matches!(session.step().unwrap(), SessionAction::Write(_))); // 概要请求

    assert!(session.feed(summary[..9].to_vec()).unwrap().is_empty());
    assert_eq!(session.commit().await.unwrap(), 0);
    assert!(session.feed(summary[9..].to_vec()).unwrap().is_empty());
    // 概要给出血糖与尿酸两个槽位，按设备回报顺序先回溯血糖
    assert!(matches!(session.step().unwrap(), SessionAction::Write(_))); // 血糖序号 29 详情查询

    // 血糖槽位没有效记录，转入尿酸槽位而不是收尾
    assert!(session.feed(exhausted.to_vec()).unwrap().is_empty());
    assert!(matches!(session.step().unwrap(), SessionAction::Write(_))); // 序号 54 详情查询

    assert_eq!(session.feed(detail.to_vec()).unwrap().len(), 1);
    assert!(matches!(session.step().unwrap(), SessionAction::Write(_))); // 序号 53 详情查询
    assert!(session.feed(exhausted.to_vec()).unwrap().is_empty());
    assert!(matches!(session.step().unwrap(), SessionAction::Done));

    assert_eq!(session.readings().unwrap().len(), 1);
    assert_eq!(session.commit().await.unwrap(), 1);
    assert_eq!(health.pending_count().unwrap(), 1);
    assert!(health.devices().unwrap()[0].last_sync_ms > 0);
}

fn invitation() -> Value {
    json!({"version":1,"pairing_id":uuid::Uuid::new_v4().to_string(),
        "endpoint_id":SecretKey::generate().public().to_string(),"relay_url":"https://relay.example/",
        "relay_token":"relay-secret","alpn":"loki-assistant/pair/1","pairing_token":"a".repeat(64),"expires_at":now()+300})
}
fn bound() -> BindingState {
    serde_json::from_value(
        json!({"status":"bound","credential":{"token":"b".repeat(64),"bound_at":1}}),
    )
    .unwrap()
}
fn unreachable_service(key: &SecretKey, id: iroh::EndpointId) -> Service {
    Service::new(
        key.clone(),
        id,
        "http://127.0.0.1:9/".into(),
        "test-token".into(),
    )
    .unwrap()
    .with_binding(bound())
}

#[test]
fn status_observers_share_reconnect_and_receive_its_result() {
    let fixture = Fixture::new();
    let workspace = fixture.workspace();
    let network = workspace.network();
    let computer = SecretKey::generate().public();
    // 让中转接受 TCP 连接但不完成握手，确保第二个订阅在重连期间加入。
    let relay = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let service = Service::new(
        SecretKey::generate(),
        computer,
        format!("http://{}/", relay.local_addr().unwrap()),
        "test-token".into(),
    )
    .unwrap()
    .with_binding(bound());
    workspace.set_local_network_available(false);
    network.set_service(service).unwrap();
    let watch = || {
        let (tx, rx) = std::sync::mpsc::channel();
        let subscription = workspace
            .watch_status(move |view| tx.send(serde_json::to_value(view).unwrap()).is_ok());
        (subscription, rx)
    };
    let next = |rx: &std::sync::mpsc::Receiver<Value>, connection: &str, reconnecting: bool| {
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        let mut seen = Vec::new();
        loop {
            let value = rx
                .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
                .unwrap_or_else(|error| {
                    panic!("等待 {connection}/{reconnecting} 失败：{error}，已收到 {seen:?}")
                });
            if value["connection"] == connection && value["reconnecting"] == reconnecting {
                return value;
            }
            seen.push(value);
        }
    };
    let (_first, first) = watch();
    next(&first, "local_network_unavailable", false);
    workspace.set_local_network_available(true);
    let started = next(&first, "checking", true);
    let (_joined, joined) = watch();
    assert_eq!(next(&joined, "checking", true), started);
    let first_sync = network.sync();
    let joined_sync = network.sync();
    workspace.reconnect();
    workspace.reconnect();
    drop(relay);
    let failure = next(&first, "relay_unavailable", false);
    assert_eq!(next(&joined, "relay_unavailable", false), failure);
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap()
        .block_on(async {
            let (first, joined) = tokio::time::timeout(Duration::from_secs(1), async {
                tokio::join!(first_sync, joined_sync)
            })
            .await
            .unwrap();
            assert_eq!(first, joined);
            assert_eq!(
                serde_json::to_value(first.unwrap_err()).unwrap(),
                failure["error"]
            );
        });
    assert!(first.recv_timeout(Duration::from_millis(100)).is_err());
    workspace.reconnect();
    workspace.reconnect();
    let restarted = next(&first, "relay_unavailable", true);
    assert_eq!(next(&joined, "relay_unavailable", true), restarted);
    workspace.set_local_network_available(false);
    next(&first, "local_network_unavailable", false);
    next(&joined, "local_network_unavailable", false);
}
fn request(
    network: &Network,
    timeout: Duration,
) -> (RequestHandle, std::sync::mpsc::Receiver<ResponsError>) {
    let (sender, receiver) = std::sync::mpsc::channel();
    let handle = network.request::<Value, _, _>(
        ServiceRequest::get("/network/session"),
        RequestOptions { timeout },
        |_| panic!("请求不得成功"),
        move |error| {
            let _ = sender.send(error);
        },
    );
    (handle, receiver)
}
fn error_value(receiver: std::sync::mpsc::Receiver<ResponsError>) -> Value {
    serde_json::to_value(receiver.recv_timeout(Duration::from_secs(3)).unwrap()).unwrap()
}

#[test]
fn invitation_and_bound_state_require_protocol_data() {
    assert!(Invitation::parse("https://example.org").is_err());
    let valid = invitation();
    assert!(Invitation::parse(&valid.to_string()).is_ok());
    for (key, value) in [
        ("version", json!(2)),
        ("alpn", json!("other/1")),
        ("endpoint_id", json!("invalid")),
        ("pairing_id", json!("invalid")),
        ("pairing_token", json!("A".repeat(64))),
        ("expires_at", json!(now() - 1)),
        ("relay_url", json!("https://user:password@relay.example/")),
        ("relay_token", json!(" ")),
    ] {
        let mut invalid = valid.clone();
        invalid[key] = value;
        assert!(Invitation::parse(&invalid.to_string()).is_err(), "{key}");
    }
    for invalid in [
        json!({"status":"bound"}),
        json!({"status":"bound","credential":{"token":"fake","bound_at":1}}),
        json!({"status":"unbound","credential":{"token":"a".repeat(64),"bound_at":1}}),
    ] {
        assert!(serde_json::from_value::<BindingState>(invalid).is_err());
    }
    assert!(!format!("{:?}", bound()).contains(&"b".repeat(64)));
}

#[test]
fn application_owns_records_and_workspace_never_selects_a_service() {
    let fixture = Fixture::new();
    let workspace = fixture.workspace();
    let state = json!({"computers":[{"endpoint_id":"app-owned"}],"selected_endpoint_id":"app-owned","device_name":"手机"});
    assert_eq!(
        workspace.execute("save_state", &state.to_string())["ok"],
        true
    );
    let identity = workspace.execute("load_state", "")["endpoint_id"].clone();
    workspace.execute("stop", "");
    drop(workspace);
    let restored = fixture.workspace();
    let loaded = restored.execute("load_state", "");
    assert_eq!(loaded["state"], state);
    assert_eq!(loaded["endpoint_id"], identity);
    assert!(!restored.network().has_service());
    let secret = storage::load(&fixture.0.join("devices.json"))
        .unwrap()
        .secret_key;
    assert!(!loaded.to_string().contains(&secret));
    assert_eq!(
        restored.execute("save_state", r#"{"secret_key":"replace"}"#)["ok"],
        false
    );
    assert_eq!(
        storage::load(&fixture.0.join("devices.json"))
            .unwrap()
            .secret_key,
        secret
    );
    assert_eq!(
        fs::metadata(fixture.0.join("devices.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
}

#[test]
fn damaged_or_symlinked_storage_is_preserved() {
    let fixture = Fixture::new();
    let path = fixture.0.join("devices.json");
    fs::write(&path, "broken").unwrap();
    assert!(Workspace::open(WorkspaceOptions::new(&fixture.0)).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), "broken");
    fs::remove_file(&path).unwrap();
    let target = fixture.0.join("target.json");
    fs::write(&target, "preserve").unwrap();
    symlink(&target, &path).unwrap();
    assert!(Workspace::open(WorkspaceOptions::new(&fixture.0)).is_err());
    assert_eq!(fs::read_to_string(target).unwrap(), "preserve");
}

#[test]
fn missing_unbound_invalid_and_transport_failures_are_distinct_unions() {
    let fixture = Fixture::new();
    let workspace = fixture.workspace();
    let network = workspace.network();
    assert!(Arc::ptr_eq(&network, &workspace.network()));
    let (_, receiver) = request(&network, Duration::from_secs(10));
    let error = error_value(receiver);
    assert_eq!(error["kind"], "not_configured");
    assert_eq!(error["reason"], "service_not_set");
    let key = SecretKey::generate();
    let id = SecretKey::generate().public();
    network
        .set_service(
            Service::new(
                key.clone(),
                id,
                "http://127.0.0.1:9/".into(),
                "token".into(),
            )
            .unwrap(),
        )
        .unwrap();
    let (_, receiver) = request(&network, Duration::from_secs(10));
    let error = error_value(receiver);
    assert_eq!(error["kind"], "not_bound");
    assert_eq!(error["reason"], "binding_required");
    assert_eq!(error["outcome"], "not_sent");
    network.set_service(unreachable_service(&key, id)).unwrap();
    let (_, receiver) = request(&network, Duration::from_millis(1));
    let error = error_value(receiver);
    assert_eq!(error["kind"], "invalid_request");
    assert_eq!(error["reason"], "invalid_timeout");
    let (_, receiver) = request(&network, Duration::from_secs(1));
    let error = error_value(receiver);
    assert_eq!(error["kind"], "network");
    assert!(matches!(
        error["reason"].as_str(),
        Some("request_timeout" | "connect_failed")
    ));
}

#[test]
fn network_replaces_the_only_service_and_restores_full_configuration() {
    let fixture = Fixture::new();
    let workspace = fixture.workspace();
    let network = workspace.network();
    let config = json!({"endpoint_id":SecretKey::generate().public().to_string(),"relay_url":"https://relay.example/","relay_token":"relay-secret","binding":bound()});
    assert_eq!(
        workspace.execute("set_service", &config.to_string())["ok"],
        true
    );
    let snapshot = workspace.execute("service", "")["service"].clone();
    for key in ["endpoint_id", "relay_url", "relay_token", "binding"] {
        assert_eq!(snapshot[key], config[key]);
    }
    let generation = network.generation();
    assert_eq!(
        workspace.execute("set_service", &config.to_string())["ok"],
        true
    );
    assert_eq!(network.generation(), generation);
    let mut other = config.clone();
    other["endpoint_id"] = json!(SecretKey::generate().public().to_string());
    assert_eq!(
        workspace.execute("set_service", &other.to_string())["ok"],
        true
    );
    assert_eq!(
        workspace.execute("service", "")["service"]["endpoint_id"],
        other["endpoint_id"]
    );
    network.clear_service();
    assert!(network.service().is_none());
}

#[test]
fn cancellation_switch_and_shutdown_preserve_separate_reasons() {
    let fixture = Fixture::new();
    let workspace = fixture.workspace();
    let network = workspace.network();
    let key = SecretKey::generate();
    let id = SecretKey::generate().public();
    network.set_service(unreachable_service(&key, id)).unwrap();
    let (handle, receiver) = request(&network, Duration::from_secs(10));
    handle.cancel();
    handle.cancel();
    let error = error_value(receiver);
    assert_eq!(error["kind"], "cancelled");
    assert_eq!(error["reason"], "user_requested");
    let (_, disconnected) = request(&network, Duration::from_secs(10));
    let (done, stream) = std::sync::mpsc::channel();
    let _sse = network.request_sse::<crate::network::SseEvent<Value>>(
        ServiceRequest::get("/status"),
        crate::network::SseRequestOptions::default(),
        |_| panic!("请求不得成功"),
        move |result| {
            let _ = done.send(result.unwrap_err());
        },
    );
    workspace.set_local_network_available(false);
    for failure in [error_value(disconnected), error_value(stream)] {
        assert_eq!(failure["reason"], "connection_lost");
        assert_eq!(failure["outcome"], "not_sent");
    }
    workspace.set_local_network_available(true);
    let (_, receiver) = request(&network, Duration::from_secs(10));
    network.clear_service();
    assert_eq!(error_value(receiver)["reason"], "service_changed");
    network.set_service(unreachable_service(&key, id)).unwrap();
    let (_, receiver) = request(&network, Duration::from_secs(10));
    assert_eq!(workspace.execute("stop", "")["ok"], true);
    assert_eq!(error_value(receiver)["reason"], "network_closed");
    assert_eq!(workspace.execute("stop", "")["ok"], true);
    drop(workspace);
    let (_, receiver) = request(&network, Duration::from_secs(10));
    assert_eq!(error_value(receiver)["reason"], "network_closed");
}

#[test]
fn agent_shell_waits_until_connected_and_cancels_when_the_target_changes() {
    let fixture = Fixture::new();
    let workspace = fixture.workspace();
    let network = workspace.network();
    let relay = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let computer = SecretKey::generate().public();
    let service = Service::new(
        SecretKey::generate(),
        computer,
        format!("http://{}/", relay.local_addr().unwrap()),
        "test-token".into(),
    )
    .unwrap()
    .with_binding(bound());
    workspace.set_local_network_available(false);
    network.set_service(service).unwrap();
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap()
        .block_on(async {
            let shell = workspace.agent_shell();
            let endpoint = computer.to_string();
            let request = shell.list_agents(&endpoint);
            tokio::pin!(request);
            assert!(tokio::time::timeout(Duration::from_millis(100), &mut request).await.is_err());
            // 本机网络可用后，中转仍未完成握手，Agent Shell 继续等待。
            workspace.set_local_network_available(true);
            assert!(tokio::time::timeout(Duration::from_millis(100), &mut request).await.is_err());
            network.clear_service();
            let error = tokio::time::timeout(Duration::from_secs(1), request).await.unwrap().err().unwrap();
            assert!(matches!(error, ResponsError::Cancelled(error) if error.reason == crate::error::CancelledReason::ServiceChanged));
        });
}

fn auto_service(key: &SecretKey, qr: &Value) -> Service {
    Service::new(
        key.clone(),
        qr["endpoint_id"].as_str().unwrap().parse().unwrap(),
        qr["relay_url"].as_str().unwrap().into(),
        qr["relay_token"].as_str().unwrap().into(),
    )
    .unwrap()
    .with_auto_binding(AutoBinding {
        invitation: serde_json::from_value(qr.clone()).unwrap(),
        device_name: "测试手机".into(),
    })
}
fn settled(network: &Network) -> ServiceState {
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    loop {
        let service = network.service().unwrap();
        if !matches!(service.binding, BindingState::Binding) {
            return service;
        }
        assert!(std::time::Instant::now() < deadline, "自动绑定未及时完成");
        std::thread::yield_now();
    }
}

#[test]
fn setting_unbound_service_automatically_binds_and_retains_failure_for_ui() {
    let fixture = Fixture::new();
    let workspace = fixture.workspace();
    let network = workspace.network();
    let key = SecretKey::generate();
    let mut qr = invitation();
    qr["expires_at"] = json!(now() - 1);
    network.set_service(auto_service(&key, &qr)).unwrap();
    let state = settled(&network);
    assert!(
        matches!(&state.binding, BindingState::Failed { error: ResponsError::InvalidRequest(failure) } if failure.reason == InvalidRequestReason::ExpiredInvitation)
    );
    assert!(state.auto_binding.is_none());
    let view = serde_json::to_value(&state).unwrap();
    assert_eq!(view["binding"]["error"]["reason"], "expired_invitation");
    assert!(
        !view
            .to_string()
            .contains(qr["pairing_token"].as_str().unwrap())
    );
    assert!(view["binding"]["error"]["request_id"].is_string());
    assert_eq!(workspace.execute("bind", "")["ok"], false);
    let (_, receiver) = request(&network, Duration::from_secs(1));
    assert_eq!(error_value(receiver)["kind"], "not_bound");
    assert_eq!(
        serde_json::to_value(network.service().unwrap().binding).unwrap(),
        view["binding"]
    );
    // 已记录的失败可序列化恢复；恢复失败不重新发送一次性邀请。
    network
        .set_service(
            Service::new(
                key,
                state.endpoint_id.parse().unwrap(),
                state.relay_url,
                state.relay_token,
            )
            .unwrap()
            .with_binding(state.binding),
        )
        .unwrap();
    assert!(matches!(
        network.service().unwrap().binding,
        BindingState::Failed { .. }
    ));
}

#[test]
fn binding_in_progress_is_single_and_cancelled_on_switch_or_shutdown() {
    let fixture = Fixture::new();
    let workspace = fixture.workspace();
    let network = workspace.network();
    let key = SecretKey::generate();
    let mut qr = invitation();
    qr["relay_url"] = json!("http://127.0.0.1:9/");
    network.set_service(auto_service(&key, &qr)).unwrap();
    assert!(matches!(
        network.service().unwrap().binding,
        BindingState::Binding
    ));
    let generation = network.generation();
    network.set_service(auto_service(&key, &qr)).unwrap();
    assert_eq!(network.generation(), generation);
    let (_, receiver) = request(&network, Duration::from_secs(1));
    assert_eq!(error_value(receiver)["kind"], "not_bound");
    assert!(matches!(
        network.service().unwrap().binding,
        BindingState::Binding
    ));
    let other = SecretKey::generate().public();
    network
        .set_service(unreachable_service(&key, other))
        .unwrap();
    assert_eq!(network.service().unwrap().endpoint_id, other.to_string());
    workspace.execute("stop", "");
    assert!(network.service().is_none());
}

#[test]
fn debug_http_dispatches_registered_paths_and_methods() {
    use std::{
        io::{Read, Write},
        net::TcpStream,
    };

    let fixture = Fixture::new();
    let workspace = Arc::new(fixture.workspace());
    let responder = Arc::downgrade(&workspace);
    workspace
        .register_http_route(
            "/test/custom",
            &["GET".into(), "POST".into()],
            Box::new(move |id, method, body| {
                let Some(workspace) = responder.upgrade() else {
                    return false;
                };
                let response = json!({ "method": method, "body": body });
                workspace.respond_http(id, 200, &response.to_string());
                true
            }),
        )
        .unwrap();
    let address = workspace.start_http_server(0).unwrap();
    let request = |method: &str, path: &str, body: &str| {
        let mut stream = TcpStream::connect(address).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        write!(
            stream,
            "{method} {path} HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        response
    };
    let response = request("POST", "/test/custom", "已注册");
    let (headers, body) = response.split_once("\r\n\r\n").unwrap();
    assert!(headers.starts_with("HTTP/1.1 200"));
    assert_eq!(
        serde_json::from_str::<Value>(body).unwrap(),
        json!({
            "method": "POST", "body": "已注册"
        })
    );
    let response = request("PUT", "/test/custom", "");
    assert!(response.starts_with("HTTP/1.1 405"));
    assert!(response.contains("allow: GET, POST"));
    assert!(request("GET", "/api/v1/ui/navigation", "").starts_with("HTTP/1.1 404"));
}

#[test]
fn concurrent_workspace_shutdown_closes_http_and_rejects_restart() {
    let fixture = Fixture::new();
    let workspace = fixture.workspace();
    let address = workspace.start_http_server(0).unwrap();
    std::thread::scope(|scope| {
        scope.spawn(|| workspace.shutdown());
        workspace.shutdown();
    });
    assert!(std::net::TcpStream::connect(address).is_err());
    assert_eq!(
        workspace.start_http_server(0).unwrap_err(),
        "工作空间已停止"
    );
    assert!(
        workspace
            .register_http_route("/test", &["GET".into()], Box::new(|_, _, _| true))
            .is_err()
    );
}
