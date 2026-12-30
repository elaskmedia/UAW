//! P6 PC control: persistent policy/audit plus two narrow external adapters.

use getrandom::fill as random_fill;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::env;
use std::io::{BufRead, BufReader, Write};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const APPROVAL_TTL: Duration = Duration::from_secs(300);
const PERMISSION_MODE_KEY: &str = "tool_permission_mode";
const WORKER_RESPONSE_LIMIT: usize = 2_000_000;
const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug, Clone, Serialize)]
pub struct PcSessionView {
    pub id: i64,
    pub kind: String,
    pub target: String,
    pub status: String,
    pub summary: String,
    pub created_at_unix_ms: i64,
    pub updated_at_unix_ms: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct PcAuditView {
    pub id: i64,
    pub session_id: Option<i64>,
    pub action: String,
    pub target: Option<String>,
    pub status: String,
    pub detail: Option<String>,
    pub created_at_unix_ms: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct PcOverview {
    pub permission_mode: String,
    pub domains: Vec<String>,
    pub apps: Vec<String>,
    pub sessions: Vec<PcSessionView>,
    pub audit: Vec<PcAuditView>,
    pub pending_count: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct PcActionResult {
    pub status: String,
    pub approval_id: Option<String>,
    pub message: String,
    pub result: Option<Value>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PcOpenSessionInput {
    pub kind: String,
    pub target: Option<String>,
    pub start_url: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PcActionInput {
    pub session_id: i64,
    pub action: String,
    pub target: Option<String>,
    pub value: Option<String>,
    pub expected_text: Option<String>,
}

#[derive(Debug, Clone)]
struct PendingAction {
    session_id: i64,
    input: PcActionInput,
    created: Instant,
}

struct SessionRuntime {
    kind: String,
    target: String,
    summary: String,
    worker: Worker,
}

pub struct PcControlService {
    database: Mutex<Connection>,
    pc_root: PathBuf,
    python: PathBuf,
    worker_script: PathBuf,
    sessions: Mutex<HashMap<i64, SessionRuntime>>,
    pending: Mutex<HashMap<String, PendingAction>>,
}

impl PcControlService {
    pub fn open(storage_root: &Path) -> Result<Self, String> {
        Self::open_configured(
            storage_root,
            resolve_python().ok_or_else(|| {
                "Python 3.13 from .venv was not found; set UAW_PYTHON_EXECUTABLE".to_owned()
            })?,
            resolve_worker()?,
        )
    }

    pub fn open_configured(
        storage_root: &Path,
        python: PathBuf,
        worker_script: PathBuf,
    ) -> Result<Self, String> {
        let database_path = storage_root.join("metadata").join("uaw.db");
        if !database_path.is_file() {
            return Err("UAW database is not initialized".to_owned());
        }
        let connection = Connection::open(database_path).map_err(|e| e.to_string())?;
        connection
            .busy_timeout(Duration::from_secs(5))
            .map_err(|e| e.to_string())?;
        connection
            .execute_batch(
                "PRAGMA foreign_keys=ON; PRAGMA journal_mode=WAL;
                 CREATE TABLE IF NOT EXISTS pc_allowlist_domains(
                   domain TEXT PRIMARY KEY, created_at_unix_ms INTEGER NOT NULL);
                 CREATE TABLE IF NOT EXISTS pc_allowlist_apps(
                   executable TEXT PRIMARY KEY, created_at_unix_ms INTEGER NOT NULL);
                 CREATE TABLE IF NOT EXISTS pc_sessions(
                   id INTEGER PRIMARY KEY AUTOINCREMENT, kind TEXT NOT NULL, target TEXT NOT NULL,
                   status TEXT NOT NULL, detail TEXT, created_at_unix_ms INTEGER NOT NULL,
                   updated_at_unix_ms INTEGER NOT NULL);
                 CREATE TABLE IF NOT EXISTS pc_audit(
                   id INTEGER PRIMARY KEY AUTOINCREMENT, session_id INTEGER, action TEXT NOT NULL,
                   target TEXT, status TEXT NOT NULL, detail TEXT, created_at_unix_ms INTEGER NOT NULL);
                 CREATE INDEX IF NOT EXISTS idx_pc_audit_created ON pc_audit(id DESC);",
            )
            .map_err(|e| e.to_string())?;
        connection
            .execute(
                "UPDATE pc_sessions SET status='interrupted',detail=?1,updated_at_unix_ms=?2
                 WHERE status='active'",
                params![
                    "application restarted; live session was not restored",
                    now_ms()
                ],
            )
            .map_err(|e| e.to_string())?;
        let pc_root = storage_root.join("pc");
        std::fs::create_dir_all(pc_root.join("browser-profile"))
            .map_err(|e| format!("cannot create P6 data directory: {e}"))?;
        Ok(Self {
            database: Mutex::new(connection),
            pc_root,
            python,
            worker_script,
            sessions: Mutex::new(HashMap::new()),
            pending: Mutex::new(HashMap::new()),
        })
    }

    pub fn overview(&self) -> Result<PcOverview, String> {
        let connection = self.lock_database()?;
        let domains = string_column(
            &connection,
            "SELECT domain FROM pc_allowlist_domains ORDER BY domain",
        )?;
        let apps = string_column(
            &connection,
            "SELECT executable FROM pc_allowlist_apps ORDER BY executable",
        )?;
        let mut statement = connection
            .prepare("SELECT id,kind,target,status,COALESCE(detail,''),created_at_unix_ms,updated_at_unix_ms FROM pc_sessions ORDER BY id DESC LIMIT 30")
            .map_err(|e| e.to_string())?;
        let mut sessions: Vec<PcSessionView> = statement
            .query_map([], |row| {
                Ok(PcSessionView {
                    id: row.get(0)?,
                    kind: row.get(1)?,
                    target: row.get(2)?,
                    status: row.get(3)?,
                    summary: row.get(4)?,
                    created_at_unix_ms: row.get(5)?,
                    updated_at_unix_ms: row.get(6)?,
                })
            })
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        drop(statement);
        drop(connection);
        let runtime = self
            .sessions
            .lock()
            .map_err(|_| "P6 session lock poisoned".to_owned())?;
        for session in &mut sessions {
            if let Some(live) = runtime.get(&session.id) {
                session.status = "active".to_owned();
                session.summary.clone_from(&live.summary);
            }
        }
        drop(runtime);
        let pending_count = self
            .pending
            .lock()
            .map_err(|_| "P6 approval lock poisoned".to_owned())?
            .len();
        Ok(PcOverview {
            permission_mode: self.permission_mode()?,
            domains,
            apps,
            sessions,
            audit: self.history(80)?,
            pending_count,
        })
    }

    pub fn permission_mode(&self) -> Result<String, String> {
        let connection = self.lock_database()?;
        Ok(connection
            .query_row(
                "SELECT value FROM app_state WHERE key=?1",
                params![PERMISSION_MODE_KEY],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(|e| e.to_string())?
            .filter(|value| matches!(value.as_str(), "read_only" | "confirm" | "auto_project"))
            .unwrap_or_else(|| "confirm".to_owned()))
    }

    pub fn add_domain(&self, value: &str) -> Result<String, String> {
        let domain = normalize_domain(value)?;
        {
            let connection = self.lock_database()?;
            connection
                .execute(
                    "INSERT OR IGNORE INTO pc_allowlist_domains(domain,created_at_unix_ms) VALUES(?1,?2)",
                    params![domain, now_ms()],
                )
                .map_err(|e| e.to_string())?;
        }
        self.audit(
            None,
            "allowlist.domain.add",
            Some(&domain),
            "completed",
            None,
        )?;
        Ok(domain)
    }

    pub fn remove_domain(&self, value: &str) -> Result<(), String> {
        let domain = normalize_domain(value)?;
        {
            let connection = self.lock_database()?;
            connection
                .execute(
                    "DELETE FROM pc_allowlist_domains WHERE domain=?1",
                    params![domain],
                )
                .map_err(|e| e.to_string())?;
        }
        self.close_kind_sessions("browser", "domain was removed from the allowlist")?;
        self.audit(
            None,
            "allowlist.domain.remove",
            Some(&domain),
            "completed",
            Some("browser sessions closed"),
        )
    }

    pub fn add_app(&self, value: &str) -> Result<String, String> {
        let executable = normalize_executable(value)?;
        {
            let connection = self.lock_database()?;
            connection
                .execute(
                    "INSERT OR IGNORE INTO pc_allowlist_apps(executable,created_at_unix_ms) VALUES(?1,?2)",
                    params![executable, now_ms()],
                )
                .map_err(|e| e.to_string())?;
        }
        self.audit(
            None,
            "allowlist.app.add",
            Some(&executable),
            "completed",
            None,
        )?;
        Ok(executable)
    }

    pub fn remove_app(&self, value: &str) -> Result<(), String> {
        let executable = normalize_executable(value)?;
        {
            let connection = self.lock_database()?;
            connection
                .execute(
                    "DELETE FROM pc_allowlist_apps WHERE executable=?1",
                    params![executable],
                )
                .map_err(|e| e.to_string())?;
        }
        self.close_kind_sessions("windows", "application was removed from the allowlist")?;
        self.audit(
            None,
            "allowlist.app.remove",
            Some(&executable),
            "completed",
            Some("Windows sessions closed"),
        )
    }

    pub fn open_session(&self, input: PcOpenSessionInput) -> Result<PcSessionView, String> {
        let kind = input.kind.trim().to_ascii_lowercase();
        if kind != "browser" && kind != "windows" {
            return Err("P6 session kind must be browser or windows".to_owned());
        }
        let (target, method, worker_params, summary) = if kind == "browser" {
            let domains = self.allowlisted_domains()?;
            let start_url = input
                .start_url
                .as_deref()
                .map(str::trim)
                .filter(|v| !v.is_empty());
            if let Some(url) = start_url {
                if let Err(error) = validate_allowed_url(url, &domains) {
                    self.audit(None, "session.open", Some(url), "denied", Some(&error))?;
                    return Err(error);
                }
            }
            let target = start_url.unwrap_or("about:blank").to_owned();
            (
                target,
                "init_browser",
                json!({
                    "profile_dir": self.pc_root.join("browser-profile"),
                    "allowed_domains": domains,
                    "start_url": start_url,
                }),
                if start_url.is_some() {
                    "browser started"
                } else {
                    "allowed domains enabled"
                },
            )
        } else {
            let target = normalize_executable(input.target.as_deref().unwrap_or(""))?;
            let apps = self.allowlisted_apps()?;
            if !apps.iter().any(|app| app == &target) {
                self.audit(
                    None,
                    "session.open",
                    Some(&target),
                    "denied",
                    Some("application is not in allowlist"),
                )?;
                return Err("application is not in the allowlist".to_owned());
            }
            (
                target.clone(),
                "init_windows",
                json!({"allowed_apps": apps, "target": target}),
                "waiting for an allowed window",
            )
        };
        let session_id = {
            let connection = self.lock_database()?;
            connection
                .execute(
                    "INSERT INTO pc_sessions(kind,target,status,detail,created_at_unix_ms,updated_at_unix_ms) VALUES(?1,?2,'opening',?3,?4,?4)",
                    params![kind, target, summary, now_ms()],
                )
                .map_err(|e| e.to_string())?;
            connection.last_insert_rowid()
        };
        let worker = match self.spawn_worker() {
            Ok(worker) => worker,
            Err(error) => {
                self.update_session(session_id, "failed", &error)?;
                self.audit(
                    Some(session_id),
                    "session.open",
                    Some(&target),
                    "failed",
                    Some(&error),
                )?;
                return Err(error);
            }
        };
        let mut worker = worker;
        let response = worker.request(
            method,
            worker_params,
            DEFAULT_REQUEST_TIMEOUT + Duration::from_secs(15),
        );
        let result = match response {
            Ok(value) => value,
            Err(error) => {
                self.update_session(session_id, "failed", &error)?;
                self.audit(
                    Some(session_id),
                    "session.open",
                    Some(&target),
                    "failed",
                    Some(&error),
                )?;
                return Err(error);
            }
        };
        let opened_summary = summarize_state(&result);
        self.update_session(session_id, "active", &opened_summary)?;
        self.audit(
            Some(session_id),
            "session.open",
            Some(&target),
            "completed",
            Some(&opened_summary),
        )?;
        self.sessions
            .lock()
            .map_err(|_| "P6 session lock poisoned".to_owned())?
            .insert(
                session_id,
                SessionRuntime {
                    kind: kind.clone(),
                    target: target.clone(),
                    summary: opened_summary.clone(),
                    worker,
                },
            );
        let created = now_ms();
        Ok(PcSessionView {
            id: session_id,
            kind,
            target,
            status: "active".to_owned(),
            summary: opened_summary,
            created_at_unix_ms: created,
            updated_at_unix_ms: created,
        })
    }

    pub fn observe(&self, session_id: i64) -> Result<Value, String> {
        self.audit(Some(session_id), "observe", None, "executing", None)?;
        let result =
            self.request_session(session_id, "observe", json!({}), DEFAULT_REQUEST_TIMEOUT);
        match &result {
            Ok(value) => {
                let summary = summarize_state(value);
                self.update_runtime_summary(session_id, &summary)?;
                self.audit(
                    Some(session_id),
                    "observe",
                    None,
                    "completed",
                    Some(&summary),
                )?;
            }
            Err(error) => {
                let _ = self.audit(Some(session_id), "observe", None, "failed", Some(error));
            }
        }
        result
    }

    pub fn propose_action(&self, input: PcActionInput) -> Result<PcActionResult, String> {
        if let Err(error) = self.validate_action(&input) {
            self.audit(
                Some(input.session_id),
                &input.action,
                safe_target(&input),
                "denied",
                Some(&error),
            )?;
            return Err(error);
        }
        if self.permission_mode()? == "read_only" {
            self.audit(
                Some(input.session_id),
                &input.action,
                safe_target(&input),
                "denied",
                Some("read-only permission mode"),
            )?;
            return Ok(PcActionResult {
                status: "denied".to_owned(),
                approval_id: None,
                message: "Режим «Только чтение» запрещает изменяющие действия P6".to_owned(),
                result: None,
            });
        }
        let id = new_approval_id()?;
        let message = action_description(&input);
        self.audit(
            Some(input.session_id),
            &input.action,
            safe_target(&input),
            "pending",
            Some("user confirmation required"),
        )?;
        self.pending
            .lock()
            .map_err(|_| "P6 approval lock poisoned".to_owned())?
            .insert(
                id.clone(),
                PendingAction {
                    session_id: input.session_id,
                    input,
                    created: Instant::now(),
                },
            );
        Ok(PcActionResult {
            status: "confirmation_required".to_owned(),
            approval_id: Some(id),
            message,
            result: None,
        })
    }

    pub fn confirm_action(
        &self,
        approval_id: &str,
        approve: bool,
    ) -> Result<PcActionResult, String> {
        let pending = self
            .pending
            .lock()
            .map_err(|_| "P6 approval lock poisoned".to_owned())?
            .remove(approval_id)
            .ok_or_else(|| "approval request was not found or already used".to_owned())?;
        if pending.created.elapsed() > APPROVAL_TTL {
            self.audit(
                Some(pending.session_id),
                &pending.input.action,
                safe_target(&pending.input),
                "expired",
                Some("approval expired"),
            )?;
            return Err("approval request expired".to_owned());
        }
        if !approve {
            self.audit(
                Some(pending.session_id),
                &pending.input.action,
                safe_target(&pending.input),
                "rejected",
                Some("user rejected operation"),
            )?;
            return Ok(PcActionResult {
                status: "rejected".to_owned(),
                approval_id: None,
                message: "Операция отклонена пользователем".to_owned(),
                result: None,
            });
        }
        if self.permission_mode()? == "read_only" {
            self.audit(
                Some(pending.session_id),
                &pending.input.action,
                safe_target(&pending.input),
                "denied",
                Some("permission mode changed before confirmation"),
            )?;
            return Ok(PcActionResult {
                status: "denied".to_owned(),
                approval_id: None,
                message: "Режим «Только чтение» отменил ожидающее действие".to_owned(),
                result: None,
            });
        }
        self.validate_action_for_execution(&pending.input)?;
        self.audit(
            Some(pending.session_id),
            &pending.input.action,
            safe_target(&pending.input),
            "authorized",
            Some("confirmed by user"),
        )?;
        let value = pending.input.value.as_deref().unwrap_or("");
        let params = json!({
            "action": pending.input.action,
            "target": pending.input.target,
            "value": value,
            "expected_text": pending.input.expected_text,
        });
        match self.request_session(pending.session_id, "act", params, DEFAULT_REQUEST_TIMEOUT) {
            Ok(result) => {
                let worker_status = result
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or("completed");
                let verified = result
                    .get("verified")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let status = match worker_status {
                    "completed" if verified => "completed",
                    "completed" => "unverified",
                    other => other,
                };
                let detail = result.get("detail").and_then(Value::as_str).unwrap_or("");
                self.audit(
                    Some(pending.session_id),
                    &pending.input.action,
                    safe_target(&pending.input),
                    status,
                    Some(detail),
                )?;
                if status == "completed" {
                    let summary = summarize_state(&result);
                    if !summary.is_empty() {
                        self.update_runtime_summary(pending.session_id, &summary)?;
                    }
                }
                Ok(PcActionResult {
                    status: status.to_owned(),
                    approval_id: None,
                    message: action_outcome_message(status).to_owned(),
                    result: Some(result),
                })
            }
            Err(error) => {
                let _ = self.audit(
                    Some(pending.session_id),
                    &pending.input.action,
                    safe_target(&pending.input),
                    "failed",
                    Some(&error),
                );
                let _ = self.update_session(pending.session_id, "failed", &error);
                self.sessions
                    .lock()
                    .map_err(|_| "P6 session lock poisoned".to_owned())?
                    .remove(&pending.session_id);
                Err(error)
            }
        }
    }

    pub fn wait_text(&self, session_id: i64, text: &str, timeout_ms: u64) -> Result<Value, String> {
        let text = text.trim();
        if text.is_empty() || text.chars().count() > 300 {
            return Err("ожидаемый текст должен содержать от 1 до 300 символов".to_owned());
        }
        let timeout_ms = timeout_ms.clamp(100, 30_000);
        let result = self.request_session(
            session_id,
            "wait_text",
            json!({"text": text, "timeout_ms": timeout_ms}),
            Duration::from_millis(timeout_ms + 5_000),
        );
        match &result {
            Ok(value) => {
                let found = value.get("found").and_then(Value::as_bool).unwrap_or(false);
                self.audit(
                    Some(session_id),
                    "wait_text",
                    Some(text),
                    if found { "completed" } else { "timeout" },
                    value.get("detail").and_then(Value::as_str),
                )?;
            }
            Err(error) => {
                let _ = self.audit(
                    Some(session_id),
                    "wait_text",
                    Some(text),
                    "failed",
                    Some(error),
                );
            }
        }
        result
    }

    pub fn close_session(&self, session_id: i64) -> Result<(), String> {
        let runtime = self
            .sessions
            .lock()
            .map_err(|_| "P6 session lock poisoned".to_owned())?
            .remove(&session_id);
        drop_pending_for(&self.pending, session_id)?;
        if let Some(mut session) = runtime {
            session.worker.close();
        }
        self.update_session(session_id, "closed", "closed by user")?;
        self.audit(Some(session_id), "session.close", None, "completed", None)
    }

    pub fn panic_stop(&self) -> Result<usize, String> {
        let mut sessions = self
            .sessions
            .lock()
            .map_err(|_| "P6 session lock poisoned".to_owned())?;
        let count = sessions.len();
        let mut stopped = Vec::new();
        for (id, mut session) in sessions.drain() {
            session.worker.kill();
            stopped.push((id, session.target));
        }
        drop(sessions);
        for (id, _) in stopped {
            self.update_session(id, "panicked", "emergency stop")?;
        }
        self.pending
            .lock()
            .map_err(|_| "P6 approval lock poisoned".to_owned())?
            .clear();
        {
            let connection = self.lock_database()?;
            connection
                .execute("UPDATE pc_sessions SET status='panicked',detail='emergency stop',updated_at_unix_ms=?1 WHERE status IN ('active','opening')", params![now_ms()])
                .map_err(|e| e.to_string())?;
        }
        self.audit(
            None,
            "session.panic",
            None,
            "completed",
            Some("all P6 sessions and pending approvals stopped"),
        )?;
        Ok(count)
    }

    pub fn history(&self, limit: usize) -> Result<Vec<PcAuditView>, String> {
        let limit = limit.clamp(1, 200) as i64;
        let connection = self.lock_database()?;
        let mut statement = connection
            .prepare("SELECT id,session_id,action,target,status,detail,created_at_unix_ms FROM pc_audit ORDER BY id DESC LIMIT ?1")
            .map_err(|e| e.to_string())?;
        let rows = statement
            .query_map(params![limit], |row| {
                Ok(PcAuditView {
                    id: row.get(0)?,
                    session_id: row.get(1)?,
                    action: row.get(2)?,
                    target: row.get(3)?,
                    status: row.get(4)?,
                    detail: row.get(5)?,
                    created_at_unix_ms: row.get(6)?,
                })
            })
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        Ok(rows)
    }

    fn validate_action(&self, input: &PcActionInput) -> Result<(), String> {
        let runtime = self
            .sessions
            .lock()
            .map_err(|_| "P6 session lock poisoned".to_owned())?;
        let session = runtime
            .get(&input.session_id)
            .ok_or_else(|| "P6 session is not active".to_owned())?;
        let allowed: &[&str] = if session.kind == "browser" {
            &["navigate", "click", "fill", "press_key"]
        } else {
            &["focus", "invoke", "set_text"]
        };
        if !allowed.contains(&input.action.as_str()) {
            return Err(format!(
                "action {} is not supported for {}",
                input.action, session.kind
            ));
        }
        if input.target.as_deref().unwrap_or("").chars().count() > 200
            || input.value.as_deref().unwrap_or("").chars().count() > 2_000
            || input.expected_text.as_deref().unwrap_or("").chars().count() > 300
        {
            return Err("P6 action parameters exceed safe limits".to_owned());
        }
        if input.action == "navigate" {
            validate_allowed_url(
                input.value.as_deref().unwrap_or(""),
                &self.allowlisted_domains()?,
            )?;
        } else if input.action != "navigate"
            && input.target.as_deref().unwrap_or("").trim().is_empty()
        {
            return Err("element reference is required; observe the target first".to_owned());
        }
        if input.action == "fill" && input.value.as_deref().unwrap_or("").chars().count() > 1_000 {
            return Err("text value exceeds 1000 characters".to_owned());
        }
        if input.action == "set_text"
            && input.value.as_deref().unwrap_or("").chars().count() > 1_000
        {
            return Err("text value exceeds 1000 characters".to_owned());
        }
        Ok(())
    }

    fn validate_action_for_execution(&self, input: &PcActionInput) -> Result<(), String> {
        let runtime = self
            .sessions
            .lock()
            .map_err(|_| "P6 session lock poisoned".to_owned())?;
        if !runtime.contains_key(&input.session_id) {
            return Err("P6 session ended before confirmation".to_owned());
        }
        if input.action == "navigate" {
            validate_allowed_url(
                input.value.as_deref().unwrap_or(""),
                &self.allowlisted_domains()?,
            )?;
        }
        Ok(())
    }

    fn request_session(
        &self,
        session_id: i64,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        let mut sessions = self
            .sessions
            .lock()
            .map_err(|_| "P6 session lock poisoned".to_owned())?;
        let session = sessions
            .get_mut(&session_id)
            .ok_or_else(|| "P6 session is not active".to_owned())?;
        session.worker.request(method, params, timeout)
    }

    fn spawn_worker(&self) -> Result<Worker, String> {
        Worker::spawn(&self.python, &self.worker_script, &self.pc_root)
    }

    fn allowlisted_domains(&self) -> Result<Vec<String>, String> {
        let connection = self.lock_database()?;
        string_column(
            &connection,
            "SELECT domain FROM pc_allowlist_domains ORDER BY domain",
        )
    }

    fn allowlisted_apps(&self) -> Result<Vec<String>, String> {
        let connection = self.lock_database()?;
        string_column(
            &connection,
            "SELECT executable FROM pc_allowlist_apps ORDER BY executable",
        )
    }

    fn lock_database(&self) -> Result<std::sync::MutexGuard<'_, Connection>, String> {
        self.database
            .lock()
            .map_err(|_| "P6 database lock poisoned".to_owned())
    }

    fn update_runtime_summary(&self, session_id: i64, summary: &str) -> Result<(), String> {
        if let Some(session) = self
            .sessions
            .lock()
            .map_err(|_| "P6 session lock poisoned".to_owned())?
            .get_mut(&session_id)
        {
            session.summary = summary.to_owned();
        }
        self.update_session(session_id, "active", summary)
    }

    fn update_session(&self, session_id: i64, status: &str, detail: &str) -> Result<(), String> {
        self.lock_database()?
            .execute(
                "UPDATE pc_sessions SET status=?1,detail=?2,updated_at_unix_ms=?3 WHERE id=?4",
                params![status, detail, now_ms(), session_id],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    fn audit(
        &self,
        session_id: Option<i64>,
        action: &str,
        target: Option<&str>,
        status: &str,
        detail: Option<&str>,
    ) -> Result<(), String> {
        self.lock_database()?.execute(
            "INSERT INTO pc_audit(session_id,action,target,status,detail,created_at_unix_ms) VALUES(?1,?2,?3,?4,?5,?6)",
            params![session_id, action, target, status, detail, now_ms()],
        ).map_err(|e| e.to_string())?;
        Ok(())
    }

    fn close_kind_sessions(&self, kind: &str, detail: &str) -> Result<(), String> {
        let ids: Vec<i64> = self
            .sessions
            .lock()
            .map_err(|_| "P6 session lock poisoned".to_owned())?
            .iter()
            .filter(|(_, s)| s.kind == kind)
            .map(|(id, _)| *id)
            .collect();
        for id in ids {
            if let Some(mut session) = self
                .sessions
                .lock()
                .map_err(|_| "P6 session lock poisoned".to_owned())?
                .remove(&id)
            {
                session.worker.close();
            }
            drop_pending_for(&self.pending, id)?;
            self.update_session(id, "closed", detail)?;
            self.audit(
                Some(id),
                "session.policy_close",
                None,
                "completed",
                Some(detail),
            )?;
        }
        Ok(())
    }
}

impl Drop for PcControlService {
    fn drop(&mut self) {
        if let Ok(mut sessions) = self.sessions.lock() {
            for (_, mut session) in sessions.drain() {
                session.worker.kill();
            }
        }
    }
}

struct Worker {
    child: Child,
    stdin: ChildStdin,
    receiver: Receiver<String>,
    stderr_tail: Arc<Mutex<VecDeque<String>>>,
    next_id: u64,
}

impl Worker {
    fn spawn(python: &Path, script: &Path, work_dir: &Path) -> Result<Self, String> {
        if !script.is_file() {
            return Err(format!(
                "P6 worker script was not found: {}",
                script.display()
            ));
        }
        let mut command = Command::new(python);
        command
            .arg(script)
            .current_dir(work_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command.env_clear();
        for key in [
            "SYSTEMROOT",
            "WINDIR",
            "PATH",
            "USERPROFILE",
            "LOCALAPPDATA",
            "APPDATA",
            "TEMP",
            "TMP",
            "PROGRAMFILES",
            "PROGRAMFILES(X86)",
            "PROGRAMDATA",
            "HOMEDRIVE",
            "HOMEPATH",
            "HOME",
            "COMSPEC",
            "SYSTEMDRIVE",
            "NUMBER_OF_PROCESSORS",
            "PROCESSOR_ARCHITECTURE",
        ] {
            if let Some(value) = env::var_os(key) {
                command.env(key, value);
            }
        }
        for (key, value) in env::vars_os() {
            if key.to_string_lossy().starts_with("UAW_P6_") {
                command.env(key, value);
            }
        }
        command
            .env("PYTHONUTF8", "1")
            .env("PYTHONIOENCODING", "utf-8");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000);
        }
        let mut child = command
            .spawn()
            .map_err(|e| format!("cannot start P6 worker with {}: {e}", python.display()))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "P6 worker stdin is unavailable".to_owned())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "P6 worker stdout is unavailable".to_owned())?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| "P6 worker stderr is unavailable".to_owned())?;
        let (sender, receiver) = mpsc::channel();
        thread::Builder::new().name("uaw-p6-stdout".to_owned()).spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(bytes) if bytes > WORKER_RESPONSE_LIMIT => {
                        let _ = sender.send(json!({"id": null, "ok": false, "error": "P6 worker response exceeded the size limit"}).to_string());
                        break;
                    }
                    Ok(_) => { if sender.send(line.clone()).is_err() { break; } }
                }
            }
        }).map_err(|e| e.to_string())?;
        let stderr_tail = Arc::new(Mutex::new(VecDeque::new()));
        let tail = Arc::clone(&stderr_tail);
        thread::Builder::new()
            .name("uaw-p6-stderr".to_owned())
            .spawn(move || {
                for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                    if let Ok(mut tail) = tail.lock() {
                        if tail.len() >= 20 {
                            tail.pop_front();
                        }
                        tail.push_back(line.chars().take(500).collect());
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Self {
            child,
            stdin,
            receiver,
            stderr_tail,
            next_id: 1,
        })
    }

    fn request(&mut self, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        let encoded = json!({"id": id, "method": method, "params": params}).to_string();
        if encoded.len() > 1_000_000 {
            return Err("P6 worker request is too large".to_owned());
        }
        self.stdin
            .write_all(encoded.as_bytes())
            .and_then(|_| self.stdin.write_all(b"\n"))
            .and_then(|_| self.stdin.flush())
            .map_err(|e| {
                self.kill();
                format!("P6 worker input failed: {e}")
            })?;
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                self.kill();
                return Err(format!(
                    "P6 worker timed out after {} ms",
                    timeout.as_millis()
                ));
            }
            match self.receiver.recv_timeout(remaining) {
                Ok(line) => {
                    let response: Value = serde_json::from_str(&line)
                        .map_err(|e| format!("invalid P6 worker response: {e}"))?;
                    if response.get("id").and_then(Value::as_u64) != Some(id) {
                        continue;
                    }
                    if response.get("ok").and_then(Value::as_bool) == Some(true) {
                        return Ok(response.get("result").cloned().unwrap_or(Value::Null));
                    }
                    let message = response
                        .get("error")
                        .and_then(Value::as_str)
                        .unwrap_or("P6 worker failed");
                    let tail = self
                        .stderr_tail
                        .lock()
                        .ok()
                        .map(|items| {
                            items
                                .iter()
                                .rev()
                                .take(2)
                                .cloned()
                                .collect::<Vec<_>>()
                                .join(" | ")
                        })
                        .unwrap_or_default();
                    return Err(if tail.is_empty() {
                        message.to_owned()
                    } else {
                        format!("{message} ({tail})")
                    });
                }
                Err(RecvTimeoutError::Timeout) => {
                    self.kill();
                    return Err(format!(
                        "P6 worker timed out after {} ms",
                        timeout.as_millis()
                    ));
                }
                Err(RecvTimeoutError::Disconnected) => {
                    self.kill();
                    return Err("P6 worker exited unexpectedly".to_owned());
                }
            }
        }
    }

    fn close(&mut self) {
        let _ = self.request("close", json!({}), Duration::from_secs(3));
        let _ = self.child.wait();
    }

    fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.kill();
    }
}

