use crate::db::Database;
use crate::security::StorageRoot;
use reqwest::blocking::Client;
use reqwest::header::CONTENT_TYPE;
use reqwest::Url;
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const MAX_COMFY_OUTPUTS: usize = 32;
const MAX_COMFY_IMAGE_BYTES: u64 = 50 * 1024 * 1024;
const MAX_COMFY_VIDEO_BYTES: u64 = 512 * 1024 * 1024;
const MAX_COMFY_TOTAL_BYTES: u64 = 768 * 1024 * 1024;
const MAX_COMFY_JSON_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Debug, Clone, Serialize)]
pub struct ComfyOutputFile {
    pub relative_path: String,
    pub node_id: String,
    pub content_type: String,
    pub bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ComfyOutputCollection {
    pub prompt_id: String,
    pub files: Vec<ComfyOutputFile>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ComfyJobView {
    pub id: i64,
    pub label: String,
    pub kind: String,
    pub status: String,
    pub prompt_id: Option<String>,
    pub parameters: Option<Value>,
    pub provenance: Option<Value>,
    pub outputs: Option<Value>,
    pub error: Option<String>,
    pub attempts: i64,
    pub created_at_unix_ms: i64,
    pub started_at_unix_ms: Option<i64>,
    pub finished_at_unix_ms: Option<i64>,
    pub updated_at_unix_ms: i64,
}

pub struct ComfyService {
    endpoint: RwLock<Option<Url>>,
    default_endpoint: Option<Url>,
    client: Client,
    storage: Option<StorageRoot>,
    jobs: Option<Mutex<Connection>>,
}

impl ComfyService {
    pub fn from_environment() -> Result<Self, String> {
        Self::build(environment_endpoint()?, None)
    }

    pub fn from_environment_with_storage(storage_root: &Path) -> Result<Self, String> {
        let storage = StorageRoot::create(storage_root).map_err(|error| error.to_string())?;
        Self::build(environment_endpoint()?, Some(storage))
    }

    pub fn new(endpoint: Option<Url>) -> Result<Self, String> {
        Self::build(endpoint, None)
    }

    pub fn with_storage(endpoint: Option<Url>, storage_root: &Path) -> Result<Self, String> {
        let storage = StorageRoot::create(storage_root).map_err(|error| error.to_string())?;
        Self::build(endpoint, Some(storage))
    }

    fn build(endpoint: Option<Url>, storage: Option<StorageRoot>) -> Result<Self, String> {
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(120))
            .build()
            .map_err(|error| error.to_string())?;
        let jobs = if let Some(root) = storage.as_ref() {
            let database_path = root
                .resolve_for_write(Path::new("metadata/uaw.db"))
                .map_err(|error| error.to_string())?;
            Database::open(&database_path).map_err(|error| error.to_string())?;
            let connection = Connection::open(&database_path).map_err(|error| error.to_string())?;
            connection
                .busy_timeout(Duration::from_secs(5))
                .map_err(|error| error.to_string())?;
            connection
                .execute_batch("PRAGMA foreign_keys=ON; PRAGMA journal_mode=WAL;")
                .map_err(|error| error.to_string())?;
            Some(Mutex::new(connection))
        } else {
            None
        };
        Ok(Self {
            default_endpoint: endpoint.clone(),
            endpoint: RwLock::new(endpoint),
            client,
            storage,
            jobs,
        })
    }

    pub fn capability(&self) -> Value {
        let endpoint = self
            .endpoint
            .read()
            .ok()
            .and_then(|value| value.as_ref().map(|url| url.as_str().to_owned()));
        json!({"available": endpoint.is_some(), "endpoint": endpoint, "scope": "loopback only"})
    }

    /// Switches the adapter to the loopback endpoint of a server started by
    /// UAW. Passing `None` restores the endpoint supplied at application start.
    pub fn set_managed_endpoint(&self, endpoint: Option<&str>) -> Result<(), String> {
        let validated = endpoint.map(validate_endpoint).transpose()?;
        let mut current = self
            .endpoint
            .write()
            .map_err(|_| "ComfyUI endpoint lock poisoned".to_owned())?;
        *current = validated;
        Ok(())
    }

    pub fn reset_managed_endpoint(&self) {
        if let Ok(mut current) = self.endpoint.write() {
            *current = self.default_endpoint.clone();
        }
    }

    /// Adds a workflow to the durable local queue. Submitting only persists the
    /// request; the background worker sends it when ComfyUI is ready.
    pub fn enqueue_job(
        &self,
        label: Option<&str>,
        workflow: Value,
    ) -> Result<ComfyJobView, String> {
        self.enqueue_job_with_metadata("image", label, workflow, None, None)
    }

    /// Добавляет задание изображения с параметрами и провенансом модели.
    pub fn enqueue_image_job(
        &self,
        label: Option<&str>,
        workflow: Value,
        parameters: Value,
        provenance: Value,
    ) -> Result<ComfyJobView, String> {
        self.enqueue_job_with_metadata("image", label, workflow, Some(parameters), Some(provenance))
    }

    /// Добавляет видеошаблон в ту же сохраняемую очередь и хранит параметры
    /// запроса и провенанс отдельно от JSON workflow.
    pub fn enqueue_video_job(
        &self,
        label: Option<&str>,
        workflow: Value,
        parameters: Value,
        provenance: Value,
    ) -> Result<ComfyJobView, String> {
        self.enqueue_job_with_metadata("video", label, workflow, Some(parameters), Some(provenance))
    }

    fn enqueue_job_with_metadata(
        &self,
        kind: &str,
        label: Option<&str>,
        workflow: Value,
        parameters: Option<Value>,
        provenance: Option<Value>,
    ) -> Result<ComfyJobView, String> {
        if !workflow.is_object() {
            return Err("ComfyUI workflow must be a JSON object".to_owned());
        }
        let workflow_json = workflow.to_string();
        if workflow_json.len() as u64 > MAX_COMFY_JSON_BYTES {
            return Err("workflow exceeds the 4 MB limit".to_owned());
        }
        let label = label
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or(if kind == "video" {
                "Генерация видео"
            } else {
                "Генерация изображения"
            })
            .chars()
            .take(120)
            .collect::<String>();
        let parameters_json = parameters.map(|value| value.to_string());
        let provenance_json = provenance.map(|value| value.to_string());
        let connection = self.jobs()?;
        let connection = connection
            .lock()
            .map_err(|_| "ComfyUI queue lock poisoned".to_owned())?;
        let now = now_ms();
        connection
            .execute(
                "INSERT INTO comfy_jobs(label,kind,workflow_json,parameters_json,provenance_json,status, \
                 created_at_unix_ms,updated_at_unix_ms) VALUES(?1,?2,?3,?4,?5,'queued',?6,?6)",
                params![label, kind, workflow_json, parameters_json, provenance_json, now],
            )
            .map_err(|error| error.to_string())?;
        let id = connection.last_insert_rowid();
        drop(connection);
        self.get_job(id)
    }

    pub fn list_jobs(&self, limit: u32) -> Result<Vec<ComfyJobView>, String> {
        self.list_jobs_for_kind(None, limit)
    }

    pub fn list_jobs_for_kind(
        &self,
        kind: Option<&str>,
        limit: u32,
    ) -> Result<Vec<ComfyJobView>, String> {
        let limit = limit.clamp(1, 200) as i64;
        let ids = {
            let connection = self.jobs()?;
            let connection = connection
                .lock()
                .map_err(|_| "ComfyUI queue lock poisoned".to_owned())?;
            if let Some(kind) = kind {
                let mut statement = connection
                    .prepare("SELECT id FROM comfy_jobs WHERE kind=?1 ORDER BY id DESC LIMIT ?2")
                    .map_err(|error| error.to_string())?;
                let ids = statement
                    .query_map(params![kind, limit], |row| row.get::<_, i64>(0))
                    .map_err(|error| error.to_string())?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|error| error.to_string())?;
                ids
            } else {
                let mut statement = connection
                    .prepare("SELECT id FROM comfy_jobs ORDER BY id DESC LIMIT ?1")
                    .map_err(|error| error.to_string())?;
                let ids = statement
                    .query_map(params![limit], |row| row.get::<_, i64>(0))
                    .map_err(|error| error.to_string())?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|error| error.to_string())?;
                ids
            }
        };
        ids.into_iter().map(|id| self.get_job(id)).collect()
    }

    pub fn get_job(&self, id: i64) -> Result<ComfyJobView, String> {
        let connection = self.jobs()?;
        let connection = connection
            .lock()
            .map_err(|_| "ComfyUI queue lock poisoned".to_owned())?;
        connection
            .query_row(
                "SELECT id,label,status,prompt_id,outputs_json,error,attempts, \
                 created_at_unix_ms,started_at_unix_ms,finished_at_unix_ms,updated_at_unix_ms, \
                 kind,parameters_json,provenance_json \
                 FROM comfy_jobs WHERE id=?1",
                params![id],
                |row| {
                    let outputs: Option<String> = row.get(4)?;
                    Ok(ComfyJobView {
                        id: row.get(0)?,
                        label: row.get(1)?,
                        kind: row.get(11)?,
                        status: row.get(2)?,
                        prompt_id: row.get(3)?,
                        parameters: row
                            .get::<_, Option<String>>(12)?
                            .and_then(|value| serde_json::from_str(&value).ok()),
                        provenance: row
                            .get::<_, Option<String>>(13)?
                            .and_then(|value| serde_json::from_str(&value).ok()),
                        outputs: outputs.and_then(|value| serde_json::from_str(&value).ok()),
                        error: row.get(5)?,
                        attempts: row.get(6)?,
                        created_at_unix_ms: row.get(7)?,
                        started_at_unix_ms: row.get(8)?,
                        finished_at_unix_ms: row.get(9)?,
                        updated_at_unix_ms: row.get(10)?,
                    })
                },
            )
            .map_err(|error| error.to_string())
    }

    pub fn cancel_job(&self, id: i64) -> Result<ComfyJobView, String> {
        let job = self.get_job(id)?;
        if matches!(job.status.as_str(), "completed" | "failed" | "cancelled") {
            return Ok(job);
        }
        if matches!(job.status.as_str(), "submitted" | "running") && job.prompt_id.is_some() {
            self.interrupt()?;
        }
        let connection = self.jobs()?;
        let connection = connection
            .lock()
            .map_err(|_| "ComfyUI queue lock poisoned".to_owned())?;
        let now = now_ms();
        connection
            .execute(
                "UPDATE comfy_jobs SET status='cancelled',error=?,finished_at_unix_ms=?, \
                 updated_at_unix_ms=? WHERE id=? AND status IN ('queued','submitted','running')",
                params!["Отменено пользователем", now, now, id],
            )
            .map_err(|error| error.to_string())?;
        drop(connection);
        self.get_job(id)
    }

    pub fn retry_job(&self, id: i64) -> Result<ComfyJobView, String> {
        let (workflow_json, kind, parameters_json, provenance_json, label) = {
            let connection = self.jobs()?;
            let connection = connection
                .lock()
                .map_err(|_| "ComfyUI queue lock poisoned".to_owned())?;
            connection
                .query_row(
                    "SELECT workflow_json,kind,parameters_json,provenance_json,label \
                     FROM comfy_jobs WHERE id=?1",
                    params![id],
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, Option<String>>(2)?,
                            row.get::<_, Option<String>>(3)?,
                            row.get::<_, String>(4)?,
                        ))
                    },
                )
                .map_err(|error| error.to_string())?
        };
        let workflow: Value =
            serde_json::from_str(&workflow_json).map_err(|error| error.to_string())?;
        let parameters = parameters_json
            .as_deref()
            .and_then(|value| serde_json::from_str::<Value>(value).ok());
        let provenance = provenance_json
            .as_deref()
            .and_then(|value| serde_json::from_str::<Value>(value).ok());
        self.enqueue_job_with_metadata(
            &kind,
            Some(&format!("{label} · повтор")),
            workflow,
            parameters,
            provenance,
        )
    }

    /// Advances the durable queue by one step. It is intentionally safe to call
    /// periodically: only one submitted job is polled and only one queued job is
    /// claimed at a time for a local ComfyUI instance.
    pub fn process_queue_once(&self) -> Result<(), String> {
        if self.jobs.is_none() || !self.endpoint_available() {
            return Ok(());
        }
        let active = {
            let connection = self.jobs()?;
            let connection = connection
                .lock()
                .map_err(|_| "ComfyUI queue lock poisoned".to_owned())?;
            connection
                .query_row(
                    "SELECT id FROM comfy_jobs WHERE status IN ('submitted','running') \
                     ORDER BY id LIMIT 1",
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .optional()
                .map_err(|error| error.to_string())?
        };
        if let Some(id) = active {
            if let Err(error) = self.poll_job(id) {
                let _ = self.set_job_error(id, &error);
            }
            return Ok(());
        }
        let queued = {
            let connection = self.jobs()?;
            let connection = connection
                .lock()
                .map_err(|_| "ComfyUI queue lock poisoned".to_owned())?;
            let now = now_ms();
            connection
                .query_row(
                    "SELECT id FROM comfy_jobs WHERE status='queued' AND next_attempt_at_unix_ms<=?1 \
                     ORDER BY id LIMIT 1",
                    params![now],
                    |row| row.get::<_, i64>(0),
                )
                .optional()
                .map_err(|error| error.to_string())?
        };
        if let Some(id) = queued {
            self.submit_queued_job(id)?;
        }
        Ok(())
    }

    fn submit_queued_job(&self, id: i64) -> Result<(), String> {
        let workflow_json: String = {
            let connection = self.jobs()?;
            let connection = connection
                .lock()
                .map_err(|_| "ComfyUI queue lock poisoned".to_owned())?;
            let now = now_ms();
            connection
                .execute(
                    "UPDATE comfy_jobs SET status='submitted',attempts=attempts+1, \
                     started_at_unix_ms=COALESCE(started_at_unix_ms,?),error=NULL, \
                     updated_at_unix_ms=? WHERE id=? AND status='queued'",
                    params![now, now, id],
                )
                .map_err(|error| error.to_string())?;
            connection
                .query_row(
                    "SELECT workflow_json FROM comfy_jobs WHERE id=?1",
                    params![id],
                    |row| row.get(0),
                )
                .map_err(|error| error.to_string())?
        };
        let workflow: Value =
            serde_json::from_str(&workflow_json).map_err(|error| error.to_string())?;
        match self.submit(workflow) {
            Ok(response) => {
                let prompt_id = response
                    .get("prompt_id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "ComfyUI response has no prompt_id".to_owned())?;
                let connection = self.jobs()?;
                let connection = connection
                    .lock()
                    .map_err(|_| "ComfyUI queue lock poisoned".to_owned())?;
                connection
                    .execute(
                        "UPDATE comfy_jobs SET prompt_id=?,status='submitted',error=NULL, \
                         updated_at_unix_ms=? WHERE id=?",
                        params![prompt_id, now_ms(), id],
                    )
                    .map_err(|error| error.to_string())?;
                Ok(())
            }
            Err(error) => {
                let attempts = self.get_job(id).map(|job| job.attempts).unwrap_or(99);
                let connection = self.jobs()?;
                let connection = connection
                    .lock()
                    .map_err(|_| "ComfyUI queue lock poisoned".to_owned())?;
                let now = now_ms();
                // Холодный запуск ComfyUI занимает десятки секунд. Пока сервер
                // ещё не принимает соединения, оставляем задание в очереди,
                // чтобы следующий шаг фонового обработчика повторил отправку.
                // Ошибки уже принятого workflow по-прежнему ограничены тремя
                // попытками.
                let connection_failure = error.contains("ComfyUI connection failed");
                let max_attempts = if connection_failure { 45 } else { 3 };
                let next_attempt = if connection_failure {
                    now
                } else {
                    now + 2_000 * attempts
                };
                if attempts < max_attempts {
                    connection
                        .execute(
                            "UPDATE comfy_jobs SET status='queued',error=?,next_attempt_at_unix_ms=?, \
                             updated_at_unix_ms=? WHERE id=?",
                            params![error, next_attempt, now, id],
                        )
                        .map_err(|db| db.to_string())?;
                } else {
                    connection
                        .execute(
                            "UPDATE comfy_jobs SET status='failed',error=?,finished_at_unix_ms=?, \
                             updated_at_unix_ms=? WHERE id=?",
                            params![error, now, now, id],
                        )
                        .map_err(|db| db.to_string())?;
                }
                Ok(())
            }
        }
    }

    fn poll_job(&self, id: i64) -> Result<(), String> {
        let job = self.get_job(id)?;
        let Some(prompt_id) = job.prompt_id.as_deref() else {
            return self.requeue_lost_job(id, "У задания нет идентификатора ComfyUI");
        };
        let history = self.history(prompt_id)?;
        if let Some(entry) = history.get(prompt_id).filter(|value| value.is_object()) {
            let completed = entry
                .pointer("/status/completed")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let error = history_error(entry);
            if completed {
                let (outputs, collection_error) = match self.collect_outputs(prompt_id) {
                    Ok(value) => (
                        Some(serde_json::to_value(value).map_err(|e| e.to_string())?),
                        None,
                    ),
                    Err(error) => (None, Some(error)),
                };
                let connection = self.jobs()?;
                let connection = connection
                    .lock()
                    .map_err(|_| "ComfyUI queue lock poisoned".to_owned())?;
                let now = now_ms();
                connection
                    .execute(
                        "UPDATE comfy_jobs SET status='completed',outputs_json=?,error=?, \
                         missing_checks=0,finished_at_unix_ms=?,updated_at_unix_ms=? WHERE id=?",
                        params![
                            outputs.map(|value| value.to_string()),
                            collection_error,
                            now,
                            now,
                            id
                        ],
                    )
                    .map_err(|error| error.to_string())?;
                return Ok(());
            }
            if let Some(error) = error {
                return self.finish_failed_job(id, &error);
            }
            let connection = self.jobs()?;
            let connection = connection
                .lock()
                .map_err(|_| "ComfyUI queue lock poisoned".to_owned())?;
            connection
                .execute(
                    "UPDATE comfy_jobs SET status='running',missing_checks=0,error=NULL, \
                     updated_at_unix_ms=? WHERE id=?",
                    params![now_ms(), id],
                )
                .map_err(|error| error.to_string())?;
            return Ok(());
        }
        let snapshot = self.queue()?;
        if contains_prompt(&snapshot, prompt_id) {
            let connection = self.jobs()?;
            let connection = connection
                .lock()
                .map_err(|_| "ComfyUI queue lock poisoned".to_owned())?;
            connection
                .execute(
                    "UPDATE comfy_jobs SET missing_checks=0,error=NULL,updated_at_unix_ms=? WHERE id=?",
                    params![now_ms(), id],
                )
                .map_err(|error| error.to_string())?;
            return Ok(());
        }
        let misses = job_missing_checks(self, id)? + 1;
        if misses >= 3 {
            self.finish_failed_job(
                id,
                "ComfyUI перезапускался во время генерации, и задание больше не найдено. Его можно повторить из истории.",
            )
        } else {
            let connection = self.jobs()?;
            let connection = connection
                .lock()
                .map_err(|_| "ComfyUI queue lock poisoned".to_owned())?;
            connection
                .execute(
                    "UPDATE comfy_jobs SET missing_checks=?,error=?,updated_at_unix_ms=? WHERE id=?",
                    params![
                        misses,
                        "Проверяем восстановление задания в очереди ComfyUI…",
                        now_ms(),
                        id
                    ],
                )
                .map_err(|error| error.to_string())?;
            Ok(())
        }
    }

    pub fn collect_job(&self, id: i64) -> Result<ComfyJobView, String> {
        let job = self.get_job(id)?;
        let prompt_id = job
            .prompt_id
            .as_deref()
            .ok_or_else(|| "У задания ещё нет результата ComfyUI.".to_owned())?;
        let outputs = self.collect_outputs(prompt_id)?;
        let connection = self.jobs()?;
        let connection = connection
            .lock()
            .map_err(|_| "ComfyUI queue lock poisoned".to_owned())?;
        connection
            .execute(
                "UPDATE comfy_jobs SET outputs_json=?,error=NULL,updated_at_unix_ms=? WHERE id=?",
                params![json!(outputs).to_string(), now_ms(), id],
            )
            .map_err(|error| error.to_string())?;
        drop(connection);
        self.get_job(id)
    }

    fn jobs(&self) -> Result<&Mutex<Connection>, String> {
        self.jobs
            .as_ref()
            .ok_or_else(|| "ComfyUI output storage is not configured for queue history".to_owned())
    }

    fn endpoint_available(&self) -> bool {
        self.endpoint
            .read()
            .map(|value| value.is_some())
            .unwrap_or(false)
    }

    fn set_job_error(&self, id: i64, error: &str) -> Result<(), String> {
        let connection = self.jobs()?;
        let connection = connection
            .lock()
            .map_err(|_| "ComfyUI queue lock poisoned".to_owned())?;
        connection
            .execute(
                "UPDATE comfy_jobs SET error=?,updated_at_unix_ms=? WHERE id=? AND status IN ('submitted','running')",
                params![error, now_ms(), id],
            )
            .map_err(|error| error.to_string())?;
        Ok(())
    }

    fn requeue_lost_job(&self, id: i64, error: &str) -> Result<(), String> {
        let connection = self.jobs()?;
        let connection = connection
            .lock()
            .map_err(|_| "ComfyUI queue lock poisoned".to_owned())?;
        connection
            .execute(
                "UPDATE comfy_jobs SET status='failed',error=?,finished_at_unix_ms=?, \
                 updated_at_unix_ms=? WHERE id=?",
                params![error, now_ms(), now_ms(), id],
            )
            .map_err(|value| value.to_string())?;
        Ok(())
    }

    fn finish_failed_job(&self, id: i64, error: &str) -> Result<(), String> {
        let connection = self.jobs()?;
        let connection = connection
            .lock()
            .map_err(|_| "ComfyUI queue lock poisoned".to_owned())?;
        let now = now_ms();
        connection
            .execute(
                "UPDATE comfy_jobs SET status='failed',error=?,finished_at_unix_ms=?, \
                 updated_at_unix_ms=? WHERE id=?",
                params![error, now, now, id],
            )
            .map_err(|error| error.to_string())?;
        Ok(())
    }

    pub fn system_stats(&self) -> Result<Value, String> {
        let url = self.url("system_stats")?;
        let response = self
            .client
            .get(url)
            .send()
            .map_err(|error| format!("ComfyUI connection failed: {error}"))?;
        parse_comfy_json(response, "system_stats")
    }

    pub fn queue(&self) -> Result<Value, String> {
        let url = self.url("queue")?;
        let response = self
            .client
            .get(url)
            .send()
            .map_err(|error| format!("ComfyUI connection failed: {error}"))?;
        parse_comfy_json(response, "queue")
    }

    pub fn submit(&self, workflow: Value) -> Result<Value, String> {
        if !workflow.is_object() {
            return Err("ComfyUI workflow must be a JSON object".to_owned());
        }
        let url = self.url("prompt")?;
        let response = self
            .client
            .post(url)
            .json(&json!({"prompt":workflow,"client_id":"uaw-core"}))
            .send()
            .map_err(|error| format!("ComfyUI connection failed: {error}"))?;
        let value = parse_comfy_json(response, "prompt")?;
        if value.get("prompt_id").and_then(Value::as_str).is_none() {
            return Err("ComfyUI response has no prompt_id".to_owned());
        }
        Ok(value)
    }

    pub fn history(&self, prompt_id: &str) -> Result<Value, String> {
        if prompt_id.is_empty()
            || !prompt_id
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || character == '-')
        {
            return Err("invalid ComfyUI prompt id".to_owned());
        }
        let url = self.url(&format!("history/{prompt_id}"))?;
        let response = self
            .client
            .get(url)
            .send()
            .map_err(|error| format!("ComfyUI connection failed: {error}"))?;
        parse_comfy_json(response, "history")
    }

    pub fn interrupt(&self) -> Result<Value, String> {
        let url = self.url("interrupt")?;
        let response = self
            .client
            .post(url)
            .send()
            .map_err(|error| format!("ComfyUI connection failed: {error}"))?
            .error_for_status()
            .map_err(|error| format!("ComfyUI returned an error: {error}"))?;
        Ok(json!({"interrupted":true,"status":response.status().as_u16()}))
    }

    /// Downloads completed image outputs into the UAW storage root. The ComfyUI
    /// process is not allowed to choose an arbitrary local destination path.
    pub fn collect_outputs(&self, prompt_id: &str) -> Result<ComfyOutputCollection, String> {
        validate_prompt_id(prompt_id)?;
        self.url(&format!("history/{prompt_id}"))?;
        let storage = self.storage.as_ref().ok_or_else(|| {
            "ComfyUI output storage is not configured for this service instance".to_owned()
        })?;
        let history = self.history(prompt_id)?;
        let entry = history
            .get(prompt_id)
            .filter(|value| value.is_object())
            .ok_or_else(|| "ComfyUI history is not ready for this prompt".to_owned())?;
        let outputs = entry
            .get("outputs")
            .and_then(Value::as_object)
            .ok_or_else(|| "ComfyUI history has no outputs object".to_owned())?;

        let mut warnings = Vec::new();
        let mut files = Vec::new();
        let mut seen = BTreeSet::new();
        let mut total_bytes = 0u64;
        let mut candidates = 0usize;
        for (node_id, node_output) in outputs {
            let Some(node_entries) = node_output.as_object() else {
                continue;
            };
            // Native ComfyUI image nodes use `images`, while video previews
            // have appeared under both `images` and `gifs` across versions.
            // Accept filename-bearing entries from each known output list.
            for entries in ["images", "videos", "gifs"]
                .iter()
                .filter_map(|key| node_entries.get(*key).and_then(Value::as_array))
            {
                for entry in entries {
                    candidates += 1;
                    if candidates > MAX_COMFY_OUTPUTS {
                        warnings.push(format!(
                            "output limit reached: only the first {MAX_COMFY_OUTPUTS} files were considered"
                        ));
                        break;
                    }
                    let filename = entry.get("filename").and_then(Value::as_str).unwrap_or("");
                    let subfolder = entry.get("subfolder").and_then(Value::as_str).unwrap_or("");
                    let kind = entry
                        .get("type")
                        .and_then(Value::as_str)
                        .unwrap_or("output");
                    if kind != "output" {
                        continue;
                    }
                    let label = format!("node {node_id}/{filename}");
                    if !safe_node_id(node_id) {
                        warnings.push(format!("{label}: unsafe ComfyUI node id"));
                        continue;
                    }
                    let output_relative =
                        match safe_output_relative(prompt_id, node_id, subfolder, filename) {
                            Ok(path) => path,
                            Err(error) => {
                                warnings.push(format!("{label}: {error}"));
                                continue;
                            }
                        };
                    if let Err(error) = storage.resolve_for_write(&output_relative) {
                        warnings.push(format!("{label}: unsafe destination: {error}"));
                        continue;
                    }
                    if !seen.insert(output_relative.clone()) {
                        warnings.push(format!("{label}: duplicate output path was skipped"));
                        continue;
                    }
                    match self.download_output(
                        storage,
                        &output_relative,
                        filename,
                        subfolder,
                        kind,
                        MAX_COMFY_TOTAL_BYTES.saturating_sub(total_bytes),
                    ) {
                        Ok((bytes, content_type)) => {
                            total_bytes += bytes;
                            files.push(ComfyOutputFile {
                                relative_path: slash_path(&output_relative),
                                node_id: node_id.clone(),
                                content_type,
                                bytes,
                            });
                        }
                        Err(error) => warnings.push(format!("{label}: {error}")),
                    }
                }
            }
        }
        if files.is_empty() {
            return Err(if warnings.is_empty() {
                "ComfyUI history contains no completed output files".to_owned()
            } else {
                format!("no ComfyUI outputs were saved: {}", warnings.join("; "))
            });
        }
        Ok(ComfyOutputCollection {
            prompt_id: prompt_id.to_owned(),
            files,
            warnings,
        })
    }

    fn download_output(
        &self,
        storage: &StorageRoot,
        destination: &Path,
        filename: &str,
        subfolder: &str,
        kind: &str,
        remaining_total: u64,
    ) -> Result<(u64, String), String> {
        let mut url = self.url("view")?;
        url.query_pairs_mut()
            .append_pair("filename", filename)
            .append_pair("subfolder", subfolder)
            .append_pair("type", kind);
        let mut response = self
            .client
            .get(url)
            .send()
            .map_err(|error| format!("download failed: {error}"))?;
        if !response.status().is_success() {
            return Err(format!("download returned HTTP {}", response.status()));
        }
        let content_type = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let media = classify_output(filename, &content_type)?;
        let limit = media.limit.min(remaining_total);
        if limit == 0 {
            return Err("total output download limit reached".to_owned());
        }
        if response
            .content_length()
            .is_some_and(|length| length > limit)
        {
            return Err("ComfyUI output exceeds the download size limit".to_owned());
        }
        let mut bytes = Vec::new();
        (&mut response)
            .take(limit + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| format!("download read failed: {error}"))?;
        if bytes.len() as u64 > limit {
            return Err("ComfyUI output exceeds the download size limit".to_owned());
        }
        if !valid_output_signature(media, &bytes) {
            return Err(format!(
                "ComfyUI output does not match its {} file signature",
                media.label
            ));
        }
        let mut file = storage
            .open_write_file(destination, false)
            .map_err(|error| format!("cannot create output file: {error}"))?;
        file.write_all(&bytes)
            .and_then(|_| file.flush())
            .map_err(|error| format!("cannot save output file: {error}"))?;
        Ok((
            bytes.len() as u64,
            if content_type.is_empty() || content_type == "application/octet-stream" {
                media.content_type.to_owned()
            } else {
                content_type
            },
        ))
    }

    /// Persists adapter-owned result metadata after the worker has collected
    /// all output files.
    pub fn update_job_outputs(&self, id: i64, outputs: Value) -> Result<ComfyJobView, String> {
        let connection = self.jobs()?;
        let connection = connection
            .lock()
            .map_err(|_| "ComfyUI queue lock poisoned".to_owned())?;
        connection
            .execute(
                "UPDATE comfy_jobs SET outputs_json=?,updated_at_unix_ms=? WHERE id=?",
                params![outputs.to_string(), now_ms(), id],
            )
            .map_err(|error| error.to_string())?;
        drop(connection);
        self.get_job(id)
    }

    fn url(&self, suffix: &str) -> Result<Url, String> {
        let endpoint = self
            .endpoint
            .read()
            .map_err(|_| "ComfyUI endpoint lock poisoned".to_owned())?
            .clone()
            .ok_or_else(|| {
                "ComfyUI не настроен. Задайте COMFYUI_URL с loopback-адресом.".to_owned()
            })?;
        let mut base = endpoint.as_str().trim_end_matches('/').to_owned();
        base.push('/');
        base.push_str(suffix);
        Url::parse(&base).map_err(|error| error.to_string())
    }
}

