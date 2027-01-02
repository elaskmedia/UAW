use crate::logging::StructuredLogger;
use crate::runtime::{read_bounded_line, BoundedLine};
use crate::secrets::{protect_secret, unprotect_secret};
use crate::security::StorageRoot;
use reqwest::blocking::{Client, Response};
use reqwest::Url;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const MAX_ATTACHMENT_BYTES: usize = 250_000;
const MAX_ATTACHMENTS: usize = 8;
const MAX_ASSISTANT_BYTES: usize = 8_000_000;
const MAX_PROVIDER_JSON_BYTES: u64 = 2 * 1024 * 1024;
const MAX_PROVIDER_ERROR_BYTES: u64 = 64 * 1024;
const MAX_PROVIDER_LINE_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ChatMode {
    Local,
    Cloud,
}

impl ChatMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Cloud => "cloud",
        }
    }

    fn parse(value: &str) -> Result<Self, String> {
        match value {
            "local" => Ok(Self::Local),
            "cloud" => Ok(Self::Cloud),
            _ => Err("mode must be local or cloud".to_owned()),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    Ollama,
    OpenAiCompatible,
}

impl ProviderKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Ollama => "ollama",
            Self::OpenAiCompatible => "openai_compatible",
        }
    }

    fn parse(value: &str) -> Result<Self, String> {
        match value {
            "ollama" => Ok(Self::Ollama),
            "openai_compatible" => Ok(Self::OpenAiCompatible),
            _ => Err("kind must be ollama or openai_compatible".to_owned()),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ProviderView {
    pub id: i64,
    pub name: String,
    pub mode: String,
    pub kind: String,
    pub base_url: String,
    pub default_model: String,
    pub enabled: bool,
    pub has_api_key: bool,
}

#[derive(Debug, Deserialize)]
pub struct SaveProviderInput {
    pub id: Option<i64>,
    pub name: String,
    pub mode: ChatMode,
    pub kind: ProviderKind,
    pub base_url: String,
    pub default_model: String,
    pub api_key: Option<String>,
    pub enabled: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ConversationView {
    pub id: i64,
    pub title: String,
    pub mode: ChatMode,
    pub provider_id: Option<i64>,
    pub provider_name: Option<String>,
    pub model: String,
    pub system_prompt: String,
    pub temperature: f64,
    pub max_tokens: u32,
    pub context_tokens: Option<u32>,
    pub updated_at_unix_ms: i64,
}

#[derive(Debug, Deserialize)]
pub struct CreateConversationInput {
    pub title: Option<String>,
    pub mode: ChatMode,
    pub provider_id: Option<i64>,
    pub model: Option<String>,
    pub system_prompt: Option<String>,
    pub temperature: Option<f64>,
    pub max_tokens: Option<u32>,
    pub context_tokens: Option<u32>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct MessageView {
    pub id: i64,
    pub conversation_id: i64,
    pub role: String,
    pub content: String,
    pub status: String,
    pub error: Option<String>,
    pub created_at_unix_ms: i64,
}

#[derive(Debug, Deserialize, Clone)]
pub struct AttachmentInput {
    pub name: String,
    pub text: String,
}

#[derive(Debug, Deserialize)]
pub struct SendMessageInput {
    pub conversation_id: i64,
    pub content: String,
    #[serde(default)]
    pub attachments: Vec<AttachmentInput>,
}

#[derive(Debug, Serialize)]
pub struct SendMessageResult {
    pub user_message: MessageView,
    pub assistant_message: MessageView,
}

#[derive(Debug, Deserialize)]
pub struct GenerateTextInput {
    pub prompt: String,
    #[serde(default)]
    pub system_prompt: Option<String>,
    #[serde(default)]
    pub provider_id: Option<i64>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub temperature: Option<f64>,
    #[serde(default)]
    pub max_tokens: Option<u32>,
    #[serde(default)]
    pub context_tokens: Option<u32>,
}

#[derive(Debug, Serialize)]
pub struct GenerateTextResult {
    pub text: String,
    pub provider_id: i64,
    pub provider_name: String,
    pub model: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct GenerationRateSample {
    pub provider: String,
    pub model: String,
    pub mode: ChatMode,
    pub output_tokens: u64,
    pub tokens_per_second: f64,
    pub duration_ms: u64,
    pub completed_at_unix_ms: u64,
}

#[derive(Debug, Default)]
struct GenerationUsage {
    output_tokens: Option<u64>,
    duration_ns: Option<u64>,
}

struct ActiveGeneration {
    cancel: Arc<AtomicBool>,
    mode: Option<ChatMode>,
}

impl GenerationUsage {
    fn measure(&self, elapsed: Duration) -> Option<(u64, f64, u64)> {
        let tokens = self.output_tokens.filter(|value| *value > 0)?;
        let duration_ns = self
            .duration_ns
            .filter(|value| *value > 0)
            .unwrap_or_else(|| u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX));
        if duration_ns == 0 {
            return None;
        }
        let tokens_per_second = (tokens as f64) * 1_000_000_000.0 / (duration_ns as f64);
        if !tokens_per_second.is_finite() {
            return None;
        }
        Some((
            tokens,
            tokens_per_second,
            ((duration_ns as f64) / 1_000_000.0).round().max(1.0) as u64,
        ))
    }
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct GenerationSettings {
    pub temperature: f64,
    pub max_tokens: u32,
}

#[derive(Debug, Clone)]
struct Provider {
    id: i64,
    name: String,
    mode: ChatMode,
    kind: ProviderKind,
    base_url: String,
    default_model: String,
    api_key_cipher: Option<Vec<u8>>,
    enabled: bool,
}

#[derive(Debug, Clone)]
struct Conversation {
    id: i64,
    mode: ChatMode,
    provider_id: Option<i64>,
    model: String,
    system_prompt: String,
    temperature: f64,
    max_tokens: u32,
    context_tokens: Option<u32>,
}

#[derive(Debug, Serialize)]
struct ApiMessage {
    role: String,
    content: String,
}

pub struct P1Service {
    connection: Mutex<Connection>,
    cancellations: Mutex<HashMap<i64, ActiveGeneration>>,
    last_generation: Mutex<Option<GenerationRateSample>>,
    logger: Option<StructuredLogger>,
}

impl P1Service {
    pub fn open(storage_root: &Path) -> Result<Self, String> {
        Self::open_internal(storage_root, None)
    }

    pub fn open_with_logger(storage_root: &Path, logger: StructuredLogger) -> Result<Self, String> {
        Self::open_internal(storage_root, Some(logger))
    }

    fn open_internal(
        storage_root: &Path,
        logger: Option<StructuredLogger>,
    ) -> Result<Self, String> {
        let root =
            StorageRoot::create(storage_root).map_err(|e| format!("open P1 storage root: {e}"))?;
        root.create_dir_all(Path::new("metadata"))
            .map_err(|e| format!("create P1 metadata directory: {e}"))?;
        let path = root
            .resolve_for_write(Path::new("metadata/uaw.db"))
            .map_err(|e| format!("unsafe P1 database path: {e}"))?;
        let connection = Connection::open(path).map_err(|e| format!("open P1 database: {e}"))?;
        connection
            .busy_timeout(Duration::from_secs(5))
            .map_err(|e| e.to_string())?;
        connection
            .execute_batch("PRAGMA foreign_keys = ON; PRAGMA journal_mode = WAL;")
            .map_err(|e| e.to_string())?;
        Ok(Self {
            connection: Mutex::new(connection),
            cancellations: Mutex::new(HashMap::new()),
            last_generation: Mutex::new(None),
            logger,
        })
    }

    pub fn list_providers(&self) -> Result<Vec<ProviderView>, String> {
        let connection = self
            .connection
            .lock()
            .map_err(|_| "database lock poisoned".to_owned())?;
        let mut statement = connection
            .prepare(
                "SELECT id, name, mode, kind, base_url, default_model, enabled,
                        api_key_cipher IS NOT NULL
                 FROM providers ORDER BY mode, name COLLATE NOCASE",
            )
            .map_err(|e| e.to_string())?;
        let rows = statement
            .query_map([], |row| {
                Ok(ProviderView {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    mode: row.get(2)?,
                    kind: row.get(3)?,
                    base_url: row.get(4)?,
                    default_model: row.get(5)?,
                    enabled: row.get::<_, i64>(6)? != 0,
                    has_api_key: row.get::<_, i64>(7)? != 0,
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    pub fn save_provider(&self, input: SaveProviderInput) -> Result<ProviderView, String> {
        let name = input.name.trim();
        let base_url = input.base_url.trim().trim_end_matches('/');
        let default_model = input.default_model.trim();
        if name.is_empty() || name.len() > 100 {
            return Err("provider name must contain 1–100 characters".to_owned());
        }
        if default_model.is_empty() || default_model.len() > 200 {
            return Err("default model must contain 1–200 characters".to_owned());
        }
        validate_endpoint(input.mode, base_url)?;
        let cipher = match input
            .api_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(secret) => Some(protect_secret(secret.as_bytes())?),
            None => None,
        };
        if let (Some(logger), Some(secret)) = (
            self.logger.as_ref(),
            input
                .api_key
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty()),
        ) {
            logger.register_secret(secret);
        }
        let now = now_ms();
        let enabled = input.enabled.unwrap_or(true);
        let connection = self
            .connection
            .lock()
            .map_err(|_| "database lock poisoned".to_owned())?;
        if let Some(id) = input.id {
            let changed = if cipher.is_some() {
                connection.execute(
                    "UPDATE providers SET name=?1, mode=?2, kind=?3, base_url=?4,
                     default_model=?5, api_key_cipher=?6, enabled=?7, updated_at_unix_ms=?8 WHERE id=?9",
                    params![name,input.mode.as_str(),input.kind.as_str(),base_url,default_model,cipher,enabled as i64,now,id],
                )
            } else {
                connection.execute(
                    "UPDATE providers SET name=?1, mode=?2, kind=?3, base_url=?4,
                     default_model=?5, enabled=?6, updated_at_unix_ms=?7 WHERE id=?8",
                    params![name,input.mode.as_str(),input.kind.as_str(),base_url,default_model,enabled as i64,now,id],
                )
            }
            .map_err(|e| e.to_string())?;
            if changed == 0 {
                return Err("provider not found".to_owned());
            }
            drop(connection);
            return self.get_provider_view(id);
        }
        connection
            .execute(
                "INSERT INTO providers(name, mode, kind, base_url, default_model, api_key_cipher,
                 enabled, created_at_unix_ms, updated_at_unix_ms) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?8)",
                params![name,input.mode.as_str(),input.kind.as_str(),base_url,default_model,cipher,enabled as i64,now],
            )
            .map_err(|e| e.to_string())?;
        let id = connection.last_insert_rowid();
        drop(connection);
        self.get_provider_view(id)
    }

    fn get_provider_view(&self, id: i64) -> Result<ProviderView, String> {
        let connection = self
            .connection
            .lock()
            .map_err(|_| "database lock poisoned".to_owned())?;
        connection
            .query_row(
                "SELECT id,name,mode,kind,base_url,default_model,enabled,api_key_cipher IS NOT NULL FROM providers WHERE id=?1",
                params![id],
                |row| Ok(ProviderView {
                    id: row.get(0)?, name: row.get(1)?, mode: row.get(2)?, kind: row.get(3)?,
                    base_url: row.get(4)?, default_model: row.get(5)?,
                    enabled: row.get::<_, i64>(6)? != 0, has_api_key: row.get::<_, i64>(7)? != 0,
                }),
            )
            .map_err(|e| e.to_string())
    }

    pub fn delete_provider(&self, id: i64) -> Result<(), String> {
        let connection = self
            .connection
            .lock()
            .map_err(|_| "database lock poisoned".to_owned())?;
        connection
            .execute("DELETE FROM providers WHERE id=?1", params![id])
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn list_conversations(&self) -> Result<Vec<ConversationView>, String> {
        let connection = self
            .connection
            .lock()
            .map_err(|_| "database lock poisoned".to_owned())?;
        let mut statement = connection
            .prepare(
                "SELECT c.id,c.title,c.mode,c.provider_id,p.name,c.model,c.system_prompt,
                        c.temperature,c.max_tokens,c.context_tokens,c.updated_at_unix_ms
                 FROM conversations c LEFT JOIN providers p ON p.id=c.provider_id
                 ORDER BY c.updated_at_unix_ms DESC, c.id DESC",
            )
            .map_err(|e| e.to_string())?;
        let rows = statement
            .query_map([], |row| {
                Ok(ConversationView {
                    id: row.get(0)?,
                    title: row.get(1)?,
                    mode: ChatMode::parse(&row.get::<_, String>(2)?).unwrap_or(ChatMode::Local),
                    provider_id: row.get(3)?,
                    provider_name: row.get(4)?,
                    model: row.get(5)?,
                    system_prompt: row.get(6)?,
                    temperature: row.get(7)?,
                    max_tokens: row.get(8)?,
                    context_tokens: row.get(9)?,
                    updated_at_unix_ms: row.get(10)?,
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    pub fn create_conversation(
        &self,
        input: CreateConversationInput,
    ) -> Result<ConversationView, String> {
        let provider = self.resolve_provider(input.mode, input.provider_id)?;
        let model = input
            .model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&provider.default_model)
            .to_owned();
        if model.len() > 200 {
            return Err("model name is too long".to_owned());
        }
        let title = input
            .title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Новый диалог");
        let temperature = input.temperature.unwrap_or(0.7);
        let max_tokens = input.max_tokens.unwrap_or(2048);
        validate_generation(temperature, max_tokens)?;
        let context_tokens = validate_context(input.mode, input.context_tokens)?;
        let system_prompt = input.system_prompt.unwrap_or_default();
        if system_prompt.len() > 20_000 {
            return Err("system prompt is too large".to_owned());
        }
        let now = now_ms();
        let connection = self
            .connection
            .lock()
            .map_err(|_| "database lock poisoned".to_owned())?;
        connection.execute(
            "INSERT INTO conversations(title,mode,provider_id,model,system_prompt,temperature,max_tokens,context_tokens,created_at_unix_ms,updated_at_unix_ms)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?9)",
            params![title,input.mode.as_str(),provider.id,model,system_prompt,temperature,max_tokens as i64,context_tokens,now],
        ).map_err(|e| e.to_string())?;
        let id = connection.last_insert_rowid();
        drop(connection);
        self.get_conversation(id)
    }

    fn get_conversation(&self, id: i64) -> Result<ConversationView, String> {
        let connection = self
            .connection
            .lock()
            .map_err(|_| "database lock poisoned".to_owned())?;
        connection
            .query_row(
                "SELECT c.id,c.title,c.mode,c.provider_id,p.name,c.model,c.system_prompt,
                    c.temperature,c.max_tokens,c.context_tokens,c.updated_at_unix_ms
             FROM conversations c LEFT JOIN providers p ON p.id=c.provider_id WHERE c.id=?1",
                params![id],
                |row| {
                    Ok(ConversationView {
                        id: row.get(0)?,
                        title: row.get(1)?,
                        mode: ChatMode::parse(&row.get::<_, String>(2)?).unwrap_or(ChatMode::Local),
                        provider_id: row.get(3)?,
                        provider_name: row.get(4)?,
                        model: row.get(5)?,
                        system_prompt: row.get(6)?,
                        temperature: row.get(7)?,
                        max_tokens: row.get(8)?,
                        context_tokens: row.get(9)?,
                        updated_at_unix_ms: row.get(10)?,
                    })
                },
            )
            .map_err(|e| e.to_string())
    }

    pub fn update_conversation(
        &self,
        input: CreateConversationInput,
        conversation_id: i64,
    ) -> Result<ConversationView, String> {
        let provider = self.resolve_provider(input.mode, input.provider_id)?;
        let model = input
            .model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&provider.default_model)
            .to_owned();
        let title = input
            .title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Новый диалог");
        let temperature = input.temperature.unwrap_or(0.7);
        let max_tokens = input.max_tokens.unwrap_or(2048);
        validate_generation(temperature, max_tokens)?;
        let context_tokens = validate_context(input.mode, input.context_tokens)?;
        let system_prompt = input.system_prompt.unwrap_or_default();
        if system_prompt.len() > 20_000 {
            return Err("system prompt is too large".to_owned());
        }
        let connection = self
            .connection
            .lock()
            .map_err(|_| "database lock poisoned".to_owned())?;
        let changed = connection.execute(
            "UPDATE conversations SET title=?1,mode=?2,provider_id=?3,model=?4,system_prompt=?5,
             temperature=?6,max_tokens=?7,context_tokens=?8,updated_at_unix_ms=?9 WHERE id=?10",
            params![title,input.mode.as_str(),provider.id,model,system_prompt,temperature,max_tokens as i64,context_tokens,now_ms(),conversation_id],
        ).map_err(|e| e.to_string())?;
        if changed == 0 {
            return Err("conversation not found".to_owned());
        }
        drop(connection);
        self.get_conversation(conversation_id)
    }

    pub fn delete_conversation(&self, id: i64) -> Result<(), String> {
        let connection = self
            .connection
            .lock()
            .map_err(|_| "database lock poisoned".to_owned())?;
        connection
            .execute("DELETE FROM conversations WHERE id=?1", params![id])
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn messages(&self, conversation_id: i64) -> Result<Vec<MessageView>, String> {
        let connection = self
            .connection
            .lock()
            .map_err(|_| "database lock poisoned".to_owned())?;
        let mut statement = connection
            .prepare(
                "SELECT id,conversation_id,role,content,status,error,created_at_unix_ms
             FROM messages WHERE conversation_id=?1 ORDER BY id",
            )
            .map_err(|e| e.to_string())?;
        let rows = statement
            .query_map(params![conversation_id], |row| {
                Ok(MessageView {
                    id: row.get(0)?,
                    conversation_id: row.get(1)?,
                    role: row.get(2)?,
                    content: row.get(3)?,
                    status: row.get(4)?,
                    error: row.get(5)?,
                    created_at_unix_ms: row.get(6)?,
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    pub fn generation_settings(&self) -> Result<GenerationSettings, String> {
        let connection = self
            .connection
            .lock()
            .map_err(|_| "database lock poisoned".to_owned())?;
        connection
            .query_row(
                "SELECT temperature,max_tokens FROM generation_settings WHERE id=1",
                [],
                |row| {
                    Ok(GenerationSettings {
                        temperature: row.get(0)?,
                        max_tokens: row.get(1)?,
                    })
                },
            )
            .map_err(|e| e.to_string())
    }

    pub fn save_generation_settings(
        &self,
        settings: GenerationSettings,
    ) -> Result<GenerationSettings, String> {
        validate_generation(settings.temperature, settings.max_tokens)?;
        let connection = self
            .connection
            .lock()
            .map_err(|_| "database lock poisoned".to_owned())?;
        connection.execute("UPDATE generation_settings SET temperature=?1,max_tokens=?2,updated_at_unix_ms=?3 WHERE id=1",
            params![settings.temperature,settings.max_tokens as i64,now_ms()]).map_err(|e| e.to_string())?;
        drop(connection);
        self.generation_settings()
    }

    pub fn cancel(&self, conversation_id: i64) -> bool {
        if let Ok(map) = self.cancellations.lock() {
            if let Some(active) = map.get(&conversation_id) {
                active.cancel.store(true, Ordering::SeqCst);
                return true;
            }
        }
        false
    }

    /// Number of local generations reserving a cancellation slot right now.
    pub fn active_local_generations(&self) -> usize {
        self.cancellations
            .lock()
            .map(|map| {
                map.values()
                    .filter(|active| active.mode == Some(ChatMode::Local))
                    .count()
            })
            .unwrap_or(0)
    }

    /// Last completed local generation for the server monitor.
    pub fn last_generation_rate(&self) -> Option<GenerationRateSample> {
        self.last_generation
            .lock()
            .ok()
            .and_then(|sample| sample.clone())
    }

    pub fn reserve_cancellation(&self, conversation_id: i64) -> Result<Arc<AtomicBool>, String> {
        let mut cancellations = self
            .cancellations
            .lock()
            .map_err(|_| "cancel lock poisoned".to_owned())?;
        if cancellations.contains_key(&conversation_id) {
            return Err("generation is already active for this conversation".to_owned());
        }
        let cancel = Arc::new(AtomicBool::new(false));
        cancellations.insert(
            conversation_id,
            ActiveGeneration {
                cancel: Arc::clone(&cancel),
                mode: None,
            },
        );
        Ok(cancel)
    }

    pub fn release_cancellation(&self, conversation_id: i64, cancel: &Arc<AtomicBool>) -> bool {
        let Ok(mut cancellations) = self.cancellations.lock() else {
            return false;
        };
        let matches = cancellations
            .get(&conversation_id)
            .is_some_and(|registered| Arc::ptr_eq(&registered.cancel, cancel));
        if matches {
            cancellations.remove(&conversation_id);
        }
        matches
    }

    pub fn available_models(&self, provider_id: i64) -> Result<Vec<String>, String> {
        let provider = self.load_provider(provider_id)?;
        let key = provider_key(&provider)?;
        let client = http_client(provider.mode)?;
        let response = match provider.kind {
            ProviderKind::Ollama => client.get(format!("{}/api/tags", provider.base_url)).send(),
            ProviderKind::OpenAiCompatible => {
                let request = client.get(format!("{}/models", provider.base_url));
                if let Some(key) = key {
                    request.bearer_auth(key).send()
                } else {
                    request.send()
                }
            }
        }
        .map_err(|e| format!("provider request failed: {e}"))?;
        let value = parse_provider_response(response)?;
        let mut models = Vec::new();
        match provider.kind {
            ProviderKind::Ollama => {
                if let Some(items) = value.get("models").and_then(Value::as_array) {
                    for item in items {
                        if let Some(name) = item.get("name").and_then(Value::as_str) {
                            models.push(name.to_owned());
                        }
                    }
                }
            }
            ProviderKind::OpenAiCompatible => {
                if let Some(items) = value.get("data").and_then(Value::as_array) {
                    for item in items {
                        if let Some(id) = item.get("id").and_then(Value::as_str) {
                            models.push(id.to_owned());
                        }
                    }
                }
            }
        }
        Ok(models)
    }

    pub fn test_provider(&self, provider_id: i64) -> Result<String, String> {
        let models = self.available_models(provider_id)?;
        Ok(if models.is_empty() {
            "Соединение установлено; список моделей пуст".to_owned()
        } else {
            format!("Соединение установлено; доступно моделей: {}", models.len())
        })
    }

    pub fn send_message<F>(
        &self,
        input: SendMessageInput,
        on_delta: F,
    ) -> Result<SendMessageResult, String>
    where
        F: FnMut(&str) -> Result<(), String>,
    {
        let conversation_id = input.conversation_id;
        let cancel = self.reserve_cancellation(conversation_id)?;
        let result = self.send_message_with_cancellation(input, on_delta, Arc::clone(&cancel));
        self.release_cancellation(conversation_id, &cancel);
        result
    }

    pub fn send_message_with_cancellation<F>(
        &self,
        input: SendMessageInput,
        mut on_delta: F,
        cancel: Arc<AtomicBool>,
    ) -> Result<SendMessageResult, String>
    where
        F: FnMut(&str) -> Result<(), String>,
    {
        if input.content.trim().is_empty() && input.attachments.is_empty() {
            return Err("message is empty".to_owned());
        }
        if input.content.len() > 1_000_000 {
            return Err("message is too large".to_owned());
        }
        if input.attachments.len() > MAX_ATTACHMENTS {
            return Err("too many attachments".to_owned());
        }
        let mut attachment_bytes = 0usize;
        for attachment in &input.attachments {
            if attachment.name.trim().is_empty() || attachment.name.len() > 255 {
                return Err("invalid attachment name".to_owned());
            }
            attachment_bytes = attachment_bytes.saturating_add(attachment.text.len());
        }
        if attachment_bytes > MAX_ATTACHMENT_BYTES {
            return Err("attachments exceed 250000 bytes".to_owned());
        }

        let conversation = self.load_conversation(input.conversation_id)?;
        let provider_id = conversation
            .provider_id
            .ok_or_else(|| "conversation has no provider".to_owned())?;
        let provider = self.load_provider(provider_id)?;
        if !provider.enabled {
            return Err("selected provider is disabled".to_owned());
        }
        if conversation.mode != provider.mode {
            return Err(
                "mode mismatch: conversation and provider must use the same mode".to_owned(),
            );
        }
        validate_endpoint(provider.mode, &provider.base_url)?;

        let mut content = input.content.trim().to_owned();
        for attachment in &input.attachments {
            content.push_str("\n\n[Вложение: ");
            content.push_str(&attachment.name);
            content.push_str("]\n");
            content.push_str(&attachment.text);
        }
        let user_message =
            self.insert_message(conversation.id, "user", &content, "complete", None)?;

        let history = self.messages(conversation.id)?;
        let mut api_messages = Vec::new();
        if !conversation.system_prompt.trim().is_empty() {
            api_messages.push(ApiMessage {
                role: "system".to_owned(),
                content: conversation.system_prompt.clone(),
            });
        }
        if conversation.mode == ChatMode::Local {
            api_messages.extend(trim_history(
                history,
                &conversation.system_prompt,
                conversation.context_tokens.unwrap_or(8192),
                conversation.max_tokens,
            )?);
        } else {
            for message in history {
                if message.role == "user"
                    || (message.role == "assistant" && !message.content.is_empty())
                {
                    api_messages.push(ApiMessage {
                        role: message.role,
                        content: message.content,
                    });
                }
            }
        }

        {
            let mut cancellations = self
                .cancellations
                .lock()
                .map_err(|_| "cancel lock poisoned".to_owned())?;
            if let Some(existing) = cancellations.get_mut(&conversation.id) {
                if !Arc::ptr_eq(&existing.cancel, &cancel) {
                    return Err("generation is already active for this conversation".to_owned());
                }
                existing.mode = Some(conversation.mode);
            } else {
                cancellations.insert(
                    conversation.id,
                    ActiveGeneration {
                        cancel: Arc::clone(&cancel),
                        mode: Some(conversation.mode),
                    },
                );
            }
        }

        let key = provider_key(&provider)?;
        let client = http_client(conversation.mode)?;
        let mut assistant_text = String::new();
        let mut usage = GenerationUsage::default();
        let started = Instant::now();
        let stream_result = match provider.kind {
            ProviderKind::Ollama => self.stream_ollama(
                &client,
                &provider,
                &conversation,
                &api_messages,
                key,
                &cancel,
                &mut on_delta,
                &mut assistant_text,
                &mut usage,
            ),
            ProviderKind::OpenAiCompatible => self.stream_openai(
                &client,
                &provider,
                &conversation,
                &api_messages,
                key,
                &cancel,
                &mut on_delta,
                &mut assistant_text,
                &mut usage,
            ),
        };

        self.release_cancellation(conversation.id, &cancel);
        if stream_result.is_ok() && conversation.mode == ChatMode::Local {
            if let Some((output_tokens, tokens_per_second, duration_ms)) =
                usage.measure(started.elapsed())
            {
                if let Ok(mut slot) = self.last_generation.lock() {
                    *slot = Some(GenerationRateSample {
                        provider: provider.name.clone(),
                        model: conversation.model.clone(),
                        mode: conversation.mode,
                        output_tokens,
                        tokens_per_second,
                        duration_ms,
                        completed_at_unix_ms: now_ms().max(0) as u64,
                    });
                }
            }
        }
        let assistant_message = match stream_result {
            Ok(()) => self.insert_message(
                conversation.id,
                "assistant",
                &assistant_text,
                "complete",
                None,
            )?,
            Err(error) if cancel.load(Ordering::SeqCst) => self.insert_message(
                conversation.id,
                "assistant",
                &assistant_text,
                "cancelled",
                Some(&error),
            )?,
            Err(error) => {
                let _ = self.insert_message(
                    conversation.id,
                    "assistant",
                    &assistant_text,
                    "error",
                    Some(&error),
                );
                return Err(error);
            }
        };
        Ok(SendMessageResult {
            user_message,
            assistant_message,
        })
    }

    /// Generates auxiliary text, such as song lyrics, without creating a chat
    /// conversation or persisting the prompt and response.
    pub fn generate_text(&self, input: GenerateTextInput) -> Result<GenerateTextResult, String> {
        let prompt = input.prompt.trim();
        if prompt.is_empty() {
            return Err("prompt is empty".to_owned());
        }
        if prompt.len() > 1_000_000 {
            return Err("prompt is too large".to_owned());
        }
        let system_prompt = input.system_prompt.unwrap_or_default().trim().to_owned();
        if system_prompt.len() > 20_000 {
            return Err("system prompt is too large".to_owned());
        }
        let provider = if let Some(id) = input.provider_id {
            let provider = self.load_provider(id)?;
            if !provider.enabled {
                return Err("selected provider is disabled".to_owned());
            }
            provider
        } else {
            let connection = self
                .connection
                .lock()
                .map_err(|_| "database lock poisoned".to_owned())?;
            let id: Option<i64> = connection
                .query_row(
                    "SELECT id FROM providers WHERE enabled=1 ORDER BY CASE WHEN mode='local' THEN 0 ELSE 1 END, id LIMIT 1",
                    [],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|e| e.to_string())?;
            drop(connection);
            let id = id.ok_or_else(|| "no enabled provider configured".to_owned())?;
            self.load_provider(id)?
        };
        validate_endpoint(provider.mode, &provider.base_url)?;
        let model = input
            .model
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or(&provider.default_model)
            .to_owned();
        if model.is_empty() {
            return Err("provider has no default model".to_owned());
        }
        let temperature = input.temperature.unwrap_or(0.7);
        let max_tokens = input.max_tokens.unwrap_or(2048);
        validate_generation(temperature, max_tokens)?;

        let conversation = Conversation {
            id: 0,
            mode: provider.mode,
            provider_id: Some(provider.id),
            model: model.clone(),
            system_prompt: system_prompt.clone(),
            temperature,
            max_tokens,
            context_tokens: validate_context(provider.mode, input.context_tokens)?,
        };
        let mut api_messages = Vec::new();
        if !system_prompt.is_empty() {
            api_messages.push(ApiMessage {
                role: "system".to_owned(),
                content: system_prompt,
            });
        }
        api_messages.push(ApiMessage {
            role: "user".to_owned(),
            content: prompt.to_owned(),
        });

        let key = provider_key(&provider)?;
        let client = http_client(provider.mode)?;
        let cancel = AtomicBool::new(false);
        let mut on_delta = |_: &str| Ok(());
        let mut output = String::new();
        let mut usage = GenerationUsage::default();
        match provider.kind {
            ProviderKind::Ollama => self.stream_ollama(
                &client,
                &provider,
                &conversation,
                &api_messages,
                key,
                &cancel,
                &mut on_delta,
                &mut output,
                &mut usage,
            ),
            ProviderKind::OpenAiCompatible => self.stream_openai(
                &client,
                &provider,
                &conversation,
                &api_messages,
                key,
                &cancel,
                &mut on_delta,
                &mut output,
                &mut usage,
            ),
        }?;
        let text = output.trim().to_owned();
        if text.is_empty() {
            return Err("provider returned an empty response".to_owned());
        }
        Ok(GenerateTextResult {
            text,
            provider_id: provider.id,
            provider_name: provider.name,
            model,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn stream_openai<F>(
        &self,
        client: &Client,
        provider: &Provider,
        conversation: &Conversation,
        messages: &[ApiMessage],
        key: Option<String>,
        cancel: &AtomicBool,
        on_delta: &mut F,
        output: &mut String,
        usage: &mut GenerationUsage,
    ) -> Result<(), String>
    where
        F: FnMut(&str) -> Result<(), String>,
    {
        if cancel.load(Ordering::SeqCst) {
            return Err("generation cancelled".to_owned());
        }
        let body = json!({"model":conversation.model,"messages":messages,"stream":true,
            "temperature":conversation.temperature,"max_tokens":conversation.max_tokens});
        let mut request = client
            .post(format!("{}/chat/completions", provider.base_url))
            .json(&body);
        if let Some(key) = key {
            request = request.bearer_auth(key);
        }
        let response = request
            .send()
            .map_err(|e| format!("provider connection failed: {e}"))?;
        if !response.status().is_success() {
            return Err(provider_http_error(response));
        }
        let mut reader = BufReader::new(response);
        while let Some(line) = read_provider_line(&mut reader)? {
            if cancel.load(Ordering::SeqCst) {
                return Err("generation cancelled".to_owned());
            }
            let Some(data) = line.trim().strip_prefix("data:") else {
                continue;
            };
            let data = data.trim();
            if data.is_empty() {
                continue;
            }
            if data == "[DONE]" {
                break;
            }
            let value: Value = serde_json::from_str(data)
                .map_err(|_| "provider returned malformed stream data".to_owned())?;
            if let Some(error) = value.get("error") {
                return Err(format!(
                    "provider error: {}",
                    truncate(&error.to_string(), 500)
                ));
            }
            let delta = value
                .pointer("/choices/0/delta/content")
                .or_else(|| value.pointer("/choices/0/message/content"))
                .and_then(Value::as_str)
                .unwrap_or("");
            append_delta(output, delta, on_delta)?;
            if let Some(tokens) = value
                .pointer("/usage/completion_tokens")
                .and_then(Value::as_u64)
            {
                usage.output_tokens = Some(tokens);
            }
        }
        if output.is_empty() {
            return Err("provider returned an empty response".to_owned());
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn stream_ollama<F>(
        &self,
        client: &Client,
        provider: &Provider,
        conversation: &Conversation,
        messages: &[ApiMessage],
        _key: Option<String>,
        cancel: &AtomicBool,
        on_delta: &mut F,
        output: &mut String,
        usage: &mut GenerationUsage,
    ) -> Result<(), String>
    where
        F: FnMut(&str) -> Result<(), String>,
    {
        if cancel.load(Ordering::SeqCst) {
            return Err("generation cancelled".to_owned());
        }
        let body = json!({"model":conversation.model,"messages":messages,"stream":true,
            "options":{"temperature":conversation.temperature,"num_predict":conversation.max_tokens,"num_ctx":conversation.context_tokens.unwrap_or(8192)}});
        let response = client
            .post(format!("{}/api/chat", provider.base_url))
            .json(&body)
            .send()
            .map_err(|e| format!("provider connection failed: {e}"))?;
        if !response.status().is_success() {
            return Err(provider_http_error(response));
        }
        let mut reader = BufReader::new(response);
        while let Some(line) = read_provider_line(&mut reader)? {
            if cancel.load(Ordering::SeqCst) {
                return Err("generation cancelled".to_owned());
            }
            if line.trim().is_empty() {
                continue;
            }
            let value: Value = serde_json::from_str(&line)
                .map_err(|_| "provider returned malformed stream data".to_owned())?;
            if let Some(error) = value.get("error") {
                return Err(format!(
                    "provider error: {}",
                    truncate(&error.to_string(), 500)
                ));
            }
            if let Some(delta) = value.pointer("/message/content").and_then(Value::as_str) {
                append_delta(output, delta, on_delta)?;
            }
            if value.get("done").and_then(Value::as_bool) == Some(true) {
                usage.output_tokens = value.get("eval_count").and_then(Value::as_u64);
                usage.duration_ns = value.get("eval_duration").and_then(Value::as_u64);
                break;
            }
        }
        if output.is_empty() {
            return Err("provider returned an empty response".to_owned());
        }
        Ok(())
    }

    fn resolve_provider(
        &self,
        mode: ChatMode,
        provider_id: Option<i64>,
    ) -> Result<Provider, String> {
        if let Some(id) = provider_id {
            let provider = self.load_provider(id)?;
            if !provider.enabled {
                return Err("selected provider is disabled".to_owned());
            }
            if provider.mode != mode {
                return Err("selected provider belongs to a different mode".to_owned());
            }
            return Ok(provider);
        }
        let connection = self
            .connection
            .lock()
            .map_err(|_| "database lock poisoned".to_owned())?;
        let mut statement = connection
            .prepare("SELECT id FROM providers WHERE enabled=1 AND mode=?1 ORDER BY id LIMIT 1")
            .map_err(|e| e.to_string())?;
        let id: Option<i64> = statement
            .query_row(params![mode.as_str()], |row| row.get(0))
            .optional()
            .map_err(|e| e.to_string())?;
        drop(statement);
        drop(connection);
        let id = id.ok_or_else(|| {
            format!(
                "no enabled provider configured for {} mode",
                mode.as_str().to_ascii_uppercase()
            )
        })?;
        self.load_provider(id)
    }

    fn load_provider(&self, id: i64) -> Result<Provider, String> {
        let connection = self
            .connection
            .lock()
            .map_err(|_| "database lock poisoned".to_owned())?;
        connection.query_row(
            "SELECT id,name,mode,kind,base_url,default_model,api_key_cipher,enabled FROM providers WHERE id=?1",
            params![id], |row| {
                let mode: String = row.get(2)?; let kind: String = row.get(3)?;
                Ok(Provider { id: row.get(0)?, name: row.get(1)?,
                    mode: ChatMode::parse(&mode).unwrap_or(ChatMode::Local),
                    kind: ProviderKind::parse(&kind).unwrap_or(ProviderKind::Ollama),
                    base_url: row.get(4)?, default_model: row.get(5)?, api_key_cipher: row.get(6)?,
                    enabled: row.get::<_, i64>(7)? != 0 })
            }).map_err(|e| e.to_string())
    }

    fn load_conversation(&self, id: i64) -> Result<Conversation, String> {
        let connection = self
            .connection
            .lock()
            .map_err(|_| "database lock poisoned".to_owned())?;
        connection.query_row(
            "SELECT id,mode,provider_id,model,system_prompt,temperature,max_tokens,context_tokens FROM conversations WHERE id=?1",
            params![id], |row| {
                let mode: String = row.get(1)?;
                Ok(Conversation { id: row.get(0)?, mode: ChatMode::parse(&mode).unwrap_or(ChatMode::Local),
                    provider_id: row.get(2)?, model: row.get(3)?, system_prompt: row.get(4)?,
                    temperature: row.get(5)?, max_tokens: row.get(6)?, context_tokens: row.get(7)? })
            }).map_err(|e| e.to_string())
    }

    fn insert_message(
        &self,
        conversation_id: i64,
        role: &str,
        content: &str,
        status: &str,
        error: Option<&str>,
    ) -> Result<MessageView, String> {
        let now = now_ms();
        let connection = self
            .connection
            .lock()
            .map_err(|_| "database lock poisoned".to_owned())?;
        connection.execute(
            "INSERT INTO messages(conversation_id,role,content,status,error,created_at_unix_ms) VALUES(?1,?2,?3,?4,?5,?6)",
            params![conversation_id,role,content,status,error,now]).map_err(|e| e.to_string())?;
        let id = connection.last_insert_rowid();
        connection
            .execute(
                "UPDATE conversations SET updated_at_unix_ms=?1 WHERE id=?2",
                params![now, conversation_id],
            )
            .map_err(|e| e.to_string())?;
        Ok(MessageView {
            id,
            conversation_id,
            role: role.to_owned(),
            content: content.to_owned(),
            status: status.to_owned(),
            error: error.map(str::to_owned),
            created_at_unix_ms: now,
        })
    }
}

fn provider_key(provider: &Provider) -> Result<Option<String>, String> {
    match &provider.api_key_cipher {
        Some(cipher) => Ok(Some(
            String::from_utf8(unprotect_secret(cipher)?)
                .map_err(|_| "decrypted API key is not UTF-8".to_owned())?,
        )),
        None if provider.mode == ChatMode::Cloud
            && provider.default_model.to_ascii_lowercase().contains("gpt") =>
        {
            Err("cloud provider has no API key; add it in provider settings".to_owned())
        }
        None => Ok(None),
    }
}

fn validate_endpoint(mode: ChatMode, base_url: &str) -> Result<(), String> {
    let url = Url::parse(base_url).map_err(|_| "provider base URL is invalid".to_owned())?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("provider URL must use HTTP or HTTPS".to_owned());
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err("provider base URL cannot contain query or fragment".to_owned());
    }
    let host = url
        .host_str()
        .ok_or_else(|| "provider URL has no host".to_owned())?;
    let loopback = host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
    match mode {
        ChatMode::Local if !loopback => {
            Err("Local Mode permits only localhost/loopback provider URLs".to_owned())
        }
        ChatMode::Cloud if !loopback && url.scheme() != "https" => {
            Err("Cloud providers must use HTTPS".to_owned())
        }
        _ => Ok(()),
    }
}

fn validate_generation(temperature: f64, max_tokens: u32) -> Result<(), String> {
    if !temperature.is_finite() || !(0.0..=2.0).contains(&temperature) {
        return Err("temperature must be between 0 and 2".to_owned());
    }
    if !(1..=32_768).contains(&max_tokens) {
        return Err("max_tokens must be between 1 and 32768".to_owned());
    }
    Ok(())
}

const LOCAL_CONTEXT_OPTIONS: [u32; 7] = [2048, 4096, 8192, 16384, 32768, 65536, 131072];

fn validate_context(mode: ChatMode, requested: Option<u32>) -> Result<Option<u32>, String> {
    match mode {
        ChatMode::Cloud => Ok(None),
        ChatMode::Local => {
            let value = requested.unwrap_or(8192);
            if LOCAL_CONTEXT_OPTIONS.contains(&value) {
                Ok(Some(value))
            } else {
                Err("context size must be one of 2K, 4K, 8K, 16K, 32K, 64K or 128K".to_owned())
            }
        }
    }
}

// Tokenizers differ between local models. This conservative character-based
// estimate is used only to drop old history before Ollama applies num_ctx.
fn estimated_tokens(text: &str) -> u32 {
    u32::try_from(text.chars().count().div_ceil(4).max(1)).unwrap_or(u32::MAX)
}

fn trim_history(
    history: Vec<MessageView>,
    system_prompt: &str,
    context_tokens: u32,
    max_tokens: u32,
) -> Result<Vec<ApiMessage>, String> {
    if max_tokens >= context_tokens {
        return Err("reply limit must be smaller than the selected context size".to_owned());
    }
    let budget = context_tokens - max_tokens;
    let mut used = if system_prompt.trim().is_empty() {
        0
    } else {
        estimated_tokens(system_prompt)
    };
    let mut kept = Vec::new();
    for message in history.into_iter().rev() {
        if message.role != "user" && !(message.role == "assistant" && !message.content.is_empty()) {
            continue;
        }
        let cost = estimated_tokens(&message.content).saturating_add(4);
        if used.saturating_add(cost) <= budget {
            used = used.saturating_add(cost);
            kept.push(ApiMessage {
                role: message.role,
                content: message.content,
            });
        } else if kept.is_empty() {
            return Err("message and reply limit exceed the selected context size; shorten the message or choose a larger context".to_owned());
        } else {
            // Keep a continuous suffix of the conversation: never jump over
            // a large message and reintroduce an older, smaller one.
            break;
        }
    }
    kept.reverse();
    Ok(kept)
}

fn http_client(mode: ChatMode) -> Result<Client, String> {
    let mut builder = Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(300))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent("UAW/0.1");
    if mode == ChatMode::Local {
        builder = builder.no_proxy();
    }
    builder
        .build()
        .map_err(|e| format!("HTTP client error: {e}"))
}

fn parse_provider_response(response: Response) -> Result<Value, String> {
    if !response.status().is_success() {
        return Err(provider_http_error(response));
    }
    let mut response = response;
    let mut bytes = Vec::new();
    (&mut response)
        .take(MAX_PROVIDER_JSON_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("provider response read failed: {error}"))?;
    if bytes.len() as u64 > MAX_PROVIDER_JSON_BYTES {
        return Err("provider response exceeds 2 MiB".to_owned());
    }
    serde_json::from_slice(&bytes).map_err(|e| format!("provider returned invalid JSON: {e}"))
}

fn provider_http_error(mut response: Response) -> String {
    let status = response.status();
    let mut bytes = Vec::new();
    let _ = (&mut response)
        .take(MAX_PROVIDER_ERROR_BYTES)
        .read_to_end(&mut bytes);
    let body = String::from_utf8_lossy(&bytes).into_owned();
    format!(
        "provider returned HTTP {status}: {}",
        truncate(body.trim(), 700)
    )
}

fn read_provider_line<R: BufRead>(reader: &mut R) -> Result<Option<String>, String> {
    match read_bounded_line(reader, MAX_PROVIDER_LINE_BYTES)
        .map_err(|error| format!("provider stream read failed: {error}"))?
    {
        BoundedLine::Line(bytes) | BoundedLine::Unterminated(bytes) => String::from_utf8(bytes)
            .map(Some)
            .map_err(|_| "provider stream contains non-UTF-8 data".to_owned()),
        BoundedLine::TooLarge => Err("provider stream line exceeds 1 MiB".to_owned()),
        BoundedLine::Eof => Ok(None),
    }
}

fn append_delta<F: FnMut(&str) -> Result<(), String>>(
    output: &mut String,
    delta: &str,
    on_delta: &mut F,
) -> Result<(), String> {
    if delta.is_empty() {
        return Ok(());
    }
    if output.len().saturating_add(delta.len()) > MAX_ASSISTANT_BYTES {
        return Err("provider response exceeds 8 MB limit".to_owned());
    }
    output.push_str(delta);
    on_delta(delta)
}

fn truncate(value: &str, max_chars: usize) -> String {
    value.chars().take(max_chars).collect()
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
    fn local_mode_rejects_remote_endpoint_and_cloud_requires_https() {
        assert!(validate_endpoint(ChatMode::Local, "http://127.0.0.1:11434").is_ok());
        assert!(validate_endpoint(ChatMode::Local, "https://api.example.com/v1").is_err());
        assert!(validate_endpoint(ChatMode::Cloud, "https://api.example.com/v1").is_ok());
        assert!(validate_endpoint(ChatMode::Cloud, "http://api.example.com/v1").is_err());
    }

    #[test]
    fn generation_limits_are_enforced() {
        assert!(validate_generation(0.7, 2048).is_ok());
        assert!(validate_generation(3.0, 2048).is_err());
        assert!(validate_generation(0.7, 0).is_err());
    }

    #[test]
    fn provider_stream_lines_are_bounded() {
        let mut oversized = std::io::Cursor::new(vec![b'x'; MAX_PROVIDER_LINE_BYTES + 1]);
        assert!(read_provider_line(&mut oversized)
            .unwrap_err()
            .contains("exceeds 1 MiB"));
        let mut valid = std::io::Cursor::new(b"data: ok\n".to_vec());
        assert_eq!(
            read_provider_line(&mut valid).unwrap().as_deref(),
            Some("data: ok")
        );
        assert!(read_provider_line(&mut valid).unwrap().is_none());
    }

    #[cfg(windows)]
    #[test]
    fn provider_secret_is_encrypted_and_conversation_modes_are_strict() {
        let directory = tempdir().unwrap();
        let root = directory.path().join("data");
        let database_path = root.join("metadata").join("uaw.db");
        Database::open(&database_path).unwrap();
        let service = P1Service::open(&root).unwrap();
        let secret = "sk-p1-test-secret-never-plain";
        let cloud = service
            .save_provider(SaveProviderInput {
                id: None,
                name: "Cloud".to_owned(),
                mode: ChatMode::Cloud,
                kind: ProviderKind::OpenAiCompatible,
                base_url: "https://api.example.com/v1".to_owned(),
                default_model: "model".to_owned(),
                api_key: Some(secret.to_owned()),
                enabled: Some(true),
            })
            .unwrap();
        assert!(cloud.has_api_key);
        let connection = Connection::open(&database_path).unwrap();
        let cipher: Vec<u8> = connection
            .query_row(
                "SELECT api_key_cipher FROM providers WHERE id=?1",
                params![cloud.id],
                |row| row.get(0),
            )
            .unwrap();
        assert_ne!(cipher, secret.as_bytes());
        assert_eq!(
            String::from_utf8(unprotect_secret(&cipher).unwrap()).unwrap(),
            secret
        );

        let local = service
            .save_provider(SaveProviderInput {
                id: None,
                name: "Local".to_owned(),
                mode: ChatMode::Local,
                kind: ProviderKind::Ollama,
                base_url: "http://127.0.0.1:11434".to_owned(),
                default_model: "llama3.2".to_owned(),
                api_key: None,
                enabled: Some(true),
            })
            .unwrap();
        assert!(service
            .create_conversation(CreateConversationInput {
                title: None,
                mode: ChatMode::Local,
                provider_id: Some(cloud.id),
                model: None,
                system_prompt: None,
                temperature: None,
                max_tokens: None,
                context_tokens: None,
            })
            .is_err());
        let conversation = service
            .create_conversation(CreateConversationInput {
                title: Some("Local".to_owned()),
                mode: ChatMode::Local,
                provider_id: Some(local.id),
                model: None,
                system_prompt: Some("Be concise".to_owned()),
                temperature: Some(0.2),
                max_tokens: Some(512),
                context_tokens: None,
            })
            .unwrap();
        assert_eq!(conversation.mode, ChatMode::Local);
        assert_eq!(conversation.provider_id, Some(local.id));
        assert_eq!(service.messages(conversation.id).unwrap().len(), 0);
        service.delete_conversation(conversation.id).unwrap();
        assert!(service.list_conversations().unwrap().is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn streaming_openai_adapter_persists_the_complete_conversation() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::thread;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut buffer = [0u8; 4096];
            loop {
                let read = stream.read(&mut buffer).unwrap();
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&buffer[..read]);
                if let Some(position) = request.windows(4).position(|window| window == b"\r\n\r\n")
                {
                    let headers = String::from_utf8_lossy(&request[..position]);
                    let content_length = headers
                        .lines()
                        .find_map(|line| {
                            line.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .and_then(|value| value.trim().parse::<usize>().ok())
                        })
                        .unwrap_or(0);
                    if request.len() >= position + 4 + content_length {
                        break;
                    }
                }
            }
            let body = concat!(
                "data: {\"choices\":[{\"delta\":{\"content\":\"Hel\"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"lo\"}}]}\n\n",
                "data: [DONE]\n\n"
            );
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body).unwrap();
            stream.flush().unwrap();
        });

        let directory = tempdir().unwrap();
        let root = directory.path().join("data");
        Database::open(&root.join("metadata").join("uaw.db")).unwrap();
        let service = P1Service::open(&root).unwrap();
        let provider = service
            .save_provider(SaveProviderInput {
                id: None,
                name: "Test OpenAI".to_owned(),
                mode: ChatMode::Local,
                kind: ProviderKind::OpenAiCompatible,
                base_url: format!("http://{address}"),
                default_model: "local-test".to_owned(),
                api_key: None,
                enabled: Some(true),
            })
            .unwrap();
        let conversation = service
            .create_conversation(CreateConversationInput {
                title: Some("Streaming".to_owned()),
                mode: ChatMode::Local,
                provider_id: Some(provider.id),
                model: Some("local-test".to_owned()),
                system_prompt: Some("Reply briefly".to_owned()),
                temperature: Some(0.0),
                max_tokens: Some(32),
                context_tokens: None,
            })
            .unwrap();
        let mut chunks = String::new();
        let result = service
            .send_message(
                SendMessageInput {
                    conversation_id: conversation.id,
                    content: "Hello".to_owned(),
                    attachments: vec![],
                },
                |delta| {
                    chunks.push_str(delta);
                    Ok(())
                },
            )
            .unwrap();
        server.join().unwrap();
        assert_eq!(result.assistant_message.content, "Hello");
        assert_eq!(chunks, "Hello");
        let messages = service.messages(conversation.id).unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].role, "user");
        assert_eq!(messages[1].role, "assistant");
        assert_eq!(messages[1].status, "complete");
    }

    #[cfg(windows)]
    #[test]
    fn generate_text_returns_text_without_creating_conversation() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::thread;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut buffer = [0u8; 4096];
            loop {
                let read = stream.read(&mut buffer).unwrap();
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&buffer[..read]);
                if let Some(position) = request.windows(4).position(|window| window == b"\r\n\r\n")
                {
                    let headers = String::from_utf8_lossy(&request[..position]);
                    let content_length = headers
                        .lines()
                        .find_map(|line| {
                            line.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .and_then(|value| value.trim().parse::<usize>().ok())
                        })
                        .unwrap_or(0);
                    if request.len() >= position + 4 + content_length {
                        break;
                    }
                }
            }
            let body = concat!(
                "data: {\"choices\":[{\"delta\":{\"content\":\"[Verse]\\nHello\"}}]}\n\n",
                "data: [DONE]\n\n"
            );
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body).unwrap();
            stream.flush().unwrap();
        });

        let directory = tempdir().unwrap();
        let root = directory.path().join("data");
        Database::open(&root.join("metadata").join("uaw.db")).unwrap();
        let service = P1Service::open(&root).unwrap();
        let provider = service
            .save_provider(SaveProviderInput {
                id: None,
                name: "Lyrics provider".to_owned(),
                mode: ChatMode::Local,
                kind: ProviderKind::OpenAiCompatible,
                base_url: format!("http://{address}"),
                default_model: "local-test".to_owned(),
                api_key: None,
                enabled: Some(true),
            })
            .unwrap();
        let result = service
            .generate_text(GenerateTextInput {
                prompt: "Write a short verse".to_owned(),
                system_prompt: Some("Return only lyrics".to_owned()),
                provider_id: None,
                model: None,
                temperature: Some(0.8),
                max_tokens: Some(128),
                context_tokens: Some(8192),
            })
            .unwrap();
        server.join().unwrap();
        assert_eq!(result.text, "[Verse]\nHello");
        assert_eq!(result.provider_id, provider.id);
        assert_eq!(result.provider_name, "Lyrics provider");
        assert_eq!(result.model, "local-test");
        assert!(service.list_conversations().unwrap().is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn local_mode_does_not_follow_provider_redirects() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::thread;

        let redirect_target = TcpListener::bind("127.0.0.1:0").unwrap();
        redirect_target.set_nonblocking(true).unwrap();
        let target_address = redirect_target.local_addr().unwrap();
        let source = TcpListener::bind("127.0.0.1:0").unwrap();
        let source_address = source.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = source.accept().unwrap();
            let mut request = Vec::new();
            let mut buffer = [0u8; 4096];
            while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                let read = stream.read(&mut buffer).unwrap();
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&buffer[..read]);
            }
            write!(
                stream,
                "HTTP/1.1 307 Temporary Redirect\r\nLocation: http://{target_address}/steal\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )
            .unwrap();
            stream.flush().unwrap();
        });

        let directory = tempdir().unwrap();
        let root = directory.path().join("data");
        Database::open(&root.join("metadata").join("uaw.db")).unwrap();
        let service = P1Service::open(&root).unwrap();
        let provider = service
            .save_provider(SaveProviderInput {
                id: None,
                name: "Redirecting local provider".to_owned(),
                mode: ChatMode::Local,
                kind: ProviderKind::OpenAiCompatible,
                base_url: format!("http://{source_address}"),
                default_model: "local-test".to_owned(),
                api_key: None,
                enabled: Some(true),
            })
            .unwrap();
        let conversation = service
            .create_conversation(CreateConversationInput {
                title: None,
                mode: ChatMode::Local,
                provider_id: Some(provider.id),
                model: None,
                system_prompt: None,
                temperature: None,
                max_tokens: None,
                context_tokens: None,
            })
            .unwrap();
        let error = service
            .send_message(
                SendMessageInput {
                    conversation_id: conversation.id,
                    content: "must not be forwarded".to_owned(),
                    attachments: vec![],
                },
                |_| Ok(()),
            )
            .unwrap_err();
        server.join().unwrap();
        assert!(error.contains("307"));
        assert_eq!(
            redirect_target.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }

    #[cfg(windows)]
    #[test]
    fn reserved_cancellation_skips_provider_network_request() {
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let directory = tempdir().unwrap();
        let root = directory.path().join("data");
        Database::open(&root.join("metadata").join("uaw.db")).unwrap();
        let service = P1Service::open(&root).unwrap();
        let provider = service
            .save_provider(SaveProviderInput {
                id: None,
                name: "Cancelled local provider".to_owned(),
                mode: ChatMode::Local,
                kind: ProviderKind::OpenAiCompatible,
                base_url: format!("http://{address}"),
                default_model: "local-test".to_owned(),
                api_key: None,
                enabled: Some(true),
            })
            .unwrap();
        let conversation = service
            .create_conversation(CreateConversationInput {
                title: None,
                mode: ChatMode::Local,
                provider_id: Some(provider.id),
                model: None,
                system_prompt: None,
                temperature: None,
                max_tokens: None,
                context_tokens: None,
            })
            .unwrap();
        let cancel = service.reserve_cancellation(conversation.id).unwrap();
        assert!(service.cancel(conversation.id));
        let result = service
            .send_message_with_cancellation(
                SendMessageInput {
                    conversation_id: conversation.id,
                    content: "must be cancelled".to_owned(),
                    attachments: vec![],
                },
                |_| Ok(()),
                Arc::clone(&cancel),
            )
            .unwrap();
        assert_eq!(result.assistant_message.status, "cancelled");
        assert!(service.reserve_cancellation(conversation.id).is_ok());
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }

    #[test]
    fn generation_usage_prefers_provider_token_duration() {
        let usage = GenerationUsage {
            output_tokens: Some(20),
            duration_ns: Some(500_000_000),
        };
        let (tokens, speed, duration_ms) =
            usage.measure(Duration::from_secs(10)).expect("measurement");
        assert_eq!(tokens, 20);
        assert!((speed - 40.0).abs() < f64::EPSILON);
        assert_eq!(duration_ms, 500);
        assert!(GenerationUsage::default()
            .measure(Duration::from_secs(1))
            .is_none());
    }

    #[test]
    fn active_server_counter_includes_only_local_generations() {
        let directory = tempdir().unwrap();
        Database::open(&directory.path().join("metadata").join("uaw.db")).unwrap();
        let service = P1Service::open(directory.path()).unwrap();
        let cancel = service.reserve_cancellation(1).unwrap();
        assert_eq!(service.active_local_generations(), 0);
        {
            let mut cancellations = service.cancellations.lock().unwrap();
            cancellations.get_mut(&1).unwrap().mode = Some(ChatMode::Local);
        }
        assert_eq!(service.active_local_generations(), 1);
        service
            .cancellations
            .lock()
            .unwrap()
            .get_mut(&1)
            .unwrap()
            .mode = Some(ChatMode::Cloud);
        assert_eq!(service.active_local_generations(), 0);
        assert!(service.release_cancellation(1, &cancel));
    }

    #[test]
    fn managed_context_trims_oldest_messages_and_rejects_oversized_reply_or_prompt() {
        let message = |id: i64, role: &str, content: &str| MessageView {
            id,
            conversation_id: 1,
            role: role.to_owned(),
            content: content.to_owned(),
            status: "complete".to_owned(),
            error: None,
            created_at_unix_ms: id,
        };
        let history = vec![
            message(1, "user", &"old".repeat(1600)),
            message(2, "assistant", &"answer".repeat(1200)),
            message(3, "user", "new question"),
        ];
        let kept = trim_history(history, "system", 2048, 256).unwrap();
        assert_eq!(kept.last().unwrap().content, "new question");
        assert!(kept.len() < 3);
        assert!(trim_history(Vec::new(), "", 2048, 2048).is_err());
        let huge = vec![message(1, "user", &"x".repeat(10_000))];
        assert!(trim_history(huge, "", 2048, 256).is_err());
        assert_eq!(
            validate_context(ChatMode::Local, Some(16384)).unwrap(),
            Some(16384)
        );
        assert_eq!(
            validate_context(ChatMode::Cloud, Some(16384)).unwrap(),
            None
        );
        assert!(validate_context(ChatMode::Local, Some(3000)).is_err());
    }
}
