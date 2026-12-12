//! Driver 行为与协议回归测试。
//!
//! 使用本地模拟 RPC 验证参数、引用清理、查询截止时间、API Level 和输入序列；
//! 纯数据测试覆盖设备输出、Ability 排序与 daemon 匹配。该模块通过 `cfg(test)` 加载，
//! 真机操作单独位于 `tests/smoke.rs`。

use super::app::{parse_ability_infos, select_main_ability, shell_quote};
use super::device::{parse_screen_state, parse_wlan_ip, should_toggle_for_screen_off};
use super::session::{extract_four_part_version, singleness_pids};
use super::*;
use crate::hdc::{CommandOutput, HdcRunner};
use crate::rpc::ApiDialect;
use crate::types::{AppIdentifier, Position, ScreenState};
use crate::{DriverError, Gesture, GesturePath, NormalizedPoint};
use serde_json::json;
use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::sync::Mutex as TokioMutex;

struct HdcStep {
    arguments: Vec<String>,
    result: crate::Result<CommandOutput>,
}

fn shell_output_step(command: &str, stdout: &str, stderr: &str) -> HdcStep {
    HdcStep {
        arguments: vec!["shell".into(), command.into()],
        result: Ok(CommandOutput {
            stdout: stdout.into(),
            stderr: stderr.into(),
            status: 0,
        }),
    }
}

fn shell_step(command: &str, stdout: &str) -> HdcStep {
    shell_output_step(command, stdout, "")
}

fn shell_status_step(command: &str, stdout: &str, stderr: &str, status: i32) -> HdcStep {
    HdcStep {
        arguments: vec!["shell".into(), command.into()],
        result: Ok(CommandOutput {
            stdout: stdout.into(),
            stderr: stderr.into(),
            status,
        }),
    }
}

fn install_step(options: &[&str], package: &str) -> HdcStep {
    let mut arguments = vec!["install".to_owned()];
    arguments.extend(options.iter().map(|option| (*option).to_owned()));
    arguments.push(package.to_owned());
    HdcStep {
        arguments,
        result: Ok(CommandOutput {
            stdout: String::new(),
            stderr: String::new(),
            status: 0,
        }),
    }
}

async fn mock_hdc_driver(steps: Vec<HdcStep>) -> (HmDriver, Arc<StdMutex<VecDeque<HdcStep>>>) {
    let pending = Arc::new(StdMutex::new(VecDeque::from(steps)));
    let handler_pending = pending.clone();
    let hdc = HdcRunner::with_test_handler(move |arguments| {
        let arguments: Vec<_> = arguments
            .iter()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect();
        let expected = handler_pending
            .lock()
            .unwrap()
            .pop_front()
            .expect("非预期 HDC 调用");
        assert_eq!(arguments, expected.arguments);
        expected.result
    });
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let rpc = RpcClient::connect(
        listener.local_addr().unwrap().port(),
        Duration::from_secs(1),
        Duration::from_secs(1),
        4096,
    )
    .await
    .unwrap();
    let mut driver = HmDriver::with_test_rpc(rpc, ApiDialect::Modern);
    driver.with_test_hdc(hdc);
    (driver, pending)
}

#[test]
fn extracts_one_strict_four_part_version() {
    assert_eq!(
        extract_four_part_version("UITest version 6.0.2.2\n").unwrap(),
        "6.0.2.2"
    );
    assert!(matches!(
        extract_four_part_version("6.0.2"),
        Err(DriverError::InvalidUitestVersion)
    ));
    assert!(matches!(
        extract_four_part_version("6.0.2.2 6.0.2.3"),
        Err(DriverError::InvalidUitestVersion)
    ));
}

#[test]
fn only_matches_exact_singleness_process() {
    let output =
        "shell 100 1 0 uitest start-daemon singleness\nshell 101 1 0 uitest start-daemon demo\n";
    assert_eq!(singleness_pids(output).collect::<Vec<_>>(), vec!["100"]);
}

#[test]
fn discovers_and_ranks_all_abilities() {
    let value = json!({
        "mainEntry": "entry",
        "hapModuleInfos": [
            {
                "moduleName": "feature",
                "mainAbility": "FeatureAbility",
                "abilityInfos": [{"name": "FeatureAbility", "moduleName": "feature", "skills": []}]
            },
            {
                "moduleName": "entry",
                "mainAbility": "EntryAbility",
                "abilityInfos": [
                    {"name": "OtherAbility", "moduleName": "entry", "skills": []},
                    {"name": "EntryAbility", "moduleName": "entry", "skills": [{"actions": ["action.system.home"]}]}
                ]
            }
        ]
    });
    let abilities = parse_ability_infos(&value);
    assert_eq!(abilities.len(), 3);
    let selected = select_main_ability(abilities).unwrap();
    assert_eq!(selected.name, "EntryAbility");
    assert!(selected.is_launcher);
    assert_eq!(selected.raw["moduleName"], "entry");
}

