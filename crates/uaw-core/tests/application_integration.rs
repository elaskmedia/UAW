use tempfile::tempdir;
use uaw_core::security::PolicyOutcome;
use uaw_core::P0Application;

#[test]
fn application_starts_core_python_sqlite_and_shuts_down() {
    let directory = tempdir().unwrap();
    let mut application = P0Application::start_with_root(directory.path().join("data")).unwrap();
    let status = application.status();
    assert_eq!(status.schema_version, "1.0");
    assert_eq!(status.connection_state, "ready");
    assert!(status.python_pid > 0);
    assert_eq!(application.health().unwrap()["status"], "ok");
    assert_eq!(
        application.permission("network.request", true),
        PolicyOutcome::Deny
    );
    assert_eq!(
        application.permission("filesystem.write", true),
        PolicyOutcome::ConfirmationRequired
    );
    application.database().set_state("smoke", "ok").unwrap();
    assert_eq!(
        application
            .database()
            .get_state("smoke")
            .unwrap()
            .as_deref(),
        Some("ok")
    );
    application.shutdown().unwrap();
    assert_eq!(application.status().connection_state, "shutdown");
}