fn string_column(connection: &Connection, sql: &str) -> Result<Vec<String>, String> {
    let mut statement = connection.prepare(sql).map_err(|e| e.to_string())?;
    let rows = statement
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(rows)
}

fn drop_pending_for(
    pending: &Mutex<HashMap<String, PendingAction>>,
    session_id: i64,
) -> Result<(), String> {
    pending
        .lock()
        .map_err(|_| "P6 approval lock poisoned".to_owned())?
        .retain(|_, item| item.session_id != session_id);
    Ok(())
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

fn new_approval_id() -> Result<String, String> {
    let mut bytes = [0_u8; 18];
    random_fill(&mut bytes).map_err(|e| format!("cannot generate P6 approval id: {e}"))?;
    Ok(format!(
        "p6-{}",
        bytes
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    ))
}

pub fn normalize_domain(value: &str) -> Result<String, String> {
    let domain = value
        .trim()
        .to_ascii_lowercase()
        .trim_end_matches('.')
        .to_owned();
    if domain.is_empty()
        || domain.len() > 253
        || domain.contains("://")
        || domain.contains('/')
        || domain.contains('*')
        || domain.contains(':')
    {
        return Err(
            "домен должен содержать только имя хоста, например example.com или 127.0.0.1"
                .to_owned(),
        );
    }
    if !domain
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
        || domain.starts_with('.')
        || domain.ends_with('.')
        || domain.contains("..")
    {
        return Err("некорректное имя домена".to_owned());
    }
    Ok(domain)
}

pub fn normalize_executable(value: &str) -> Result<String, String> {
    let executable = value.trim().to_ascii_lowercase();
    if executable.is_empty()
        || executable.len() > 128
        || !executable.ends_with(".exe")
        || executable.contains(['/', '\\', ':', '*', '?', '"'])
        || !executable[..executable.len() - 4]
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-' || b == b'_')
    {
        return Err("укажите имя исполняемого файла без пути, например notepad.exe".to_owned());
    }
    Ok(executable)
}

pub fn validate_allowed_url(value: &str, allowed_domains: &[String]) -> Result<(), String> {
    let url = reqwest::Url::parse(value.trim()).map_err(|_| "некорректный URL".to_owned())?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("разрешены только HTTP и HTTPS URL".to_owned());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("учётные данные в URL запрещены".to_owned());
    }
    let host = url
        .host_str()
        .ok_or_else(|| "URL должен содержать хост".to_owned())?
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if !allowed_domains.iter().any(|domain| domain == &host) {
        return Err("домен не входит в разрешённый список".to_owned());
    }
    if url.scheme() == "http" {
        let loopback =
            host == "localhost" || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback());
        if !loopback {
            return Err("незашифрованный HTTP разрешён только для localhost и loopback".to_owned());
        }
    }
    Ok(())
}