#[test]
fn discovers_abilities_inside_wrapped_result() {
    let value = json!({
        "result": {
            "mainEntry": "entry",
            "hapModuleInfos": [{
                "moduleName": "entry",
                "mainAbility": "EntryAbility",
                "abilityInfos": [
                    {"name": "EntryAbility", "moduleName": "entry", "skills": []},
                    {"name": "ShareAbility", "moduleName": "entry", "skills": []}
                ]
            }]
        }
    });
    let abilities = parse_ability_infos(&value);
    assert_eq!(abilities.len(), 2);
    assert_eq!(abilities[0].main_module.as_deref(), Some("entry"));
    assert_eq!(abilities[1].name, "ShareAbility");
}

#[test]
fn parses_screen_state_and_non_loopback_ip() {
    assert_eq!(
        parse_screen_state("Current State: AWAKE\n").unwrap(),
        ScreenState::Awake
    );
    assert_eq!(
        parse_wlan_ip("inet addr:127.0.0.1\ninet 192.168.1.20 netmask 255.255.255.0").unwrap(),
        Some("192.168.1.20".parse().unwrap())
    );
    assert_eq!(
        parse_wlan_ip(
            "rmnet0 Link encap:Ethernet\n  inet addr:10.0.0.2\n\nwlan0 Link encap:Ethernet\n  inet addr:192.168.1.20\n"
        )
        .unwrap(),
        Some("192.168.1.20".parse().unwrap())
    );
}

#[test]
fn screen_off_only_toggles_an_awake_display() {
    assert!(should_toggle_for_screen_off(&ScreenState::Awake).unwrap());
    assert!(!should_toggle_for_screen_off(&ScreenState::Sleep).unwrap());
    assert!(!should_toggle_for_screen_off(&ScreenState::Inactive).unwrap());
    assert!(should_toggle_for_screen_off(&ScreenState::Unknown("DOZE".into())).is_err());
}

#[tokio::test]
async fn display_size_for_checks_api_level_and_sends_display_id() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let calls = Arc::new(TokioMutex::new(Vec::new()));
    let server_calls = calls.clone();
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (reader, mut writer) = stream.into_split();
        let mut lines = BufReader::new(reader).lines();
        let request: serde_json::Value =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        server_calls.lock().await.push((
            request["params"]["api"].clone(),
            request["params"]["args"].clone(),
        ));
        let response = json!({
            "request_id": request["request_id"],
            "result": {"x": 1200, "y": 800},
            "exception": null
        });
        writer
            .write_all(serde_json::to_string(&response).unwrap().as_bytes())
            .await
            .unwrap();
        writer.write_all(b"\n").await.unwrap();
    });
    let rpc = RpcClient::connect(port, Duration::from_secs(1), Duration::from_secs(1), 4096)
        .await
        .unwrap();
    let driver = HmDriver::with_test_rpc_api_level(rpc, ApiDialect::Modern, Some(18));
    assert_eq!(
        driver.display_size_for(2).await.unwrap(),
        crate::DisplaySize {
            width: 1200,
            height: 800
        }
    );
    assert_eq!(
        *calls.lock().await,
        vec![(json!("Driver.getDisplaySize"), json!([2]))]
    );

    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _connection = listener.accept().await.unwrap();
        std::future::pending::<()>().await;
    });
    let rpc = RpcClient::connect(port, Duration::from_secs(1), Duration::from_secs(1), 4096)
        .await
        .unwrap();
    let legacy = HmDriver::with_test_rpc_api_level(rpc, ApiDialect::Modern, Some(17));
    assert!(matches!(
        legacy.display_size_for(1).await,
        Err(DriverError::Unsupported(_))
    ));
    assert!(matches!(
        legacy.display_size_for(0).await,
        Err(DriverError::InvalidArgument(_))
    ));
}

#[tokio::test]
async fn generic_wait_honors_condition_and_deadline() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _connection = listener.accept().await.unwrap();
        std::future::pending::<()>().await;
    });
    let rpc = RpcClient::connect(port, Duration::from_secs(1), Duration::from_secs(1), 1024)
        .await
        .unwrap();
    let driver = HmDriver::with_test_rpc(rpc, ApiDialect::Modern);
    let attempts = std::sync::atomic::AtomicUsize::new(0);
    assert!(
        driver
            .wait_until_with_interval(Duration::from_secs(1), Duration::from_millis(1), || async {
                Ok(attempts.fetch_add(1, Ordering::Relaxed) >= 2)
            },)
            .await
            .unwrap()
    );
    let started = tokio::time::Instant::now();
    assert!(
        !driver
            .wait_until_with_interval(
                Duration::from_millis(20),
                Duration::from_millis(2),
                || async { Ok(false) },
            )
            .await
            .unwrap()
    );
    assert!(started.elapsed() < Duration::from_millis(150));
}