#[derive(Clone, Copy)]
struct OutputMedia {
    content_type: &'static str,
    label: &'static str,
    limit: u64,
}

fn classify_output(filename: &str, content_type: &str) -> Result<OutputMedia, String> {
    let extension = Path::new(filename)
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let media = match extension.as_str() {
        "png" => OutputMedia {
            content_type: "image/png",
            label: "PNG image",
            limit: MAX_COMFY_IMAGE_BYTES,
        },
        "jpg" | "jpeg" => OutputMedia {
            content_type: "image/jpeg",
            label: "JPEG image",
            limit: MAX_COMFY_IMAGE_BYTES,
        },
        "webp" => OutputMedia {
            content_type: "image/webp",
            label: "WebP image",
            limit: MAX_COMFY_IMAGE_BYTES,
        },
        "webm" => OutputMedia {
            content_type: "video/webm",
            label: "WebM video",
            limit: MAX_COMFY_VIDEO_BYTES,
        },
        "mp4" => OutputMedia {
            content_type: "video/mp4",
            label: "MP4 video",
            limit: MAX_COMFY_VIDEO_BYTES,
        },
        "mov" => OutputMedia {
            content_type: "video/quicktime",
            label: "QuickTime video",
            limit: MAX_COMFY_VIDEO_BYTES,
        },
        _ => return Err("ComfyUI output has an unsupported file extension".to_owned()),
    };
    if !content_type.is_empty()
        && content_type != "application/octet-stream"
        && content_type != media.content_type
    {
        return Err(format!(
            "ComfyUI output content type {content_type} does not match {}",
            media.label
        ));
    }
    Ok(media)
}