fn safe_target(input: &PcActionInput) -> Option<&str> {
    input.target.as_deref()
}

fn action_description(input: &PcActionInput) -> String {
    match input.action.as_str() {
        "navigate" => format!(
            "Перейти на {} в разрешённом домене",
            input.value.as_deref().unwrap_or("")
        ),
        "click" => format!(
            "Нажать элемент {} в сессии {}",
            input.target.as_deref().unwrap_or(""),
            input.session_id
        ),
        "fill" => format!(
            "Заполнить поле {} в сессии {} (значение скрыто в описании)",
            input.target.as_deref().unwrap_or(""),
            input.session_id
        ),
        "press_key" => format!(
            "Нажать клавишу в элементе {} сессии {}",
            input.target.as_deref().unwrap_or(""),
            input.session_id
        ),
        "focus" => format!(
            "Передать фокус элементу {} сессии {}",
            input.target.as_deref().unwrap_or(""),
            input.session_id
        ),
        "invoke" => format!(
            "Активировать элемент {} сессии {}",
            input.target.as_deref().unwrap_or(""),
            input.session_id
        ),
        "set_text" => format!(
            "Изменить текст элемента {} сессии {} (значение скрыто в описании)",
            input.target.as_deref().unwrap_or(""),
            input.session_id
        ),
        other => format!("Действие {other} в сессии {}", input.session_id),
    }
}