#[tokio::test]
async fn selector_wait_cancels_a_slow_rpc_at_its_total_deadline() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (reader, _writer) = stream.into_split();
        let mut lines = BufReader::new(reader).lines();
        let _ = lines.next_line().await;
        tokio::time::sleep(Duration::from_secs(1)).await;
    });
    let rpc = RpcClient::connect(port, Duration::from_secs(1), Duration::from_secs(1), 1024)
        .await
        .unwrap();
    let driver = HmDriver::with_test_rpc(rpc, ApiDialect::Modern);
    let started = tokio::time::Instant::now();
    assert!(matches!(
        driver
            .wait_for(&crate::Selector::new(), Duration::from_millis(20))
            .await,
        Err(DriverError::ElementNotFound)
    ));
    assert!(started.elapsed() < Duration::from_millis(150));
}

#[tokio::test]
async fn invalid_component_arrays_queue_references_already_returned() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (reader, mut writer) = stream.into_split();
        let mut lines = BufReader::new(reader).lines();
        let request: serde_json::Value =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        let response = json!({
            "request_id": request["request_id"],
            "result": ["Component#1", 7],
            "exception": null
        });
        writer
            .write_all(serde_json::to_string(&response).unwrap().as_bytes())
            .await
            .unwrap();
        writer.write_all(b"\n").await.unwrap();
    });
    let rpc = RpcClient::connect(port, Duration::from_secs(1), Duration::from_secs(1), 1024)
        .await
        .unwrap();
    let driver = HmDriver::with_test_rpc(rpc, ApiDialect::Modern);
    assert!(matches!(
        driver.find_remote_references(&crate::Selector::new()).await,
        Err(DriverError::Protocol(_))
    ));
    assert_eq!(driver.queued_reference_count(), 1);
}

#[test]
fn quotes_device_shell_url_as_one_argument() {
    assert_eq!(
        shell_quote("https://example.com/a'b"),
        "'https://example.com/a'\\''b'"
    );
}

#[tokio::test]
async fn start_app_delegates_empty_params_and_quotes_each_param_in_order() {
    let bundle = AppIdentifier::new("com.example.app").unwrap();
    let (driver, pending) = mock_hdc_driver(vec![
        shell_step("aa start -a EntryAbility -b com.example.app", ""),
        shell_step(
            "aa start -a EntryAbility -b com.example.app '--flag' 'value with spaces' 'quote'\\''value'",
            "",
        ),
    ])
    .await;

    driver
        .start_app(&bundle, Some("EntryAbility"))
        .await
        .unwrap();
    driver
        .start_app_with_params(
            &bundle,
            Some("EntryAbility"),
            &[
                "--flag".into(),
                "value with spaces".into(),
                "quote'value".into(),
            ],
        )
        .await
        .unwrap();
    assert!(pending.lock().unwrap().is_empty());
}

#[tokio::test]
async fn install_app_delegates_empty_options_and_preserves_option_order() {
    let package = Path::new("C:/Apps/test app.hap");
    let (driver, pending) = mock_hdc_driver(vec![
        install_step(&[], "C:/Apps/test app.hap"),
        install_step(&["-r", "--foo=bar baz"], "C:/Apps/test app.hap"),
    ])
    .await;

    driver.install_app(package).await.unwrap();
    driver
        .install_app_with_options(package, &["-r".into(), "--foo=bar baz".into()])
        .await
        .unwrap();
    assert!(pending.lock().unwrap().is_empty());
}

/// 记录 tracing 事件的目标与字段，用于验证日志不泄漏原始路径。
struct EventCapture(Arc<StdMutex<Vec<String>>>);

impl tracing::Subscriber for EventCapture {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        struct FieldVisitor(String);
        impl tracing::field::Visit for FieldVisitor {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                use std::fmt::Write as _;
                let _ = write!(self.0, "{}={value:?} ", field.name());
            }
        }
        let mut visitor = FieldVisitor(format!("{} ", event.metadata().target()));
        event.record(&mut visitor);
        self.0.lock().unwrap().push(visitor.0);
    }

    fn enter(&self, _: &tracing::span::Id) {}

    fn exit(&self, _: &tracing::span::Id) {}
}

