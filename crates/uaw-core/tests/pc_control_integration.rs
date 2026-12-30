use rusqlite::Connection;
use std::fs;
use std::path::PathBuf;
use tempfile::TempDir;
use uaw_core::pc_control::{
    normalize_domain, normalize_executable, validate_allowed_url, PcActionInput, PcControlService,
    PcOpenSessionInput,
};

struct Fixture {
    root: TempDir,
    worker: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().expect("temp root");
        fs::create_dir_all(root.path().join("metadata")).expect("metadata dir");
        let connection =
            Connection::open(root.path().join("metadata").join("uaw.db")).expect("database");
        connection.execute_batch("CREATE TABLE app_state(key TEXT PRIMARY KEY,value TEXT NOT NULL,updated_at_unix_ms INTEGER NOT NULL DEFAULT 0)").expect("app_state");
        let worker = root.path().join("fake_pc_worker.py");
        fs::write(&worker, FAKE_WORKER).expect("fake worker");
        Self { root, worker }
    }

    fn service(&self) -> PcControlService {
        PcControlService::open_configured(
            self.root.path(),
            PathBuf::from("python"),
            self.worker.clone(),
        )
        .expect("P6 service")
    }

    fn mode(&self, mode: &str) {
        let connection =
            Connection::open(self.root.path().join("metadata").join("uaw.db")).expect("database");
        connection.execute_batch("CREATE TABLE IF NOT EXISTS app_state(key TEXT PRIMARY KEY,value TEXT NOT NULL,updated_at_unix_ms INTEGER NOT NULL DEFAULT 0)").expect("app_state");
        connection.execute("INSERT INTO app_state(key,value,updated_at_unix_ms) VALUES('tool_permission_mode',?1,0) ON CONFLICT(key) DO UPDATE SET value=excluded.value", [mode]).expect("permission mode");
    }
}

const FAKE_WORKER: &str = r#"
import json, sys
for line in sys.stdin:
    request = json.loads(line)
    method = request.get("method")
    params = request.get("params") or {}
    if method == "init_browser":
        result = {"title": "Fake page", "url": params.get("start_url") or "about:blank"}
    elif method == "init_windows":
        result = {"title": "Fake window", "exe": params.get("target")}
    elif method == "observe":
        result = {"kind": "browser", "summary": {"title": "Fake page"}, "text": "ready", "elements": [{"ref": "e1", "role": "button", "name": "Go"}], "fingerprint": "one"}
    elif method == "act":
        target = params.get("target") or ""
        if target == "manual":
            result = {"status": "manual_control_detected", "verified": False, "detail": "manual takeover"}
        elif target == "unverified":
            result = {"status": "completed", "verified": False, "detail": "not confirmed"}
        else:
            result = {"status": "completed", "verified": True, "detail": params.get("value") or "ok", "url": params.get("value") if params.get("action") == "navigate" else None}
    elif method == "wait_text":
        result = {"found": True, "detail": "visible"}
    else:
        result = {"closed": True}
    sys.stdout.write(json.dumps({"id": request.get("id"), "ok": True, "result": result}) + "\n")
    sys.stdout.flush()
    if method == "close":
        break
"#;

fn browser(service: &PcControlService, url: Option<&str>) -> i64 {
    service
        .open_session(PcOpenSessionInput {
            kind: "browser".to_owned(),
            target: None,
            start_url: url.map(str::to_owned),
        })
        .expect("browser session")
        .id
}

fn action(
    service: &PcControlService,
    id: i64,
    name: &str,
    target: Option<&str>,
    value: Option<&str>,
) -> uaw_core::pc_control::PcActionResult {
    service
        .propose_action(PcActionInput {
            session_id: id,
            action: name.to_owned(),
            target: target.map(str::to_owned),
            value: value.map(str::to_owned),
            expected_text: None,
        })
        .expect("proposal")
}

