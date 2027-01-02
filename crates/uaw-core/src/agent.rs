use crate::p1::{ChatMode, CreateConversationInput, P1Service, SendMessageInput};
use crate::security::StorageRoot;
use crate::tools::{InvokeToolInput, ToolGateway};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Serialize)]
pub struct AgentTaskView {
    pub id: i64,
    pub goal: String,
    pub status: String,
    pub plan: Value,
    pub result: Option<Value>,
    pub error: Option<String>,
    pub mode: String,
    pub provider_id: Option<i64>,
    pub recovery_count: i64,
    pub recovery_pending: bool,
    pub checkpoints: Vec<Value>,
    pub created_at_unix_ms: i64,
    pub updated_at_unix_ms: i64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CreateAgentTaskInput {
    pub goal: String,
    pub mode: ChatMode,
    pub provider_id: Option<i64>,
}

pub struct AgentService {
    connection: Mutex<Connection>,
    gateway: Arc<ToolGateway>,
    p1: Arc<P1Service>,
    cancellations: Mutex<HashMap<i64, ActiveTask>>,
}

#[derive(Clone)]
struct ActiveTask {
    token: Arc<AtomicBool>,
    conversation_id: Option<i64>,
}

type AgentTaskRow = (
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    String,
    Option<i64>,
    i64,
    bool,
    i64,
    i64,
);

impl AgentService {
    pub fn open(
        storage_root: &Path,
        gateway: Arc<ToolGateway>,
        p1: Arc<P1Service>,
    ) -> Result<Self, String> {
        let root = StorageRoot::create(storage_root).map_err(|error| error.to_string())?;
        let database = root
            .resolve_for_write(Path::new("metadata/uaw.db"))
            .map_err(|error| error.to_string())?;
        let connection = Connection::open(database).map_err(|error| error.to_string())?;
        connection
            .busy_timeout(Duration::from_secs(5))
            .map_err(|error| error.to_string())?;
        connection
            .execute_batch("PRAGMA foreign_keys=ON; PRAGMA journal_mode=WAL;")
            .map_err(|error| error.to_string())?;
        let service = Self {
            connection: Mutex::new(connection),
            gateway,
            p1,
            cancellations: Mutex::new(HashMap::new()),
        };
        {
            let connection = service
                .connection
                .lock()
                .map_err(|_| "agent lock poisoned".to_owned())?;
            let now = now_ms();
            // Planning requests are recoverable because the original goal, mode and
            // provider are part of the durable task row.  We deliberately keep
            // planning/side-effect work out of open(): startup must remain responsive
            // even when a local or cloud provider is temporarily unavailable.
            connection
                .execute(
                    "UPDATE agent_tasks SET status='failed',error=?,recovery_count=recovery_count+1, \
                     recovery_pending=1,last_attempt_at_unix_ms=?,updated_at_unix_ms=? \
                     WHERE status='planning'",
                    params![
                        "Приложение было закрыто во время планирования. План восстановится автоматически.",
                        now,
                        now
                    ],
                )
                .map_err(|error| error.to_string())?;
            connection
                .execute(
                    "UPDATE agent_tasks SET status='planned',error=?,recovery_count=recovery_count+1, \
                     recovery_pending=1,last_attempt_at_unix_ms=?,updated_at_unix_ms=? \
                     WHERE status IN ('planned','running')",
                    params![
                        "Задача была прервана перезапуском и продолжит выполнение с последней завершённой операции.",
                        now,
                        now
                    ],
                )
                .map_err(|error| error.to_string())?;
            // Approval objects live only in memory in ToolGateway.  Re-running the
            // interrupted step asks for confirmation again instead of pretending
            // that a stale approval can still authorize a side effect.
            connection
                .execute(
                    "UPDATE agent_tasks SET status='planned',error=?,recovery_count=recovery_count+1, \
                     recovery_pending=1,last_attempt_at_unix_ms=?,updated_at_unix_ms=? \
                     WHERE status='awaiting_confirmation'",
                    params![
                        "Подтверждение после перезапуска запросится заново. Подтверждённые ранее действия не повторяются.",
                        now,
                        now
                    ],
                )
                .map_err(|error| error.to_string())?;
        }
        Ok(service)
    }