#[tokio::test]
async fn public_file_and_install_entry_logs_hide_raw_paths() {
    let package = Path::new("C:/Users/alice/Secret App/test app.hap");
    let (driver, pending) = mock_hdc_driver(vec![
        install_step(&[], "C:/Users/alice/Secret App/test app.hap"),
        HdcStep {
            arguments: vec![
                "file".into(),
                "send".into(),
                "C:/Users/alice/Secret App/payload.bin".into(),
                "/data/local/tmp/payload.bin".into(),
            ],
            result: Ok(CommandOutput {
                stdout: String::new(),
                stderr: String::new(),
                status: 0,
            }),
        },
        HdcStep {
            arguments: vec![
                "file".into(),
                "recv".into(),
                "/data/local/tmp/secret.bin".into(),
                "C:/Users/alice/Secret App/secret.bin".into(),
            ],
            result: Ok(CommandOutput {
                stdout: String::new(),
                stderr: String::new(),
                status: 0,
            }),
        },
    ])
    .await;

    let events = Arc::new(StdMutex::new(Vec::new()));
    let guard = tracing::subscriber::set_default(EventCapture(events.clone()));
    driver.install_app(package).await.unwrap();
    driver
        .push_file(
            "C:/Users/alice/Secret App/payload.bin",
            "/data/local/tmp/payload.bin",
        )
        .await
        .unwrap();
    driver
        .pull_file(
            "/data/local/tmp/secret.bin",
            "C:/Users/alice/Secret App/secret.bin",
        )
        .await
        .unwrap();
    drop(guard);

    let log = events.lock().unwrap().join("\n");
    assert!(log.contains("安装应用"), "{log}");
    assert!(log.contains("推送文件"), "{log}");
    assert!(log.contains("拉取文件"), "{log}");
    for leaked in [
        "alice",
        "Secret App",
        "test app.hap",
        "payload.bin",
        "secret.bin",
        "/data/local/tmp",
    ] {
        assert!(!log.contains(leaked), "{log}");
    }
    assert!(pending.lock().unwrap().is_empty());
}

#[tokio::test]
async fn has_app_prioritizes_valid_json_and_propagates_unrecognized_output() {
    let bundle = AppIdentifier::new("com.example.app").unwrap();
    let missing = AppIdentifier::new("com.example.missing").unwrap();
    let absent = AppIdentifier::new("com.example.absent").unwrap();
    let denied = AppIdentifier::new("com.example.denied").unwrap();
    let invalid = AppIdentifier::new("com.example.invalid").unwrap();
    let (driver, pending) = mock_hdc_driver(vec![
        shell_step(
            "bm dump -n com.example.app",
            r#"{"name":"com.example.app","message":"not found","status":"未安装"}"#,
        ),
        shell_status_step(
            "bm dump -n com.example.missing",
            "",
            "Error: bundle name com.example.missing is not exist\n",
            1,
        ),
        shell_status_step("bm dump -n com.example.absent", "", "not installed\n", 1),
        shell_status_step(
            "bm dump -n com.example.denied",
            "",
            "bm dump: Permission denied\n",
            1,
        ),
        shell_step("bm dump -n com.example.invalid", "not json"),
    ])
    .await;

    assert!(driver.has_app(&bundle).await.unwrap());
    assert!(!driver.has_app(&missing).await.unwrap());
    assert!(!driver.has_app(&absent).await.unwrap());
    assert!(matches!(
        driver.has_app(&denied).await,
        Err(DriverError::HdcCommand { .. })
    ));
    assert!(matches!(
        driver.has_app(&invalid).await,
        Err(DriverError::Protocol(_))
    ));
    assert!(pending.lock().unwrap().is_empty());
}

#[tokio::test]
async fn has_app_query_path_ignores_failure_text_but_respects_exit_code() {
    let bundle = AppIdentifier::new("com.example.app").unwrap();
    let generated = AppIdentifier::new("com.example.gen").unwrap();
    let unknown = AppIdentifier::new("com.example.unknown").unwrap();
    let (driver, pending) = mock_hdc_driver(vec![
        // 退出码 0：合法 JSON 同时包含失败标记与 not found 文本，必须判为已安装。
        shell_step(
            "bm dump -n com.example.app",
            r#"{"name":"com.example.app","message":"failed to install app not found"}"#,
        ),
        // 退出码 0：非 JSON 的设备回执含失败标记，仍按缺失模式判定。
        shell_step(
            "bm dump -n com.example.gen",
            "[Info]App install path:x msg:error: failed to install app not found",
        ),
        // 退出码非 0：查询路径同样保留退出码，并返回带诊断的命令错误。
        shell_status_step(
            "bm dump -n com.example.unknown",
            r#"{"name":"com.example.unknown"}"#,
            "",
            1,
        ),
    ])
    .await;

    assert!(driver.has_app(&bundle).await.unwrap());
    assert!(!driver.has_app(&generated).await.unwrap());
    assert!(matches!(
        driver.has_app(&unknown).await,
        Err(DriverError::HdcCommand { code: Some(1), .. })
    ));
    assert!(pending.lock().unwrap().is_empty());
}