fn valid_output_signature(media: OutputMedia, bytes: &[u8]) -> bool {
    match media.content_type {
        "image/png" => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
        "image/jpeg" => bytes.starts_with(&[0xff, 0xd8, 0xff]),
        "image/webp" => bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP",
        "video/webm" => bytes.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]),
        "video/mp4" | "video/quicktime" => {
            bytes.len() >= 12 && matches!(&bytes[4..8], b"ftyp" | b"moov" | b"mdat" | b"wide")
        }
        _ => false,
    }
}

fn environment_endpoint() -> Result<Option<Url>, String> {
    std::env::var("COMFYUI_URL")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .map(|value| validate_endpoint(&value))
        .transpose()
}

fn parse_comfy_json(
    mut response: reqwest::blocking::Response,
    operation: &str,
) -> Result<Value, String> {
    if !response.status().is_success() {
        return Err(format!(
            "ComfyUI {operation} returned HTTP {}",
            response.status()
        ));
    }
    let mut bytes = Vec::new();
    (&mut response)
        .take(MAX_COMFY_JSON_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("ComfyUI response read failed: {error}"))?;
    if bytes.len() as u64 > MAX_COMFY_JSON_BYTES {
        return Err("ComfyUI response exceeds 4 MiB".to_owned());
    }
    serde_json::from_slice(&bytes).map_err(|error| format!("invalid ComfyUI response: {error}"))
}