    /// Resumes interrupted work on a named background thread.  A single worker
    /// keeps recovery deterministic and prevents many failed tasks from opening
    /// competing provider requests at once.
    pub fn recover_in_background(self: &Arc<Self>) {
        let ids = {
            let Ok(connection) = self.connection.lock() else {
                return;
            };
            let Ok(mut statement) = connection
                .prepare("SELECT id FROM agent_tasks WHERE recovery_pending=1 ORDER BY id")
            else {
                return;
            };
            statement
                .query_map([], |row| row.get::<_, i64>(0))
                .ok()
                .map(|rows| rows.filter_map(Result::ok).collect::<Vec<_>>())
                .unwrap_or_default()
        };
        if ids.is_empty() {
            return;
        }
        let service = Arc::clone(self);
        let _ = std::thread::Builder::new()
            .name("uaw-task-recovery".to_owned())
            .spawn(move || {
                std::thread::sleep(Duration::from_millis(800));
                for id in ids {
                    let _ = service.recover_task(id);
                }
            });
    }

    fn recover_task(self: &Arc<Self>, id: i64) -> Result<(), String> {
        let claimed = {
            let connection = self
                .connection
                .lock()
                .map_err(|_| "agent lock poisoned".to_owned())?;
            connection
                .execute(
                    "UPDATE agent_tasks SET recovery_pending=0 WHERE id=?1 AND recovery_pending=1",
                    params![id],
                )
                .map_err(|error| error.to_string())?
        };
        if claimed == 0 {
            return Ok(());
        }
        let task = self.get(id)?;
        if matches!(task.status.as_str(), "completed" | "cancelled") {
            return Ok(());
        }
        let has_steps = task
            .plan
            .get("steps")
            .and_then(Value::as_array)
            .is_some_and(|steps| !steps.is_empty());
        if has_steps {
            let token = self.register_active(id)?;
            let next = match self.next_step(id) {
                Ok(next) => next,
                Err(error) => {
                    self.release_active(id, &token);
                    return Err(error);
                }
            };
            let _ = self.run_claimed(id, next, token);
            Ok(())
        } else {
            let token = self.register_active(id)?;
            self.mark_planning(id)?;
            let input = CreateAgentTaskInput {
                goal: task.goal,
                mode: if task.mode == "cloud" {
                    ChatMode::Cloud
                } else {
                    ChatMode::Local
                },
                provider_id: task.provider_id,
            };
            if let Err(error) = self.plan_and_execute_inner(id, input, &token) {
                let _ = self.update_status(id, "failed", None, Some(&error));
            }
            self.release_active(id, &token);
            Ok(())
        }
    }

    /// Persists a task and returns it immediately. Planning may then proceed in a
    /// background worker and the user can cancel the task while it is waiting.
    pub fn begin(&self, input: CreateAgentTaskInput) -> Result<AgentTaskView, String> {
        let goal = input.goal.trim();
        if goal.is_empty() || goal.len() > 20_000 {
            return Err("task goal must contain 1..20000 bytes".to_owned());
        }
        let provider_id = Some(self.selected_provider_id(&input)?);
        let id = {
            let connection = self
                .connection
                .lock()
                .map_err(|_| "agent lock poisoned".to_owned())?;
            let now = now_ms();
            connection
                .execute(
                    "INSERT INTO agent_tasks(goal,status,plan_json,mode,provider_id,last_attempt_at_unix_ms,created_at_unix_ms,updated_at_unix_ms) VALUES(?1,'planning','{\"steps\":[]}',?2,?3,?4,?4,?4)",
                    params![goal, mode_name(input.mode), provider_id, now],
                )
                .map_err(|error| error.to_string())?;
            connection.last_insert_rowid()
        };
        self.cancellations
            .lock()
            .map_err(|_| "cancel lock poisoned".to_owned())?
            .insert(
                id,
                ActiveTask {
                    token: Arc::new(AtomicBool::new(false)),
                    conversation_id: None,
                },
            );
        self.get(id)
    }