#[tokio::test]
async fn has_app_reports_explicit_hdc_errors_from_query_path() {
    let offline = AppIdentifier::new("com.example.offline").unwrap();
    let failed = AppIdentifier::new("com.example.failed").unwrap();
    let unknown = AppIdentifier::new("com.example.unknown").unwrap();
    let (driver, pending) = mock_hdc_driver(vec![
        // 退出码 0 但回显 HDC 错误：保留命令诊断，不退化成协议错误。
        shell_step("bm dump -n com.example.offline", "Error: device offline\n"),
        shell_status_step(
            "bm dump -n com.example.failed",
            "",
            "bm dump: failed to connect to device\n",
            1,
        ),
        // 退出码 0 但设备侧拒绝访问：同样保留命令诊断，不退化成协议错误。
        shell_output_step(
            "bm dump -n com.example.deniedzero",
            "bm dump: Permission denied\n",
            "",
        ),
        shell_output_step(
            "bm dump -n com.example.accesszero",
            "",
            "bm dump: Access denied\n",
        ),
        shell_step("bm dump -n com.example.unknown", "unrecognized output\n"),
    ])
    .await;

    assert!(matches!(
        driver.has_app(&offline).await,
        Err(DriverError::HdcCommand { code: Some(0), .. })
    ));
    assert!(matches!(
        driver.has_app(&failed).await,
        Err(DriverError::HdcCommand { code: Some(1), .. })
    ));
    let denied_zero = AppIdentifier::new("com.example.deniedzero").unwrap();
    assert!(matches!(
        driver.has_app(&denied_zero).await,
        Err(DriverError::HdcCommand { code: Some(0), .. })
    ));
    let access_zero = AppIdentifier::new("com.example.accesszero").unwrap();
    assert!(matches!(
        driver.has_app(&access_zero).await,
        Err(DriverError::HdcCommand { code: Some(0), .. })
    ));
    assert!(matches!(
        driver.has_app(&unknown).await,
        Err(DriverError::Protocol(_))
    ));
    assert!(pending.lock().unwrap().is_empty());
}

#[tokio::test]
async fn ambiguous_bundle_error_requires_a_valid_listing() {
    let bundle = AppIdentifier::new("com.example.app").unwrap();
    let mut steps = Vec::new();
    for listing in [
        "ID: 100:\r\n\tcom.example.app2\r\n\tcom.example.123\r\n",
        "ID: 100:\n\tcom.example.app\n",
        "ID: 100:\n",
        "ID: 100:\n\tcom.example.app\nError: device offline",
        "Permission denied",
    ] {
        steps.push(shell_step(
            "bm dump -n com.example.app",
            "error: failed to get information and the parameters may be wrong.\n",
        ));
        steps.push(shell_step("bm dump -a", listing));
    }
    let (driver, pending) = mock_hdc_driver(steps).await;
    assert!(!driver.has_app(&bundle).await.unwrap());
    assert!(driver.has_app(&bundle).await.unwrap());
    for _ in 0..3 {
        assert!(matches!(
            driver.has_app(&bundle).await,
            Err(DriverError::HdcCommand { .. })
        ));
    }
    assert!(pending.lock().unwrap().is_empty());
}

#[tokio::test]
async fn has_file_handles_merged_hdc_output_without_matching_unrelated_text() {
    let command = "ls -d -- '/tmp/a b'";
    let (driver, pending) = mock_hdc_driver(vec![
        shell_step(command, "ls: /tmp/a b: No such file or directory\r\n"),
        shell_step(command, "ls: /tmp/a bc: No such file or directory\n"),
        shell_step(command, "ls: /tmp/a b: Permission denied\n"),
        shell_step(command, "Error: device offline\n"),
        shell_step(
            "ls -d -- '/tmp/Permission denied'",
            "/tmp/Permission denied\n",
        ),
    ])
    .await;
    assert!(!driver.has_file("/tmp/a b").await.unwrap());
    assert!(driver.has_file("/tmp/a b").await.unwrap());
    for _ in 0..2 {
        assert!(matches!(
            driver.has_file("/tmp/a b").await,
            Err(DriverError::HdcCommand { .. })
        ));
    }
    assert!(driver.has_file("/tmp/Permission denied").await.unwrap());
    assert!(pending.lock().unwrap().is_empty());
}