fn history_error(entry: &Value) -> Option<String> {
    if entry
        .pointer("/status/messages")
        .and_then(Value::as_array)
        .is_some_and(|messages| {
            messages.iter().any(|message| {
                message
                    .get(0)
                    .and_then(Value::as_str)
                    .is_some_and(|kind| kind == "execution_error")
            })
        })
    {
        let detail = entry
            .pointer("/status/messages")
            .and_then(Value::as_array)
            .and_then(|messages| {
                messages.iter().find_map(|message| {
                    message
                        .get(1)
                        .and_then(|value| value.get("exception_message"))
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
            });
        return Some(detail.unwrap_or_else(|| "ComfyUI сообщил об ошибке выполнения".to_owned()));
    }
    (entry.get("status_str").and_then(Value::as_str) == Some("error"))
        .then(|| "ComfyUI сообщил об ошибке выполнения".to_owned())
}

fn contains_prompt(value: &Value, prompt_id: &str) -> bool {
    match value {
        Value::String(value) => value == prompt_id,
        Value::Array(items) => items.iter().any(|item| contains_prompt(item, prompt_id)),
        Value::Object(items) => items.values().any(|item| contains_prompt(item, prompt_id)),
        _ => false,
    }
}

fn job_missing_checks(service: &ComfyService, id: i64) -> Result<i64, String> {
    let connection = service.jobs()?;
    let connection = connection
        .lock()
        .map_err(|_| "ComfyUI queue lock poisoned".to_owned())?;
    connection
        .query_row(
            "SELECT missing_checks FROM comfy_jobs WHERE id=?1",
            params![id],
            |row| row.get(0),
        )
        .map_err(|error| error.to_string())
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

fn validate_prompt_id(prompt_id: &str) -> Result<(), String> {
    if prompt_id.is_empty()
        || prompt_id.len() > 128
        || !prompt_id
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '-')
    {
        return Err("invalid ComfyUI prompt id".to_owned());
    }
    Ok(())
}

fn safe_node_id(node_id: &str) -> bool {
    !node_id.is_empty()
        && node_id.len() <= 64
        && node_id
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '_' | '-'))
}

