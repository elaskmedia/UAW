use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tempfile::tempdir;
use uaw_core::config::AppConfig;
use uaw_core::logging::StructuredLogger;
use uaw_core::runtime::{ConnectionState, IpcError, PythonRuntime};

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn logger(directory: &Path) -> (StructuredLogger, PathBuf) {
    let path = directory.join("logs").join("core.jsonl");
    (StructuredLogger::new(&path).unwrap(), path)
}

fn validated(
    directory: &Path,
    module: Option<&str>,
    hello_timeout_ms: u64,
) -> uaw_core::config::ValidatedConfig {
    let mut config = AppConfig::default();
    if let Some(module) = module {
        config.python.module = module.to_owned();
        config.python.source_dir = Some(workspace_root().join("apps/orchestrator/tests"));
    }
    config.python.hello_timeout_ms = hello_timeout_ms;
    config.validate(directory.join("data")).unwrap()
}

#[test]
fn successful_ipc_separates_stderr_and_gracefully_shuts_down() {
    let directory = tempdir().unwrap();
    let (logger, _) = logger(directory.path());
    let mut runtime =
        PythonRuntime::start(&validated(directory.path(), None, 10_000), logger).unwrap();
    assert_eq!(runtime.state(), &ConnectionState::Ready);
    assert_eq!(runtime.health().unwrap()["status"], "ok");
    let stderr = runtime.stderr_lines();
    assert!(stderr.iter().any(|line| line.contains("runtime.started")));
    assert!(stderr.iter().all(|line| !line.contains("\"jsonrpc\"")));
    runtime.shutdown().unwrap();
    assert_eq!(runtime.state(), &ConnectionState::Shutdown);
}

#[test]
fn json_rpc_errors_are_predictable_and_do_not_poison_the_channel() {
    let directory = tempdir().unwrap();
    let (logger, _) = logger(directory.path());
    let mut runtime =
        PythonRuntime::start(&validated(directory.path(), None, 10_000), logger).unwrap();
    let unknown = runtime
        .request("uaw.missing", json!({"contract_version": "1.0"}))
        .unwrap_err();
    assert!(matches!(unknown, IpcError::Remote { code: -32601, .. }));
    let invalid = runtime
        .request("uaw.health", json!({"contract_version": "9.0"}))
        .unwrap_err();
    assert!(matches!(invalid, IpcError::Remote { code: -32001, .. }));
    assert_eq!(runtime.state(), &ConnectionState::Ready);
    assert_eq!(runtime.health().unwrap()["status"], "ok");
    runtime.shutdown().unwrap();
}

#[test]
fn test_secret_is_not_written_to_protocol_or_logs() {
    let directory = tempdir().unwrap();
    let (logger, log_path) = logger(directory.path());
    let secret = "TEST_SECRET_MUST_NOT_APPEAR_92841";
    let mut runtime =
        PythonRuntime::start(&validated(directory.path(), None, 10_000), logger).unwrap();
    let error = runtime
        .request(
            "uaw.health",
            json!({"contract_version": "1.0", "test_secret": secret}),
        )
        .unwrap_err();
    assert!(matches!(error, IpcError::Remote { code: -32602, .. }));
    let stderr = runtime.stderr_lines().join("\n");
    assert!(!stderr.contains(secret));
    assert!(!fs::read_to_string(&log_path).unwrap().contains(secret));
    runtime.shutdown().unwrap();
}

#[test]
fn unexpected_eof_transitions_connection_to_failed() {
    let directory = tempdir().unwrap();
    let (logger, _) = logger(directory.path());
    let mut runtime = PythonRuntime::start(
        &validated(directory.path(), Some("fixtures.eof_after_hello"), 5_000),
        logger,
    )
    .unwrap();
    let error = runtime.health().unwrap_err();
    assert!(
        matches!(
            error,
            IpcError::UnexpectedEof | IpcError::ProtocolViolation(_)
        ),
        "{error}"
    );
    assert!(matches!(runtime.state(), ConnectionState::Failed(_)));
}

#[test]
fn valid_notification_does_not_break_response_correlation() {
    let directory = tempdir().unwrap();
    let (logger, _) = logger(directory.path());
    let runtime = PythonRuntime::start(
        &validated(
            directory.path(),
            Some("fixtures.notification_before_hello"),
            5_000,
        ),
        logger,
    )
    .unwrap();
    assert_eq!(runtime.state(), &ConnectionState::Ready);
}

#[test]
fn malformed_stdout_is_an_integrity_failure() {
    let directory = tempdir().unwrap();
    let (logger, _) = logger(directory.path());
    let error = PythonRuntime::start(
        &validated(directory.path(), Some("fixtures.invalid_output"), 5_000),
        logger,
    )
    .err()
    .unwrap();
    assert!(error.to_string().contains("protocol"));
}

#[test]
fn oversized_stdout_is_rejected_at_the_configured_limit() {
    let directory = tempdir().unwrap();
    let (logger, _) = logger(directory.path());
    let error = PythonRuntime::start(
        &validated(directory.path(), Some("fixtures.large_output"), 5_000),
        logger,
    )
    .err()
    .unwrap();
    assert!(matches!(error, IpcError::MessageTooLarge));
}

#[test]
fn startup_timeout_fails_and_does_not_retry() {
    let directory = tempdir().unwrap();
    let (logger, log_path) = logger(directory.path());
    let started = Instant::now();
    let error = PythonRuntime::start(
        &validated(directory.path(), Some("fixtures.hang"), 300),
        logger,
    )
    .err()
    .unwrap();
    assert!(matches!(error, IpcError::Timeout), "{error}");
    assert!(started.elapsed() < Duration::from_secs(5));
    let log = fs::read_to_string(log_path).unwrap();
    assert_eq!(log.matches("python.spawn_requested").count(), 1);
}