#[tokio::test]
async fn has_file_classifies_stderr_diagnostics() {
    let (driver, pending) = mock_hdc_driver(vec![
        // 零退出码的正常输出。
        shell_step(
            "ls -d -- '/data/local/tmp/a b'\\''c.txt'",
            "/data/local/tmp/a b'c.txt\n",
        ),
        // stdout 含缺失词、stderr 为空：stdout 不参与判定，视为存在。
        shell_step(
            "ls -d -- '/data/local/tmp/keywords.txt'",
            "No such file\n不存在\n",
        ),
        // 零退出码、stderr 诊断以缺失后缀结尾：不存在。
        shell_output_step(
            "ls -d -- '/data/local/tmp/zero-en.txt'",
            "",
            "ls: '/data/local/tmp/zero-en.txt': No such file or directory\n",
        ),
        // 零退出码、stderr 独立中文原因行：不存在。
        shell_output_step("ls -d -- '/data/local/tmp/zero-cn.txt'", "", "不存在\n"),
        // 零退出码、stderr 是警告：存在。
        shell_output_step(
            "ls -d -- '/data/local/tmp/warning.txt'",
            "",
            "warning: No such file configuration was loaded\n",
        ),
        // 零退出码、stderr 是明确的 HDC 错误（设备离线）：返回命令错误，不当作存在。
        shell_output_step(
            "ls -d -- '/data/local/tmp/offline.txt'",
            "",
            "Error: device offline\n",
        ),
        // 零退出码、stderr 是权限拒绝：无法确认存在性，返回命令错误，不判存在也不判缺失。
        shell_output_step(
            "ls -d -- '/data/local/tmp/denied-zero.txt'",
            "",
            "ls: '/data/local/tmp/denied-zero.txt': Permission denied\n",
        ),
        // 路径本身含 Permission denied 字样，但诊断后缀是真实缺失原因：判缺失。
        shell_output_step(
            "ls -d -- '/data/local/tmp/Permission denied.txt'",
            "",
            "ls: '/data/local/tmp/Permission denied.txt': No such file or directory\n",
        ),
        // 零退出码、stderr 明确缺失、stdout 有内容：仍按 stderr 判缺失。
        shell_output_step(
            "ls -d -- '/data/local/tmp/nonempty.txt'",
            "payload\n",
            "ls: '/data/local/tmp/nonempty.txt': No such file or directory\n",
        ),
        // 非零退出码、stderr 明确缺失、stdout 有普通内容：不存在。
        shell_status_step(
            "ls -d -- '/data/local/tmp/missing.txt'",
            "payload\n",
            "ls: '/data/local/tmp/missing.txt': No such file or directory\n",
            2,
        ),
        // 非零退出码、stderr 独立中文原因行：不存在。
        shell_status_step(
            "ls -d -- '/data/local/tmp/missing-cn.txt'",
            "",
            "没有那个文件或目录\n",
            2,
        ),
        // 非零退出码、stderr 权限错误、stdout 含缺失词：返回命令错误，不判缺失。
        shell_status_step(
            "ls -d -- '/data/local/tmp/secret.txt'",
            "No such file or directory\n",
            "ls: '/data/local/tmp/secret.txt': Permission denied\n",
            1,
        ),
        // 路径含缺失词但诊断是权限错误：不判缺失。
        shell_status_step(
            "ls -d -- '/data/local/tmp/No such file.txt'",
            "",
            "ls: '/data/local/tmp/No such file.txt': Permission denied\n",
            1,
        ),
        // 非零退出码、stderr 无缺失诊断：返回命令错误。
        shell_status_step(
            "ls -d -- '/data/local/tmp/unknown.txt'",
            "",
            "ls: unknown failure\n",
            1,
        ),
        // 以连字符开头的路径必须作为操作数传入，不触发 ls 选项。
        shell_step("ls -d -- '-d'", "/data/local/tmp/-d\n"),
        shell_step("ls -d -- '--help'", "/data/local/tmp/--help\n"),
        // 非 HDC 错误原样传递。
        HdcStep {
            arguments: vec![
                "shell".into(),
                "ls -d -- '/data/local/tmp/protocol.txt'".into(),
            ],
            result: Err(DriverError::Protocol("模拟协议错误".into())),
        },
    ])
    .await;

    assert!(!driver.has_file("   ").await.unwrap());
    assert!(driver.has_file("/data/local/tmp/a b'c.txt").await.unwrap());
    assert!(
        driver
            .has_file("/data/local/tmp/keywords.txt")
            .await
            .unwrap()
    );
    assert!(
        !driver
            .has_file("/data/local/tmp/zero-en.txt")
            .await
            .unwrap()
    );
    assert!(
        !driver
            .has_file("/data/local/tmp/zero-cn.txt")
            .await
            .unwrap()
    );
    assert!(
        driver
            .has_file("/data/local/tmp/warning.txt")
            .await
            .unwrap()
    );
    assert!(matches!(
        driver.has_file("/data/local/tmp/offline.txt").await,
        Err(DriverError::HdcCommand { code: Some(0), .. })
    ));
    assert!(matches!(
        driver.has_file("/data/local/tmp/denied-zero.txt").await,
        Err(DriverError::HdcCommand { code: Some(0), .. })
    ));
    assert!(
        !driver
            .has_file("/data/local/tmp/Permission denied.txt")
            .await
            .unwrap()
    );
    assert!(
        !driver
            .has_file("/data/local/tmp/nonempty.txt")
            .await
            .unwrap()
    );
    assert!(
        !driver
            .has_file("/data/local/tmp/missing.txt")
            .await
            .unwrap()
    );
    assert!(
        !driver
            .has_file("/data/local/tmp/missing-cn.txt")
            .await
            .unwrap()
    );
    assert!(matches!(
        driver.has_file("/data/local/tmp/secret.txt").await,
        Err(DriverError::HdcCommand { code: Some(1), .. })
    ));
    assert!(matches!(
        driver.has_file("/data/local/tmp/No such file.txt").await,
        Err(DriverError::HdcCommand { .. })
    ));
    assert!(matches!(
        driver.has_file("/data/local/tmp/unknown.txt").await,
        Err(DriverError::HdcCommand { code: Some(1), .. })
    ));
    assert!(driver.has_file("-d").await.unwrap());
    assert!(driver.has_file("--help").await.unwrap());
    assert!(matches!(
        driver.has_file("/data/local/tmp/protocol.txt").await,
        Err(DriverError::Protocol(_))
    ));
    assert!(pending.lock().unwrap().is_empty());
}