fn safe_output_relative(
    prompt_id: &str,
    node_id: &str,
    subfolder: &str,
    filename: &str,
) -> Result<PathBuf, String> {
    if filename.is_empty() || filename.len() > 255 {
        return Err("invalid output filename".to_owned());
    }
    let mut filename_components = Path::new(filename).components();
    if !matches!(filename_components.next(), Some(Component::Normal(_)))
        || filename_components.next().is_some()
    {
        return Err("output filename must be a single path component".to_owned());
    }
    let subfolder = Path::new(subfolder);
    if subfolder.is_absolute() {
        return Err("output subfolder must be relative".to_owned());
    }
    let relative = Path::new("media")
        .join("comfy")
        .join(prompt_id)
        .join(node_id)
        .join(subfolder)
        .join(filename);
    if relative
        .components()
        .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err("unsafe output path".to_owned());
    }
    Ok(relative)
}

fn slash_path(path: &Path) -> String {
    path.components()
        .filter_map(|component| match component {
            Component::Normal(value) => Some(value.to_string_lossy()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

pub fn validate_endpoint(value: &str) -> Result<Url, String> {
    let url = Url::parse(value.trim()).map_err(|error| format!("invalid ComfyUI URL: {error}"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("ComfyUI URL must use HTTP or HTTPS".to_owned());
    }
    if !matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "::1")) {
        return Err("ComfyUI URL must use a loopback host".to_owned());
    }
    if url.username() != "" || url.password().is_some() {
        return Err("credentials are not allowed in ComfyUI URL".to_owned());
    }
    Ok(url)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;
    #[test]
    fn comfy_adapter_is_loopback_only_and_fails_cleanly_without_endpoint() {
        assert!(validate_endpoint("http://127.0.0.1:8188").is_ok());
        assert!(validate_endpoint("http://192.168.1.20:8188").is_err());
        assert!(validate_endpoint("file:///C:/secret").is_err());
        let service = ComfyService::new(None).unwrap();
        assert!(service
            .submit(json!({"1":{}}))
            .unwrap_err()
            .contains("не настроен"));
    }

    #[test]
    fn completed_images_are_saved_inside_storage_and_bad_paths_are_reported() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::thread;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let history = json!({
                "prompt-1": {
                    "outputs": {
                        "1": {"images": [{"filename": "result.png", "subfolder": "nested", "type": "output"}]},
                        "2": {"images": [{"filename": "../escape.png", "subfolder": "", "type": "output"}]}
                    }
                }
            })
            .to_string();
            for expected in ["/history/prompt-1", "/view?"] {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = Vec::new();
                let mut buffer = [0u8; 4096];
                while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                    let read = stream.read(&mut buffer).unwrap();
                    if read == 0 {
                        break;
                    }
                    request.extend_from_slice(&buffer[..read]);
                }
                let text = String::from_utf8_lossy(&request);
                let request_line = text.lines().next().unwrap();
                assert!(request_line.contains(expected), "{request_line}");
                let (content_type, body): (&str, &[u8]) = if expected == "/view?" {
                    ("image/png", b"\x89PNG\r\n\x1a\n")
                } else {
                    ("application/json", history.as_bytes())
                };
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                )
                .unwrap();
                stream.write_all(body).unwrap();
                stream.flush().unwrap();
            }
        });

        let directory = tempdir().unwrap();
        let root = directory.path().join("data");
        let service = ComfyService::with_storage(
            Some(validate_endpoint(&format!("http://{address}")).unwrap()),
            &root,
        )
        .unwrap();
        let collected = service.collect_outputs("prompt-1").unwrap();
        server.join().unwrap();

        assert_eq!(collected.files.len(), 1);
        assert_eq!(collected.files[0].content_type, "image/png");
        assert_eq!(
            collected.files[0].relative_path,
            "media/comfy/prompt-1/1/nested/result.png"
        );
        assert_eq!(
            std::fs::read(root.join("media/comfy/prompt-1/1/nested/result.png")).unwrap(),
            b"\x89PNG\r\n\x1a\n"
        );
        assert_eq!(collected.warnings.len(), 1);
        assert!(collected.warnings[0].contains("output filename"));
        assert!(!root.join("media/comfy/prompt-1/escape.png").exists());
    }

    #[test]
    fn queued_workflows_persist_advance_and_finish_once() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::thread;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            for index in 0..4 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = Vec::new();
                let mut buffer = [0u8; 4096];
                while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                    let read = stream.read(&mut buffer).unwrap();
                    if read == 0 {
                        break;
                    }
                    request.extend_from_slice(&buffer[..read]);
                }
                let line = String::from_utf8_lossy(&request)
                    .lines()
                    .next()
                    .unwrap()
                    .to_owned();
                if index == 3 {
                    assert!(line.starts_with("GET /view?"));
                    write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: 8\r\nConnection: close\r\n\r\n"
                    )
                    .unwrap();
                    stream.write_all(b"\x89PNG\r\n\x1a\n").unwrap();
                    continue;
                }
                let body = if index == 0 {
                    assert!(line.starts_with("POST /prompt "));
                    json!({"prompt_id":"prompt-queue-1"}).to_string()
                } else {
                    assert!(line.starts_with("GET /history/prompt-queue-1 "));
                    json!({
                        "prompt-queue-1": {
                            "outputs": {"1": {"images": [{"filename": "result.png", "subfolder": "", "type": "output"}]}},
                            "status": {"completed": true, "status_str": "success"}
                        }
                    })
                    .to_string()
                };
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                )
                .unwrap();
            }
        });

        let directory = tempdir().unwrap();
        let root = directory.path().join("data");
        let endpoint = validate_endpoint(&format!("http://{address}")).unwrap();
        let service = ComfyService::with_storage(Some(endpoint), &root).unwrap();
        let queued = service
            .enqueue_job(
                Some("Тестовая генерация"),
                json!({"1": {"class_type": "SaveImage"}}),
            )
            .unwrap();
        assert_eq!(queued.status, "queued");
        service.process_queue_once().unwrap();
        let submitted = service.get_job(queued.id).unwrap();
        assert_eq!(submitted.status, "submitted");
        assert_eq!(submitted.prompt_id.as_deref(), Some("prompt-queue-1"));
        service.process_queue_once().unwrap();
        let completed = service.get_job(queued.id).unwrap();
        assert_eq!(completed.status, "completed");
        assert!(completed.outputs.is_some(), "{:?}", completed.error);
        server.join().unwrap();

        let restarted = ComfyService::with_storage(None, &root).unwrap();
        assert_eq!(restarted.list_jobs(10).unwrap().len(), 1);
        let repeated = restarted.retry_job(queued.id).unwrap();
        assert_eq!(repeated.status, "queued");
        assert_eq!(
            restarted.cancel_job(repeated.id).unwrap().status,
            "cancelled"
        );
    }

    #[test]
    fn typed_video_jobs_persist_and_retry_with_the_same_provenance() {
        let directory = tempdir().unwrap();
        let root = directory.path().join("data");
        let service = ComfyService::with_storage(None, &root).unwrap();
        let image = service
            .enqueue_job(Some("still"), json!({"1": {"class_type": "SaveImage"}}))
            .unwrap();
        let video = service
            .enqueue_video_job(
                Some("clip"),
                json!({"47": {"class_type": "SaveWEBM"}}),
                json!({"seed": 42, "frames": 25}),
                json!({"workflow_sha256": "abc", "workflow": {"47": {}}}),
            )
            .unwrap();
        assert_eq!(image.kind, "image");
        assert_eq!(video.kind, "video");
        assert_eq!(video.parameters.as_ref().unwrap()["seed"], 42);
        assert_eq!(
            service.list_jobs_for_kind(Some("video"), 10).unwrap().len(),
            1
        );
        let repeated = service.retry_job(video.id).unwrap();
        assert_eq!(repeated.kind, "video");
        assert_eq!(repeated.parameters, video.parameters);
        assert_eq!(repeated.provenance, video.provenance);
        assert_ne!(repeated.id, video.id);
    }

    #[test]
    fn queued_job_waits_for_comfyui_to_start_accepting_requests() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::thread;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            for index in 0..7 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = [0u8; 2048];
                let _ = stream.read(&mut request);
                if index < 5 {
                    // Соединение закрыто без HTTP-ответа: так выглядит сервер,
                    // который уже занял порт, но ещё не принимает задания.
                    continue;
                }
                let body = if index == 5 {
                    json!({"prompt_id":"prompt-after-startup"}).to_string()
                } else {
                    json!({
                        "prompt-after-startup": {
                            "outputs": {},
                            "status": {"completed": true, "status_str": "success"}
                        }
                    })
                    .to_string()
                };
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                )
                .unwrap();
            }
        });

        let directory = tempdir().unwrap();
        let root = directory.path().join("data");
        let endpoint = validate_endpoint(&format!("http://{address}")).unwrap();
        let service = ComfyService::with_storage(Some(endpoint), &root).unwrap();
        let queued = service
            .enqueue_job(
                Some("после запуска"),
                json!({"1": {"class_type": "SaveImage"}}),
            )
            .unwrap();
        for _ in 0..5 {
            service.process_queue_once().unwrap();
            let waiting = service.get_job(queued.id).unwrap();
            assert_eq!(waiting.status, "queued", "{:?}", waiting.error);
            assert!(waiting.error.unwrap().contains("ComfyUI connection failed"));
        }
        service.process_queue_once().unwrap();
        let submitted = service.get_job(queued.id).unwrap();
        assert_eq!(submitted.status, "submitted", "{:?}", submitted.error);
        assert_eq!(submitted.prompt_id.as_deref(), Some("prompt-after-startup"));
        service.process_queue_once().unwrap();
        let completed = service.get_job(queued.id).unwrap();
        assert_eq!(completed.status, "completed", "{:?}", completed.error);
        server.join().unwrap();
    }

    #[test]
    fn completed_animated_preview_is_saved_as_a_video() {
        use std::net::TcpListener;
        use std::thread;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let history = json!({
                "prompt-video": {
                    "outputs": {
                        "47": {"images": [{"filename": "UAW_video_00001_.webm", "subfolder": "UAW", "type": "output", "animated": [true]}]}
                    }
                }
            })
            .to_string();
            for expected in ["/history/prompt-video", "/view?"] {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = Vec::new();
                let mut buffer = [0u8; 4096];
                while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                    let read = stream.read(&mut buffer).unwrap();
                    if read == 0 {
                        break;
                    }
                    request.extend_from_slice(&buffer[..read]);
                }
                let text = String::from_utf8_lossy(&request);
                assert!(text.lines().next().unwrap().contains(expected));
                let (content_type, body): (&str, &[u8]) = if expected == "/view?" {
                    ("video/webm", b"\x1a\x45\xdf\xa3video")
                } else {
                    ("application/json", history.as_bytes())
                };
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).unwrap();
                stream.write_all(body).unwrap();
            }
        });
        let directory = tempdir().unwrap();
        let service = ComfyService::with_storage(
            Some(validate_endpoint(&format!("http://{address}")).unwrap()),
            directory.path(),
        )
        .unwrap();
        let collected = service.collect_outputs("prompt-video").unwrap();
        server.join().unwrap();
        assert_eq!(collected.files.len(), 1);
        assert_eq!(collected.files[0].content_type, "video/webm");
        assert_eq!(
            collected.files[0].relative_path,
            "media/comfy/prompt-video/47/UAW/UAW_video_00001_.webm"
        );
        assert!(directory
            .path()
            .join(&collected.files[0].relative_path)
            .is_file());
    }
}
