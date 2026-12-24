use crate::security::StorageRoot;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const MAX_TEXT_BYTES: u64 = 2_000_000;
const APPROVAL_TTL: Duration = Duration::from_secs(300);
const PERMISSION_MODE_KEY: &str = "tool_permission_mode";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolPermissionMode {
    ReadOnly,
    #[default]
    Confirm,
    AutoProject,
}

impl ToolPermissionMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "read_only",
            Self::Confirm => "confirm",
            Self::AutoProject => "auto_project",
        }
    }

    pub fn parse(value: &str) -> Result<Self, String> {
        match value {
            "read_only" => Ok(Self::ReadOnly),
            "confirm" => Ok(Self::Confirm),
            "auto_project" => Ok(Self::AutoProject),
            _ => Err("unknown tool permission mode".to_owned()),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ToolView {
    pub name: String,
    pub description: String,
    pub permission: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InvokeToolInput {
    pub tool: String,
    pub path: Option<String>,
    pub content: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ToolOutcome {
    pub status: String,
    pub approval_id: Option<String>,
    pub message: String,
    pub result: Option<Value>,
}

#[derive(Debug, Serialize)]
pub struct ToolAuditView {
    pub id: i64,
    pub tool: String,
    pub target_path: Option<String>,
    pub status: String,
    pub detail: Option<String>,
    pub created_at_unix_ms: i64,
}

#[derive(Debug, Clone)]
struct Pending {
    input: InvokeToolInput,
    created: std::time::Instant,
}

pub struct ToolGateway {
    root: StorageRoot,
    connection: Mutex<Connection>,
    pending: Mutex<HashMap<String, Pending>>,
    permission_mode: Mutex<ToolPermissionMode>,
    sequence: AtomicU64,
}

impl ToolGateway {
    pub fn open(storage_root: &Path) -> Result<Self, String> {
        let root = StorageRoot::create(storage_root).map_err(|e| e.to_string())?;
        let database = root
            .resolve_for_write(Path::new("metadata/uaw.db"))
            .map_err(|e| e.to_string())?;
        root.create_dir_all(Path::new("projects"))
            .map_err(|e| format!("create projects root: {e}"))?;
        let connection = Connection::open(database).map_err(|e| e.to_string())?;
        connection
            .busy_timeout(Duration::from_secs(5))
            .map_err(|e| e.to_string())?;
        connection
            .execute_batch("PRAGMA foreign_keys=ON; PRAGMA journal_mode=WAL;")
            .map_err(|e| e.to_string())?;
        let stored_mode = connection
            .query_row(
                "SELECT value FROM app_state WHERE key=?1",
                params![PERMISSION_MODE_KEY],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(|e| e.to_string())?
            .and_then(|value| ToolPermissionMode::parse(&value).ok())
            .unwrap_or_default();
        Ok(Self {
            root,
            connection: Mutex::new(connection),
            pending: Mutex::new(HashMap::new()),
            permission_mode: Mutex::new(stored_mode),
            sequence: AtomicU64::new(1),
        })
    }

    pub fn list_tools(&self) -> Vec<ToolView> {
        let mode = self.permission_mode().unwrap_or_default();
        vec![
            tool(
                "project.list",
                "Показать файлы в каталоге projects",
                "allow",
            ),
            tool(
                "project.read_text",
                "Прочитать UTF-8 файл внутри projects",
                "allow",
            ),
            tool(
                "project.write_text",
                "Создать или перезаписать текстовый файл внутри projects",
                write_permission(mode),
            ),
            tool(
                "project.mkdir",
                "Создать каталог внутри projects",
                write_permission(mode),
            ),
            tool(
                "project.delete",
                "Удалить один файл внутри projects",
                delete_permission(mode),
            ),
            tool("command.execute", "Выполнение произвольных команд", "deny"),
            tool(
                "network.request",
                "Произвольный сетевой запрос инструмента",
                "deny",
            ),
        ]
    }

    pub fn permission_mode(&self) -> Result<ToolPermissionMode, String> {
        self.permission_mode
            .lock()
            .map(|mode| *mode)
            .map_err(|_| "permission mode lock poisoned".to_owned())
    }

    pub fn set_permission_mode(
        &self,
        mode: ToolPermissionMode,
    ) -> Result<ToolPermissionMode, String> {
        {
            let mut connection = self
                .connection
                .lock()
                .map_err(|_| "tool audit lock poisoned".to_owned())?;
            let transaction = connection.transaction().map_err(|e| e.to_string())?;
            transaction
                .execute(
                    "INSERT INTO app_state(key,value,updated_at_unix_ms) VALUES(?1,?2,?3)
                     ON CONFLICT(key) DO UPDATE SET value=excluded.value,updated_at_unix_ms=excluded.updated_at_unix_ms",
                    params![PERMISSION_MODE_KEY, mode.as_str(), now_ms()],
                )
                .map_err(|e| e.to_string())?;
            transaction
                .execute(
                    "INSERT INTO tool_audit(tool,target_path,status,detail,created_at_unix_ms) VALUES(?1,?2,?3,?4,?5)",
                    params!["permissions.set", Option::<String>::None, "updated", Some(mode.as_str()), now_ms()],
                )
                .map_err(|e| e.to_string())?;
            transaction.commit().map_err(|e| e.to_string())?;
        }
        *self
            .permission_mode
            .lock()
            .map_err(|_| "permission mode lock poisoned".to_owned())? = mode;
        Ok(mode)
    }

    pub fn invoke(&self, input: InvokeToolInput) -> Result<ToolOutcome, String> {
        match input.tool.as_str() {
            "project.list" | "project.read_text" => {
                // Durable audit intent is written before any observable operation.
                self.audit(&input, "executing", Some("allowed read operation"))?;
                let value = self.execute(&input)?;
                let _ = self.audit(&input, "completed", Some("allowed read operation"));
                Ok(completed(value))
            }
            "project.write_text" | "project.mkdir" => match self.permission_mode()? {
                ToolPermissionMode::ReadOnly => self.denied(
                    &input,
                    "read-only permission mode",
                    "Режим «Только чтение» запрещает изменять файлы",
                ),
                ToolPermissionMode::AutoProject => {
                    self.audit(
                        &input,
                        "executing",
                        Some("allowed in projects by permission mode"),
                    )?;
                    let value = self.execute(&input)?;
                    let _ = self.audit(&input, "completed", Some("allowed in projects"));
                    Ok(completed(value))
                }
                ToolPermissionMode::Confirm => self.require_confirmation(input),
            },
            "project.delete" => match self.permission_mode()? {
                ToolPermissionMode::ReadOnly => self.denied(
                    &input,
                    "read-only permission mode",
                    "Режим «Только чтение» запрещает удалять файлы",
                ),
                ToolPermissionMode::Confirm | ToolPermissionMode::AutoProject => {
                    self.require_confirmation(input)
                }
            },
            _ => self.denied(
                &input,
                "tool is denied by default",
                "Инструмент запрещён политикой UAW",
            ),
        }
    }

    fn denied(
        &self,
        input: &InvokeToolInput,
        detail: &str,
        message: &str,
    ) -> Result<ToolOutcome, String> {
        self.audit(input, "denied", Some(detail))?;
        Ok(ToolOutcome {
            status: "denied".to_owned(),
            approval_id: None,
            message: message.to_owned(),
            result: None,
        })
    }

    fn require_confirmation(&self, input: InvokeToolInput) -> Result<ToolOutcome, String> {
        let id = approval_id(self.sequence.fetch_add(1, Ordering::Relaxed))?;
        let message = description_for(&input);
        // Do not create an executable pending approval unless its intent is audited.
        self.audit(&input, "pending", Some("user confirmation required"))?;
        self.pending
            .lock()
            .map_err(|_| "approval lock poisoned".to_owned())?
            .insert(
                id.clone(),
                Pending {
                    input,
                    created: std::time::Instant::now(),
                },
            );
        Ok(ToolOutcome {
            status: "confirmation_required".to_owned(),
            approval_id: Some(id),
            message,
            result: None,
        })
    }

    pub fn confirm(&self, approval_id: &str, approve: bool) -> Result<ToolOutcome, String> {
        let pending = self
            .pending
            .lock()
            .map_err(|_| "approval lock poisoned".to_owned())?
            .remove(approval_id)
            .ok_or_else(|| "approval request was not found or already used".to_owned())?;
        if pending.created.elapsed() > APPROVAL_TTL {
            self.audit(&pending.input, "expired", Some("approval expired"))?;
            return Err("approval request expired".to_owned());
        }
        if !approve {
            self.audit(&pending.input, "rejected", Some("user rejected operation"))?;
            return Ok(ToolOutcome {
                status: "rejected".to_owned(),
                approval_id: None,
                message: "Операция отклонена пользователем".to_owned(),
                result: None,
            });
        }
        // A mode change while an approval is pending must never widen access.
        if self.permission_mode()? == ToolPermissionMode::ReadOnly {
            return self.denied(
                &pending.input,
                "read-only permission mode changed before confirmation",
                "Режим «Только чтение» отменил ожидающее изменение",
            );
        }
        // Fail closed: a confirmed side effect is never started unless its authorization
        // record has been durably appended first.
        self.audit(&pending.input, "authorized", Some("confirmed by user"))?;
        let result = self.execute(&pending.input)?;
        let _ = self.audit(&pending.input, "completed", Some("confirmed by user"));
        Ok(completed(result))
    }

    pub fn pending_description(&self, approval_id: &str) -> Result<String, String> {
        let pending = self
            .pending
            .lock()
            .map_err(|_| "approval lock poisoned".to_owned())?;
        pending
            .get(approval_id)
            .filter(|item| item.created.elapsed() <= APPROVAL_TTL)
            .map(|item| description_for(&item.input))
            .ok_or_else(|| "approval request was not found, expired, or already used".to_owned())
    }

    pub fn history(&self) -> Result<Vec<ToolAuditView>, String> {
        let connection = self
            .connection
            .lock()
            .map_err(|_| "tool audit lock poisoned".to_owned())?;
        let mut statement = connection.prepare("SELECT id,tool,target_path,status,detail,created_at_unix_ms FROM tool_audit ORDER BY id DESC LIMIT 100").map_err(|e| e.to_string())?;
        let rows = statement
            .query_map([], |row| {
                Ok(ToolAuditView {
                    id: row.get(0)?,
                    tool: row.get(1)?,
                    target_path: row.get(2)?,
                    status: row.get(3)?,
                    detail: row.get(4)?,
                    created_at_unix_ms: row.get(5)?,
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    fn execute(&self, input: &InvokeToolInput) -> Result<Value, String> {
        match input.tool.as_str() {
            "project.list" => {
                let relative = project_relative(input.path.as_deref().unwrap_or(""))?;
                let directory = self
                    .root
                    .resolve_for_read(&relative)
                    .map_err(|e| format!("unsafe project path: {e}"))?;
                if !directory.is_dir() {
                    return Err("project path is not a directory".to_owned());
                }
                let mut entries = Vec::new();
                for item in fs::read_dir(directory)
                    .map_err(|e| e.to_string())?
                    .take(500)
                {
                    let item = item.map_err(|e| e.to_string())?;
                    let metadata = fs::symlink_metadata(item.path()).map_err(|e| e.to_string())?;
                    if is_reparse(&metadata) {
                        continue;
                    }
                    entries.push(json!({"name":item.file_name().to_string_lossy(),"directory":metadata.is_dir(),"bytes":metadata.len()}));
                }
                Ok(json!(entries))
            }
            "project.read_text" => {
                let path = input
                    .path
                    .as_deref()
                    .ok_or_else(|| "path is required".to_owned())?;
                let mut file = self
                    .root
                    .open_read_file(&project_relative(path)?)
                    .map_err(|e| format!("unsafe project path: {e}"))?;
                let metadata = file.metadata().map_err(|e| e.to_string())?;
                if !metadata.is_file() {
                    return Err("project path is not a file".to_owned());
                }
                if metadata.len() > MAX_TEXT_BYTES {
                    return Err("text file exceeds 2 MB limit".to_owned());
                }
                let mut text = String::new();
                file.read_to_string(&mut text)
                    .map_err(|e| format!("file is not readable UTF-8 text: {e}"))?;
                Ok(json!({"path":path,"content":text,"bytes":metadata.len()}))
            }
            "project.write_text" => {
                let path = input
                    .path
                    .as_deref()
                    .ok_or_else(|| "path is required".to_owned())?;
                let content = input.content.as_deref().unwrap_or("");
                if content.len() > MAX_TEXT_BYTES as usize {
                    return Err("text content exceeds 2 MB limit".to_owned());
                }
                let mut file = self
                    .root
                    .open_write_file(&project_relative(path)?, false)
                    .map_err(|e| format!("unsafe project path: {e}"))?;
                file.write_all(content.as_bytes())
                    .map_err(|e| e.to_string())?;
                file.flush().map_err(|e| e.to_string())?;
                Ok(json!({"path":path,"bytes":content.len()}))
            }
            "project.mkdir" => {
                let path = input
                    .path
                    .as_deref()
                    .ok_or_else(|| "path is required".to_owned())?;
                self.root
                    .create_dir_all(&project_relative(path)?)
                    .map_err(|e| format!("unsafe project path: {e}"))?;
                Ok(json!({"path":path,"created":true}))
            }
            "project.delete" => {
                let path = input
                    .path
                    .as_deref()
                    .ok_or_else(|| "path is required".to_owned())?;
                self.root
                    .delete_file(&project_relative(path)?)
                    .map_err(|e| format!("unsafe project path: {e}"))?;
                Ok(json!({"path":path,"deleted":true}))
            }
            _ => Err("tool is not executable".to_owned()),
        }
    }

    fn audit(
        &self,
        input: &InvokeToolInput,
        status: &str,
        detail: Option<&str>,
    ) -> Result<(), String> {
        let connection = self
            .connection
            .lock()
            .map_err(|_| "tool audit lock poisoned".to_owned())?;
        connection.execute("INSERT INTO tool_audit(tool,target_path,status,detail,created_at_unix_ms) VALUES(?1,?2,?3,?4,?5)",
            params![input.tool,input.path,status,detail,now_ms()]).map_err(|e| e.to_string())?;
        Ok(())
    }
}

fn approval_id(sequence: u64) -> Result<String, String> {
    let mut random = [0u8; 32];
    #[cfg(windows)]
    {
        use windows_sys::Win32::Security::Cryptography::{
            BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        };
        // SAFETY: the buffer is valid for writes and the system RNG needs no provider handle.
        let status = unsafe {
            BCryptGenRandom(
                std::ptr::null_mut(),
                random.as_mut_ptr(),
                random.len() as u32,
                BCRYPT_USE_SYSTEM_PREFERRED_RNG,
            )
        };
        if status < 0 {
            return Err(format!(
                "cannot generate secure approval id: NTSTATUS {status}"
            ));
        }
    }
    #[cfg(not(windows))]
    {
        use std::io::Read;
        std::fs::File::open("/dev/urandom")
            .and_then(|mut file| file.read_exact(&mut random))
            .map_err(|error| format!("cannot generate secure approval id: {error}"))?;
    }
    let mut value = String::from("approval-");
    for byte in random {
        use std::fmt::Write as _;
        write!(&mut value, "{byte:02x}").map_err(|error| error.to_string())?;
    }
    let _ = sequence;
    Ok(value)
}

fn tool(name: &str, description: &str, permission: &str) -> ToolView {
    ToolView {
        name: name.to_owned(),
        description: description.to_owned(),
        permission: permission.to_owned(),
    }
}

fn write_permission(mode: ToolPermissionMode) -> &'static str {
    match mode {
        ToolPermissionMode::ReadOnly => "deny",
        ToolPermissionMode::Confirm => "require-confirmation",
        ToolPermissionMode::AutoProject => "allow",
    }
}

fn delete_permission(mode: ToolPermissionMode) -> &'static str {
    match mode {
        ToolPermissionMode::ReadOnly => "deny",
        ToolPermissionMode::Confirm | ToolPermissionMode::AutoProject => "require-confirmation",
    }
}

fn completed(result: Value) -> ToolOutcome {
    ToolOutcome {
        status: "completed".to_owned(),
        approval_id: None,
        message: "Операция выполнена".to_owned(),
        result: Some(result),
    }
}

fn description_for(input: &InvokeToolInput) -> String {
    let action = match input.tool.as_str() {
        "project.write_text" => "запись файла",
        "project.mkdir" => "создание папки",
        "project.delete" => "удаление файла",
        _ => input.tool.as_str(),
    };
    format!(
        "Подтвердите действие «{action}» для пути «{}»",
        input.path.as_deref().unwrap_or("корень projects")
    )
}

fn project_relative(path: &str) -> Result<PathBuf, String> {
    if path.contains('\0') || Path::new(path).is_absolute() {
        return Err("project path must be relative".to_owned());
    }
    let clean = path.trim_start_matches(['/', '\\']);
    let relative = if clean.is_empty() {
        PathBuf::from("projects")
    } else {
        PathBuf::from("projects").join(clean)
    };
    Ok(relative)
}

#[cfg(windows)]
fn is_reparse(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    metadata.file_attributes() & 0x400 != 0
}

#[cfg(not(windows))]
fn is_reparse(metadata: &fs::Metadata) -> bool {
    metadata.file_type().is_symlink()
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Database;
    use tempfile::tempdir;

    #[test]
    fn write_requires_confirmation_and_audit_never_accepts_caller_flag() {
        let directory = tempdir().unwrap();
        let root = directory.path().join("data");
        Database::open(&root.join("metadata").join("uaw.db")).unwrap();
        let gateway = ToolGateway::open(&root).unwrap();
        let input = InvokeToolInput {
            tool: "project.write_text".to_owned(),
            path: Some("hello.txt".to_owned()),
            content: Some("world".to_owned()),
        };
        let pending = gateway.invoke(input).unwrap();
        assert_eq!(pending.status, "confirmation_required");
        assert!(!root.join("projects").join("hello.txt").exists());
        let completed = gateway
            .confirm(pending.approval_id.as_deref().unwrap(), true)
            .unwrap();
        assert_eq!(completed.status, "completed");
        assert_eq!(
            fs::read_to_string(root.join("projects").join("hello.txt")).unwrap(),
            "world"
        );
        let history = gateway.history().unwrap();
        assert_eq!(history.len(), 3);
        assert!(history.iter().any(|entry| entry.status == "authorized"));
        assert!(gateway
            .confirm(pending.approval_id.as_deref().unwrap(), true)
            .is_err());
    }

    #[test]
    fn traversal_command_and_network_are_denied() {
        let directory = tempdir().unwrap();
        let root = directory.path().join("data");
        Database::open(&root.join("metadata").join("uaw.db")).unwrap();
        let gateway = ToolGateway::open(&root).unwrap();
        assert_eq!(
            gateway
                .invoke(InvokeToolInput {
                    tool: "command.execute".to_owned(),
                    path: None,
                    content: None
                })
                .unwrap()
                .status,
            "denied"
        );
        assert!(gateway
            .invoke(InvokeToolInput {
                tool: "project.read_text".to_owned(),
                path: Some("../outside.txt".to_owned()),
                content: None
            })
            .is_err());
    }

    #[test]
    fn permission_modes_enforce_and_persist_expected_access() {
        let directory = tempdir().unwrap();
        let root = directory.path().join("data");
        let database = root.join("metadata").join("uaw.db");
        Database::open(&database).unwrap();
        let gateway = ToolGateway::open(&root).unwrap();
        assert_eq!(
            gateway.permission_mode().unwrap(),
            ToolPermissionMode::Confirm
        );

        gateway
            .set_permission_mode(ToolPermissionMode::ReadOnly)
            .unwrap();
        let denied = gateway
            .invoke(InvokeToolInput {
                tool: "project.write_text".to_owned(),
                path: Some("denied.txt".to_owned()),
                content: Some("no".to_owned()),
            })
            .unwrap();
        assert_eq!(denied.status, "denied");
        assert!(!root.join("projects").join("denied.txt").exists());

        gateway
            .set_permission_mode(ToolPermissionMode::AutoProject)
            .unwrap();
        let completed = gateway
            .invoke(InvokeToolInput {
                tool: "project.write_text".to_owned(),
                path: Some("automatic.txt".to_owned()),
                content: Some("allowed".to_owned()),
            })
            .unwrap();
        assert_eq!(completed.status, "completed");
        assert_eq!(
            fs::read_to_string(root.join("projects").join("automatic.txt")).unwrap(),
            "allowed"
        );
        let pending_delete = gateway
            .invoke(InvokeToolInput {
                tool: "project.delete".to_owned(),
                path: Some("automatic.txt".to_owned()),
                content: None,
            })
            .unwrap();
        assert_eq!(pending_delete.status, "confirmation_required");
        let pending_delete_message = pending_delete.message.clone();
        assert!(pending_delete_message.contains("удаление файла"));
        assert!(pending_delete_message.contains("automatic.txt"));
        drop(gateway);

        let reopened = ToolGateway::open(&root).unwrap();
        assert_eq!(
            reopened.permission_mode().unwrap(),
            ToolPermissionMode::AutoProject
        );
        assert_eq!(
            reopened
                .list_tools()
                .into_iter()
                .find(|item| item.name == "project.write_text")
                .unwrap()
                .permission,
            "allow"
        );
        assert_eq!(
            reopened
                .invoke(InvokeToolInput {
                    tool: "command.execute".to_owned(),
                    path: None,
                    content: None,
                })
                .unwrap()
                .status,
            "denied"
        );

        reopened
            .set_permission_mode(ToolPermissionMode::Confirm)
            .unwrap();
        let pending_write = reopened
            .invoke(InvokeToolInput {
                tool: "project.write_text".to_owned(),
                path: Some("after-switch.txt".to_owned()),
                content: Some("not written".to_owned()),
            })
            .unwrap();
        let approval_id = pending_write.approval_id.expect("approval id");
        reopened
            .set_permission_mode(ToolPermissionMode::ReadOnly)
            .unwrap();
        let after_switch = reopened.confirm(&approval_id, true).unwrap();
        assert_eq!(after_switch.status, "denied");
        assert!(!root.join("projects").join("after-switch.txt").exists());
    }
}