#[tokio::test]
async fn submits_pointer_matrix_before_injecting_gesture() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let calls = Arc::new(TokioMutex::new(Vec::new()));
    let server_calls = calls.clone();
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (reader, mut writer) = stream.into_split();
        let mut lines = BufReader::new(reader).lines();
        while let Some(line) = lines.next_line().await.unwrap() {
            let request: serde_json::Value = serde_json::from_str(&line).unwrap();
            let api = request["params"]["api"].as_str().unwrap().to_owned();
            server_calls.lock().await.push(api.clone());
            let result = match api.as_str() {
                "Driver.getDisplaySize" => json!({"x": 1000, "y": 2000}),
                "PointerMatrix.create" => json!("PointerMatrix#1"),
                _ => serde_json::Value::Null,
            };
            let response = json!({
                "request_id": request["request_id"],
                "result": result,
                "exception": null
            });
            writer
                .write_all(serde_json::to_string(&response).unwrap().as_bytes())
                .await
                .unwrap();
            writer.write_all(b"\n").await.unwrap();
            if api == "Driver.injectMultiPointerAction" {
                break;
            }
        }
    });
    let rpc = RpcClient::connect(
        port,
        Duration::from_secs(1),
        Duration::from_secs(1),
        1024 * 1024,
    )
    .await
    .unwrap();
    let driver = HmDriver::with_test_rpc(rpc, ApiDialect::Modern);
    let path = GesturePath::new(
        Position::Normalized(NormalizedPoint::new(0.2, 0.2).unwrap()),
        Duration::from_millis(50),
    )
    .unwrap()
    .move_to(
        Position::Normalized(NormalizedPoint::new(0.8, 0.8).unwrap()),
        Duration::from_millis(50),
    )
    .unwrap();
    driver.perform_gesture(&Gesture::new(path)).await.unwrap();
    let calls = calls.lock().await;
    assert_eq!(calls[0], "Driver.getDisplaySize");
    assert_eq!(calls[1], "PointerMatrix.create");
    assert_eq!(
        calls
            .iter()
            .filter(|api| api.as_str() == "PointerMatrix.setPoint")
            .count(),
        3
    );
    assert_eq!(calls.last().unwrap(), "Driver.injectMultiPointerAction");
}