    /// Runs the provider planning request and the resulting tool plan. Errors
    /// are saved on the task as well as returned to the background worker.
    pub fn plan_and_execute(&self, id: i64, input: CreateAgentTaskInput) -> Result<(), String> {
        let token = self
            .cancellations
            .lock()
            .map_err(|_| "cancel lock poisoned".to_owned())?
            .get(&id)
            .map(|active| Arc::clone(&active.token))
            .ok_or_else(|| "task is not registered for planning".to_owned())?;
        let result = self.plan_and_execute_inner(id, input, &token);
        if let Err(error) = result {
            let cancelled = token.load(Ordering::SeqCst);
            if cancelled {
                let _ = self.update_status(id, "cancelled", None, Some("cancelled by user"));
                self.release_active(id, &token);
                return Ok(());
            }
            let _ = self.update_status(id, "failed", None, Some(&error));
            self.release_active(id, &token);
            return Err(error);
        }
        self.release_active(id, &token);
        Ok(())
    }

    pub fn create(&self, input: CreateAgentTaskInput) -> Result<AgentTaskView, String> {
        let task = self.begin(input.clone())?;
        self.plan_and_execute(task.id, input)?;
        self.get(task.id)
    }

    fn plan_and_execute_inner(
        &self,
        id: i64,
        input: CreateAgentTaskInput,
        token: &Arc<AtomicBool>,
    ) -> Result<(), String> {
        let provider_id = self.selected_provider_id(&input)?;
        let goal = input.goal.trim();
        let conversation = self.p1.create_conversation(CreateConversationInput {
            title: Some(format!("План задачи: {}", goal.chars().take(48).collect::<String>())),
            mode: input.mode,
            provider_id: Some(provider_id),
            model: None,
            system_prompt: Some("Ты планировщик UAW. Верни только JSON без Markdown: {\"steps\":[{\"tool\":\"project.list|project.read_text|project.write_text|project.mkdir|project.delete\",\"path\":\"относительный путь\",\"content\":\"текст или пустая строка\"}]}. Не используй инструменты вне списка. Для записи и удаления пользователь подтвердит действие отдельно.".to_owned()),
            temperature: Some(0.0),
            max_tokens: Some(2048),
            context_tokens: None,
        })?;
        let cancel_after_attach = {
            let mut map = self
                .cancellations
                .lock()
                .map_err(|_| "cancel lock poisoned".to_owned())?;
            let active = map
                .get_mut(&id)
                .ok_or_else(|| "task is not registered for planning".to_owned())?;
            active.conversation_id = Some(conversation.id);
            active.token.load(Ordering::SeqCst)
        };
        if cancel_after_attach {
            self.p1.cancel(conversation.id);
            self.update_status(id, "cancelled", None, Some("cancelled by user"))?;
            return Ok(());
        }
        let response = self.p1.send_message_with_cancellation(
            SendMessageInput {
                conversation_id: conversation.id,
                content: goal.to_owned(),
                attachments: vec![],
            },
            |_| Ok(()),
            Arc::clone(token),
        )?;
        if token.load(Ordering::SeqCst) {
            self.update_status(id, "cancelled", None, Some("cancelled by user"))?;
            return Ok(());
        }
        let plan = parse_plan(&response.assistant_message.content)?;
        self.set_plan(id, &plan)?;
        self.run_claimed(id, 0, Arc::clone(token)).map(|_| ())
    }