fn action_outcome_message(status: &str) -> &'static str {
    match status {
        "completed" => "Действие выполнено и проверено",
        "unverified" => "Действие выполнено, но результат не удалось подтвердить",
        "manual_control_detected" => "Обнаружен ручной захват управления; действие не выполнено",
        "blocked_redirect" => "Переход за пределы разрешённых доменов заблокирован",
        _ => "Действие завершилось без подтверждения",
    }
}

fn summarize_state(value: &Value) -> String {
    if let Some(url) = value.get("url").and_then(Value::as_str) {
        return url.chars().take(300).collect();
    }
    if let Some(detail) = value.get("detail").and_then(Value::as_str) {
        return detail.chars().take(300).collect();
    }
    if let Some(title) = value.get("title").and_then(Value::as_str) {
        return title.chars().take(300).collect();
    }
    if let Some(summary) = value.get("summary") {
        if let Some(url) = summary.get("url").and_then(Value::as_str) {
            return url.chars().take(300).collect();
        }
        if let Some(exe) = summary.get("exe").and_then(Value::as_str) {
            return format!(
                "{} · {}",
                exe,
                summary.get("title").and_then(Value::as_str).unwrap_or("")
            );
        }
    }
    String::new()
}

fn resolve_python() -> Option<PathBuf> {
    if let Some(path) = env::var_os("UAW_PYTHON_EXECUTABLE") {
        return Some(PathBuf::from(path));
    }
    if let Ok(cwd) = env::current_dir() {
        let candidate = cwd.join(".venv").join("Scripts").join("python.exe");
        if candidate.is_file() {
            return Some(candidate);
        }
        for ancestor in cwd.ancestors() {
            let candidate = ancestor.join(".venv").join("Scripts").join("python.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    if let Ok(exe) = env::current_exe() {
        for ancestor in exe.ancestors() {
            let candidate = ancestor.join(".venv").join("Scripts").join("python.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn resolve_worker() -> Result<PathBuf, String> {
    if let Some(path) = env::var_os("UAW_PC_WORKER") {
        return Ok(PathBuf::from(path));
    }
    if let Some(source) = env::var_os("UAW_ORCHESTRATOR_SOURCE") {
        let candidate = PathBuf::from(source)
            .join("uaw_orchestrator")
            .join("pc_worker.py");
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    if let Ok(cwd) = env::current_dir() {
        for ancestor in cwd.ancestors() {
            let candidate = ancestor
                .join("apps")
                .join("orchestrator")
                .join("uaw_orchestrator")
                .join("pc_worker.py");
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }
    let bundled = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("apps")
        .join("orchestrator")
        .join("uaw_orchestrator")
        .join("pc_worker.py");
    if bundled.is_file() {
        return Ok(bundled);
    }
    Err("P6 worker script apps/orchestrator/uaw_orchestrator/pc_worker.py was not found".to_owned())
}