#[tokio::test]
async fn knuckle_calls_use_official_protocol_and_queue_pointer_matrix() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let calls = Arc::new(TokioMutex::new(Vec::new()));
    let server_calls = calls.clone();
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (reader, mut writer) = stream.into_split();
        let mut lines = BufReader::new(reader).lines();
        while let Some(line) = lines.next_line().await.unwrap() {
            let request: serde_json::Value = serde_json::from_str(&line).unwrap();
            let api = request["params"]["api"].as_str().unwrap().to_owned();
            server_calls.lock().await.push((
                api.clone(),
                request["params"]["this"].clone(),
                request["params"]["args"].clone(),
            ));
            let result = match api.as_str() {
                "Driver.getDisplaySize" => json!({"x": 1000, "y": 2000}),
                "PointerMatrix.create" => json!("PointerMatrix#knuckle"),
                _ => serde_json::Value::Null,
            };
            let response = json!({
                "request_id": request["request_id"],
                "result": result,
                "exception": null
            });
            writer
                .write_all(serde_json::to_string(&response).unwrap().as_bytes())
                .await
                .unwrap();
            writer.write_all(b"\n").await.unwrap();
            if api == "Driver.injectKnucklePointerAction" {
                break;
            }
        }
    });
    let rpc = RpcClient::connect(
        port,
        Duration::from_secs(1),
        Duration::from_secs(1),
        1024 * 1024,
    )
    .await
    .unwrap();
    let driver = HmDriver::with_test_rpc_api_level(rpc, ApiDialect::Modern, Some(22));
    driver
        .knuckle_knock(&[crate::Point::new(10, 20), crate::Point::new(30, 40)], 2)
        .await
        .unwrap();
    let path = GesturePath::new(
        Position::Absolute(crate::Point::new(50, 60)),
        Duration::from_millis(10),
    )
    .unwrap();
    driver
        .perform_knuckle_gesture(&Gesture::new(path).injection_speed(1_500).unwrap())
        .await
        .unwrap();

    let calls = calls.lock().await;
    assert_eq!(
        calls[0],
        (
            "Driver.knuckleKnock".into(),
            json!("Driver#0"),
            json!([{"x": 10, "y": 20}, {"x": 30, "y": 40}, 2])
        )
    );
    assert_eq!(calls[1].0, "Driver.getDisplaySize");
    assert_eq!(calls[2].0, "PointerMatrix.create");
    assert_eq!(calls[2].2, json!([1, 2]));
    assert_eq!(calls[3].0, "PointerMatrix.setPoint");
    assert_eq!(calls[3].1, json!("PointerMatrix#knuckle"));
    assert_eq!(calls[4].0, "PointerMatrix.setPoint");
    assert_eq!(
        calls[5],
        (
            "Driver.injectKnucklePointerAction".into(),
            json!("Driver#0"),
            json!(["PointerMatrix#knuckle", 1500])
        )
    );
    assert_eq!(driver.queued_reference_count(), 1);
}

#[tokio::test]
async fn knuckle_calls_reject_known_api_level_below_22() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _connection = listener.accept().await.unwrap();
        std::future::pending::<()>().await;
    });
    let rpc = RpcClient::connect(port, Duration::from_secs(1), Duration::from_secs(1), 4096)
        .await
        .unwrap();
    let driver = HmDriver::with_test_rpc_api_level(rpc, ApiDialect::Modern, Some(21));
    assert!(matches!(
        driver.knuckle_knock(&[crate::Point::new(10, 20)], 1).await,
        Err(DriverError::Unsupported(_))
    ));
    let gesture = Gesture::new(
        GesturePath::new(
            Position::Absolute(crate::Point::new(10, 20)),
            Duration::from_millis(10),
        )
        .unwrap(),
    );
    assert!(matches!(
        driver.perform_knuckle_gesture(&gesture).await,
        Err(DriverError::Unsupported(_))
    ));
}

#[tokio::test]
async fn submits_extended_input_methods_with_official_argument_shapes() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let calls = Arc::new(TokioMutex::new(Vec::new()));
    let server_calls = calls.clone();
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (reader, mut writer) = stream.into_split();
        let mut lines = BufReader::new(reader).lines();
        for _ in 0..4 {
            let request: serde_json::Value =
                serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            server_calls.lock().await.push((
                request["params"]["api"].as_str().unwrap().to_owned(),
                request["params"]["args"].clone(),
            ));
            let response = json!({
                "request_id": request["request_id"],
                "result": null,
                "exception": null
            });
            writer
                .write_all(serde_json::to_string(&response).unwrap().as_bytes())
                .await
                .unwrap();
            writer.write_all(b"\n").await.unwrap();
        }
    });
    let rpc = RpcClient::connect(
        port,
        Duration::from_secs(1),
        Duration::from_secs(1),
        1024 * 1024,
    )
    .await
    .unwrap();
    let driver = HmDriver::with_test_rpc(rpc, ApiDialect::Modern);
    driver
        .press_key_combination(&[crate::KeyCode::CtrlLeft, crate::KeyCode::A])
        .await
        .unwrap();
    driver
        .drag(crate::Point::new(1, 2), crate::Point::new(3, 4), 600)
        .await
        .unwrap();
    driver
        .fling(crate::Point::new(5, 6), crate::Point::new(7, 8), 30, 2_000)
        .await
        .unwrap();
    driver
        .wait_for_idle(Duration::from_millis(100), Duration::from_secs(2))
        .await
        .unwrap();
    assert_eq!(
        *calls.lock().await,
        vec![
            ("Driver.triggerCombineKeys".into(), json!([2072, 2017])),
            ("Driver.drag".into(), json!([1, 2, 3, 4, 600])),
            (
                "Driver.fling".into(),
                json!([{"x": 5, "y": 6}, {"x": 7, "y": 8}, 30, 2000]),
            ),
            ("Driver.waitForIdle".into(), json!([100, 2000])),
        ]
    );
}