    pub fn list(&self) -> Result<Vec<AgentTaskView>, String> {
        let ids = {
            let connection = self
                .connection
                .lock()
                .map_err(|_| "agent lock poisoned".to_owned())?;
            let mut statement = connection
                .prepare("SELECT id FROM agent_tasks ORDER BY id DESC LIMIT 100")
                .map_err(|error| error.to_string())?;
            let rows = statement
                .query_map([], |row| row.get::<_, i64>(0))
                .map_err(|error| error.to_string())?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|error| error.to_string())?;
            rows
        };
        ids.into_iter().map(|id| self.get(id)).collect()
    }

    pub fn get(&self, id: i64) -> Result<AgentTaskView, String> {
        let connection = self
            .connection
            .lock()
            .map_err(|_| "agent lock poisoned".to_owned())?;
        let (goal, status, plan_json, result, error, mode, provider_id, recovery_count, recovery_pending, created, updated): AgentTaskRow = connection.query_row("SELECT goal,status,plan_json,result,error,mode,provider_id,recovery_count,recovery_pending,created_at_unix_ms,updated_at_unix_ms FROM agent_tasks WHERE id=?1", params![id], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?,row.get(5)?,row.get(6)?,row.get(7)?,row.get(8)?,row.get(9)?,row.get(10)?))).map_err(|error| error.to_string())?;
        let mut statement = connection
            .prepare("SELECT state_json FROM agent_checkpoints WHERE task_id=?1 ORDER BY id")
            .map_err(|error| error.to_string())?;
        let checkpoints = statement
            .query_map(params![id], |row| row.get::<_, String>(0))
            .map_err(|error| error.to_string())?
            .filter_map(Result::ok)
            .filter_map(|value| serde_json::from_str(&value).ok())
            .collect();
        Ok(AgentTaskView {
            id,
            goal,
            status,
            plan: serde_json::from_str(&plan_json).unwrap_or(Value::Null),
            result: result.and_then(|value| serde_json::from_str(&value).ok()),
            error,
            mode,
            provider_id,
            recovery_count,
            recovery_pending,
            checkpoints,
            created_at_unix_ms: created,
            updated_at_unix_ms: updated,
        })
    }

    pub fn cancel(&self, id: i64) -> Result<(), String> {
        let active = self
            .cancellations
            .lock()
            .map_err(|_| "cancel lock poisoned".to_owned())?
            .get(&id)
            .cloned();
        if let Some(active) = active {
            active.token.store(true, Ordering::SeqCst);
            if let Some(conversation_id) = active.conversation_id {
                self.p1.cancel(conversation_id);
            }
        }
        self.update_status(id, "cancelled", None, Some("cancelled by user"))
    }

    pub fn resume(&self, id: i64) -> Result<AgentTaskView, String> {
        let task = self.get(id)?;
        if !matches!(task.status.as_str(), "failed" | "running" | "planned") {
            return Err("Продолжить можно только остановленную или ожидающую задачу.".to_owned());
        }
        if task
            .plan
            .get("steps")
            .and_then(Value::as_array)
            .is_none_or(Vec::is_empty)
        {
            return Err("У задачи нет сохранённого плана. Повторите планирование.".to_owned());
        }
        let token = self.register_active(id)?;
        let start = self.next_step(id)?;
        self.run_claimed(id, start, token)
    }

    /// Repeats only planning using the original goal/mode/provider. Tool side
    /// effects are never replayed by this operation.
    pub fn retry_planning(self: &Arc<Self>, id: i64) -> Result<AgentTaskView, String> {
        let task = self.get(id)?;
        if task.status != "failed"
            || task
                .plan
                .get("steps")
                .and_then(Value::as_array)
                .is_some_and(|steps| !steps.is_empty())
        {
            return Err(
                "Повторить планирование можно только для задачи без готового плана.".to_owned(),
            );
        }
        let token = self.register_active(id)?;
        if let Err(error) = self.mark_planning(id) {
            self.release_active(id, &token);
            return Err(error);
        }
        let input = CreateAgentTaskInput {
            goal: task.goal,
            mode: if task.mode == "cloud" {
                ChatMode::Cloud
            } else {
                ChatMode::Local
            },
            provider_id: task.provider_id,
        };
        let service = Arc::clone(self);
        let worker_token = Arc::clone(&token);
        let worker = std::thread::Builder::new()
            .name(format!("uaw-task-plan-{id}"))
            .spawn(move || {
                if let Err(error) = service.plan_and_execute_inner(id, input, &worker_token) {
                    let _ = service.update_status(id, "failed", None, Some(&error));
                }
                service.release_active(id, &worker_token);
            });
        if let Err(error) = worker {
            self.release_active(id, &token);
            let message = format!("Не удалось запустить планирование: {error}");
            let _ = self.update_status(id, "failed", None, Some(&message));
            return Err(message);
        }
        self.get(id)
    }

    pub fn confirm(&self, id: i64, approve: bool) -> Result<AgentTaskView, String> {
        let (step_index, approval_id, _input) = self.pending_checkpoint(id)?;
        let outcome = self.gateway.confirm(&approval_id, approve)?;
        self.checkpoint(
            id,
            step_index,
            json!({"step":step_index,"status":outcome.status,"message":outcome.message}),
        )?;
        if outcome.status == "rejected" {
            self.update_status(id, "cancelled", None, Some("operation rejected by user"))?;
            return self.get(id);
        }
        let token = self.register_active(id)?;
        self.run_claimed(id, step_index + 1, token)
    }

    fn register_active(&self, id: i64) -> Result<Arc<AtomicBool>, String> {
        let mut cancellations = self
            .cancellations
            .lock()
            .map_err(|_| "cancel lock poisoned".to_owned())?;
        if cancellations.contains_key(&id) {
            return Err("Задача уже выполняется или ожидает ответа.".to_owned());
        }
        let token = Arc::new(AtomicBool::new(false));
        cancellations.insert(
            id,
            ActiveTask {
                token: Arc::clone(&token),
                conversation_id: None,
            },
        );
        Ok(token)
    }

    fn release_active(&self, id: i64, token: &Arc<AtomicBool>) {
        if let Ok(mut cancellations) = self.cancellations.lock() {
            if cancellations
                .get(&id)
                .is_some_and(|active| Arc::ptr_eq(&active.token, token))
            {
                cancellations.remove(&id);
            }
        }
    }

    fn run_claimed(
        &self,
        id: i64,
        start_index: usize,
        token: Arc<AtomicBool>,
    ) -> Result<AgentTaskView, String> {
        let result = self.run_steps(id, start_index, &token);
        if let Err(error) = &result {
            let _ = self.update_status(id, "failed", None, Some(error));
        }
        self.release_active(id, &token);
        result
    }

    fn run_steps(
        &self,
        id: i64,
        start_index: usize,
        token: &AtomicBool,
    ) -> Result<AgentTaskView, String> {
        let task = self.get(id)?;
        let steps = task
            .plan
            .get("steps")
            .and_then(Value::as_array)
            .ok_or_else(|| "task plan has no steps".to_owned())?;
        if steps.is_empty() {
            self.update_status(id, "completed", Some(json!([])), None)?;
            return self.get(id);
        }
        self.update_status(id, "running", None, None)?;
        let mut results = Vec::new();
        for (index, step) in steps.iter().enumerate().skip(start_index) {
            if token.load(Ordering::SeqCst) {
                self.update_status(id, "cancelled", None, Some("cancelled by user"))?;
                return self.get(id);
            }
            let input = decode_step(step)?;
            match self.invoke_with_retry(id, input.clone()) {
                Ok(outcome) if outcome.status == "completed" => {
                    let value = json!({"step":index,"status":"completed","result":outcome.result});
                    self.checkpoint(id, index, value.clone())?;
                    results.push(value);
                }
                Ok(outcome) if outcome.status == "confirmation_required" => {
                    let approval_id = outcome
                        .approval_id
                        .ok_or_else(|| "confirmation has no approval id".to_owned())?;
                    self.checkpoint(id, index, json!({"step":index,"status":"awaiting_confirmation","approval_id":approval_id,"input":input}))?;
                    self.update_status(id, "awaiting_confirmation", Some(json!(results)), None)?;
                    return self.get(id);
                }
                Ok(outcome) => {
                    self.update_status(id, "failed", Some(json!(results)), Some(&outcome.message))?;
                    return self.get(id);
                }
                Err(error) => {
                    self.update_status(id, "failed", Some(json!(results)), Some(&error))?;
                    return self.get(id);
                }
            }
        }
        self.update_status(id, "completed", Some(json!(results)), None)?;
        self.get(id)
    }

    fn pending_checkpoint(&self, id: i64) -> Result<(usize, String, InvokeToolInput), String> {
        let connection = self
            .connection
            .lock()
            .map_err(|_| "agent lock poisoned".to_owned())?;
        let value: String = connection.query_row("SELECT state_json FROM agent_checkpoints WHERE task_id=?1 AND state_json LIKE '%awaiting_confirmation%' ORDER BY id DESC LIMIT 1", params![id], |row| row.get(0)).optional().map_err(|error| error.to_string())?.ok_or_else(|| "task has no pending confirmation".to_owned())?;
        let state: Value = serde_json::from_str(&value).map_err(|error| error.to_string())?;
        let step = state["step"]
            .as_u64()
            .ok_or_else(|| "invalid checkpoint step".to_owned())? as usize;
        let approval = state["approval_id"]
            .as_str()
            .ok_or_else(|| "checkpoint has no approval".to_owned())?
            .to_owned();
        let input: InvokeToolInput =
            serde_json::from_value(state["input"].clone()).map_err(|error| error.to_string())?;
        Ok((step, approval, input))
    }

    fn invoke_with_retry(
        &self,
        id: i64,
        input: InvokeToolInput,
    ) -> Result<crate::tools::ToolOutcome, String> {
        let attempts = if matches!(input.tool.as_str(), "project.list" | "project.read_text") {
            3
        } else {
            1
        };
        let mut last_error = String::new();
        let mut completed_attempts = 0usize;
        for attempt in 0..attempts {
            completed_attempts = attempt + 1;
            let _ = self.touch_attempt(id);
            match self.gateway.invoke(input.clone()) {
                Ok(outcome) => return Ok(outcome),
                Err(error) => {
                    last_error = error;
                    if attempt + 1 < attempts {
                        std::thread::sleep(Duration::from_millis(200u64 << attempt));
                    }
                }
            }
        }
        Err(format!(
            "Операция не удалась после {completed_attempts} попыток: {last_error}"
        ))
    }

    fn next_step(&self, id: i64) -> Result<usize, String> {
        let connection = self
            .connection
            .lock()
            .map_err(|_| "agent lock poisoned".to_owned())?;
        let mut statement = connection
            .prepare("SELECT state_json FROM agent_checkpoints WHERE task_id=?1 ORDER BY id")
            .map_err(|error| error.to_string())?;
        let states = statement
            .query_map(params![id], |row| row.get::<_, String>(0))
            .map_err(|error| error.to_string())?
            .filter_map(Result::ok)
            .filter_map(|value| serde_json::from_str::<Value>(&value).ok())
            .collect::<Vec<_>>();
        let completed = states
            .iter()
            .filter(|state| state["status"] == "completed")
            .filter_map(|state| state["step"].as_u64())
            .max();
        Ok(completed.map_or(0, |step| step.saturating_add(1) as usize))
    }

    fn checkpoint(&self, task_id: i64, step: usize, state: Value) -> Result<(), String> {
        let connection = self
            .connection
            .lock()
            .map_err(|_| "agent lock poisoned".to_owned())?;
        connection.execute("INSERT INTO agent_checkpoints(task_id,step_index,state_json,created_at_unix_ms) VALUES(?1,?2,?3,?4)", params![task_id, step as i64, state.to_string(), now_ms()]).map_err(|error| error.to_string())?;
        Ok(())
    }

    fn selected_provider_id(&self, input: &CreateAgentTaskInput) -> Result<i64, String> {
        self.p1
            .list_providers()?
            .into_iter()
            .find(|item| {
                item.enabled
                    && item.mode == mode_name(input.mode)
                    && input.provider_id.is_none_or(|id| id == item.id)
            })
            .map(|provider| provider.id)
            .ok_or_else(|| "no enabled provider for the selected mode".to_owned())
    }

    fn set_plan(&self, id: i64, plan: &Value) -> Result<(), String> {
        let connection = self
            .connection
            .lock()
            .map_err(|_| "agent lock poisoned".to_owned())?;
        let changed = connection
            .execute(
                "UPDATE agent_tasks SET status='planned',plan_json=?1,error=NULL,updated_at_unix_ms=?2 WHERE id=?3",
                params![plan.to_string(), now_ms(), id],
            )
            .map_err(|error| error.to_string())?;
        if changed == 0 {
            return Err("task not found while saving plan".to_owned());
        }
        Ok(())
    }

    fn mark_planning(&self, id: i64) -> Result<(), String> {
        let connection = self
            .connection
            .lock()
            .map_err(|_| "agent lock poisoned".to_owned())?;
        let changed = connection
            .execute(
                "UPDATE agent_tasks SET status='planning',error=NULL,recovery_pending=0, \
                 last_attempt_at_unix_ms=?,updated_at_unix_ms=? WHERE id=?",
                params![now_ms(), now_ms(), id],
            )
            .map_err(|error| error.to_string())?;
        if changed == 0 {
            return Err("task not found while preparing planning".to_owned());
        }
        Ok(())
    }

    fn touch_attempt(&self, id: i64) -> Result<(), String> {
        let connection = self
            .connection
            .lock()
            .map_err(|_| "agent lock poisoned".to_owned())?;
        connection
            .execute(
                "UPDATE agent_tasks SET last_attempt_at_unix_ms=?,updated_at_unix_ms=? WHERE id=?",
                params![now_ms(), now_ms(), id],
            )
            .map_err(|error| error.to_string())?;
        Ok(())
    }

    fn update_status(
        &self,
        id: i64,
        status: &str,
        result: Option<Value>,
        error: Option<&str>,
    ) -> Result<(), String> {
        let connection = self
            .connection
            .lock()
            .map_err(|_| "agent lock poisoned".to_owned())?;
        connection.execute("UPDATE agent_tasks SET status=?1,result=COALESCE(?2,result),error=?3,recovery_pending=0,updated_at_unix_ms=?4 WHERE id=?5", params![status,result.map(|value| value.to_string()),error,now_ms(),id]).map_err(|error| error.to_string())?;
        Ok(())
    }
}