#[test]
fn allowlist_policy_confirmation_and_terminal_results_are_audited() {
    let fixture = Fixture::new();
    let service = fixture.service();
    assert_eq!(normalize_domain("Example.COM.").unwrap(), "example.com");
    assert!(normalize_domain("https://example.com").is_err());
    assert!(normalize_domain("*.example.com").is_err());
    assert_eq!(normalize_executable("NOTEPAD.EXE").unwrap(), "notepad.exe");
    assert!(normalize_executable("C:\\Windows\\notepad.exe").is_err());
    assert!(validate_allowed_url("http://example.com/", &["example.com".to_owned()]).is_err());
    assert!(validate_allowed_url("https://example.com/path", &["example.com".to_owned()]).is_ok());
    assert!(validate_allowed_url("https://sub.example.com/", &["example.com".to_owned()]).is_err());
    assert!(
        validate_allowed_url("https://user@example.com/", &["example.com".to_owned()]).is_err()
    );

    let id = browser(&service, None);
    assert!(service
        .propose_action(PcActionInput {
            session_id: id,
            action: "navigate".to_owned(),
            target: None,
            value: Some("https://not-allowed.example/".to_owned()),
            expected_text: None
        })
        .is_err());
    assert!(service
        .overview()
        .unwrap()
        .audit
        .iter()
        .any(|row| row.action == "navigate" && row.status == "denied"));

    assert_eq!(service.add_domain("127.0.0.1").unwrap(), "127.0.0.1");
    let pending = action(
        &service,
        id,
        "navigate",
        None,
        Some("http://127.0.0.1:43123/"),
    );
    assert_eq!(pending.status, "confirmation_required");
    let approval = pending.approval_id.expect("approval id");
    let completed = service.confirm_action(&approval, true).unwrap();
    assert_eq!(completed.status, "completed");
    assert_eq!(completed.result.unwrap()["verified"], true);
    assert!(
        service.confirm_action(&approval, true).is_err(),
        "approval must be single-use"
    );

    fixture.mode("read_only");
    let read_only = action(&service, id, "click", Some("e1"), None);
    assert_eq!(read_only.status, "denied");
    fixture.mode("confirm");

    let manual = action(&service, id, "click", Some("manual"), None);
    let manual_result = service
        .confirm_action(manual.approval_id.as_deref().unwrap(), true)
        .unwrap();
    assert_eq!(manual_result.status, "manual_control_detected");
    let unverified = action(&service, id, "click", Some("unverified"), None);
    let unverified_result = service
        .confirm_action(unverified.approval_id.as_deref().unwrap(), true)
        .unwrap();
    assert_eq!(unverified_result.status, "unverified");

    let rejected = action(&service, id, "click", Some("e1"), None);
    assert_eq!(
        service
            .confirm_action(rejected.approval_id.as_deref().unwrap(), false)
            .unwrap()
            .status,
        "rejected"
    );
    let overview = service.overview().unwrap();
    for status in [
        "authorized",
        "completed",
        "manual_control_detected",
        "unverified",
        "rejected",
    ] {
        assert!(
            overview.audit.iter().any(|row| row.status == status),
            "missing audit status {status}"
        );
    }
    service.close_session(id).unwrap();
    assert!(service
        .overview()
        .unwrap()
        .sessions
        .iter()
        .any(|session| session.id == id && session.status == "closed"));
}

#[test]
fn panic_revokes_pending_action_and_stops_sessions() {
    let fixture = Fixture::new();
    let service = fixture.service();
    service.add_domain("127.0.0.1").unwrap();
    let first = browser(&service, Some("http://127.0.0.1:43123/"));
    let second = browser(&service, None);
    let pending = action(&service, first, "click", Some("e1"), None);
    assert_eq!(service.panic_stop().unwrap(), 2);
    assert!(service
        .confirm_action(pending.approval_id.as_deref().unwrap(), true)
        .is_err());
    let overview = service.overview().unwrap();
    assert_eq!(overview.pending_count, 0);
    assert!(overview
        .sessions
        .iter()
        .filter(|row| row.id == first || row.id == second)
        .all(|row| row.status == "panicked"));
    assert!(overview
        .audit
        .iter()
        .any(|row| row.action == "session.panic" && row.status == "completed"));
    assert!(service.observe(second).is_err());
}

#[test]
fn restart_marks_live_sessions_interrupted_and_keeps_policy_history() {
    let fixture = Fixture::new();
    let id;
    {
        let service = fixture.service();
        service.add_domain("127.0.0.1").unwrap();
        service.add_app("notepad.exe").unwrap();
        id = browser(&service, None);
        service.observe(id).unwrap();
    }
    let reopened = fixture.service();
    let overview = reopened.overview().unwrap();
    assert!(overview.domains.contains(&"127.0.0.1".to_owned()));
    assert!(overview.apps.contains(&"notepad.exe".to_owned()));
    assert!(overview
        .sessions
        .iter()
        .any(|session| session.id == id && session.status == "interrupted"));
    assert!(overview.audit.iter().any(|row| row.session_id == Some(id)
        && row.action == "observe"
        && row.status == "completed"));

    let second = browser(&reopened, None);
    assert_ne!(second, id, "session identifiers continue after restart");
    reopened.remove_domain("127.0.0.1").unwrap();
    let after_remove = reopened.overview().unwrap();
    assert!(after_remove
        .sessions
        .iter()
        .any(|session| session.id == second && session.status == "closed"));
}