fn parse_plan(content: &str) -> Result<Value, String> {
    let value = if let Ok(value) = serde_json::from_str::<Value>(content.trim()) {
        value
    } else {
        let start = content
            .find('{')
            .ok_or_else(|| "planner did not return a JSON object".to_owned())?;
        let end = content
            .rfind('}')
            .ok_or_else(|| "planner JSON is incomplete".to_owned())?;
        serde_json::from_str(&content[start..=end])
            .map_err(|error| format!("invalid planner JSON: {error}"))?
    };
    let steps = value
        .get("steps")
        .and_then(Value::as_array)
        .ok_or_else(|| "planner JSON has no steps array".to_owned())?;
    if steps.len() > 32 {
        return Err("planner returned more than 32 steps".to_owned());
    }
    for step in steps {
        decode_step(step)?;
    }
    Ok(value)
}

fn decode_step(step: &Value) -> Result<InvokeToolInput, String> {
    let tool = step
        .get("tool")
        .and_then(Value::as_str)
        .ok_or_else(|| "plan step has no tool".to_owned())?;
    if !matches!(
        tool,
        "project.list"
            | "project.read_text"
            | "project.write_text"
            | "project.mkdir"
            | "project.delete"
    ) {
        return Err(format!("planner selected forbidden tool: {tool}"));
    }
    Ok(InvokeToolInput {
        tool: tool.to_owned(),
        path: step
            .get("path")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        content: step
            .get("content")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
    })
}

fn mode_name(mode: ChatMode) -> &'static str {
    match mode {
        ChatMode::Local => "local",
        ChatMode::Cloud => "cloud",
    }
}
fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Database;
    use crate::p1::{ProviderKind, SaveProviderInput};
    use tempfile::tempdir;
    #[test]
    fn planner_rejects_non_json_and_forbidden_tools() {
        assert!(parse_plan("not json").is_err());
        assert!(parse_plan(r#"{"steps":[{"tool":"command.execute","path":"x"}]}"#).is_err());
        assert_eq!(
            parse_plan(r#"```json\n{"steps":[{"tool":"project.list","path":""}]}\n```"#).unwrap()
                ["steps"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn interrupted_planning_keeps_retry_context_and_is_not_run_during_open() {
        let directory = tempdir().unwrap();
        let root = directory.path().join("data");
        Database::open(&root.join("metadata/uaw.db")).unwrap();
        let p1 = Arc::new(P1Service::open(&root).unwrap());
        let gateway = Arc::new(ToolGateway::open(&root).unwrap());
        p1.save_provider(SaveProviderInput {
            id: None,
            name: "Local planning provider".to_owned(),
            mode: ChatMode::Local,
            kind: ProviderKind::OpenAiCompatible,
            base_url: "http://127.0.0.1:9".to_owned(),
            default_model: "local-test".to_owned(),
            api_key: None,
            enabled: Some(true),
        })
        .unwrap();
        let service = AgentService::open(&root, Arc::clone(&gateway), Arc::clone(&p1)).unwrap();
        let input = CreateAgentTaskInput {
            goal: "Create a plan".to_owned(),
            mode: ChatMode::Local,
            provider_id: None,
        };

        let task = service.begin(input.clone()).unwrap();
        assert_eq!(task.status, "planning");
        assert_eq!(task.plan["steps"], json!([]));
        service.cancel(task.id).unwrap();
        service.plan_and_execute(task.id, input.clone()).unwrap();
        assert_eq!(service.get(task.id).unwrap().status, "cancelled");
        assert!(service.resume(task.id).is_err());

        let stale = service.begin(input).unwrap();
        drop(service);
        let reopened = AgentService::open(&root, gateway, p1).unwrap();
        let stale = reopened.get(stale.id).unwrap();
        assert_eq!(stale.status, "failed");
        assert_eq!(stale.mode, "local");
        assert!(stale.provider_id.is_some());
        assert!(stale.recovery_pending);
        assert_eq!(stale.recovery_count, 1);
        assert!(stale
            .error
            .as_deref()
            .is_some_and(|error| error.contains("План восстановится")));
        assert!(reopened.resume(stale.id).is_err());
    }

    #[test]
    fn a_task_cannot_be_claimed_by_two_workers_at_once() {
        let directory = tempdir().unwrap();
        let root = directory.path().join("data");
        Database::open(&root.join("metadata/uaw.db")).unwrap();
        let p1 = Arc::new(P1Service::open(&root).unwrap());
        let gateway = Arc::new(ToolGateway::open(&root).unwrap());
        let service = AgentService::open(&root, gateway, p1).unwrap();
        let token = service.register_active(7).unwrap();
        assert!(service.register_active(7).is_err());
        service.release_active(7, &token);
        assert!(service.register_active(7).is_ok());
    }
}
