//! Local music generation adapter for ACE-Step 1.5.
//!
//! The service owns a durable SQLite queue, validates requests and resource
//! limits before submission, talks only to a loopback ACE-Step API, stores the
//! original WAV plus provenance, and exports verified copies through FFmpeg.

use crate::db::Database;
use crate::hardware::detect_hardware;
use crate::media::FfmpegService;
use crate::music_engine::{
    MusicEngine, MusicEngineStatus, ACE_STEP_COMMIT, ACE_STEP_ENGINE, ACE_STEP_LICENSE,
    ACE_STEP_LM_REPO, ACE_STEP_LM_REVISION, ACE_STEP_MODEL_REPO, ACE_STEP_MODEL_REVISION,
    ACE_STEP_PROFILE, ACE_STEP_VERSION,
};
use crate::process::external_path;
use crate::security::StorageRoot;
use reqwest::blocking::multipart::{Form, Part};
use reqwest::blocking::Client;
use reqwest::Url;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const MIN_DURATION_SECONDS: f64 = 10.0;
const MAX_DURATION_SECONDS: f64 = 300.0;
const MAX_SOURCE_BYTES: u64 = 500 * 1024 * 1024;
const MAX_OUTPUT_BYTES: u64 = 512 * 1024 * 1024;
const MIN_FREE_DISK_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const MIN_VRAM_BYTES: u64 = 6 * 1024 * 1024 * 1024;
const MIN_RAM_BYTES: u64 = 16 * 1024 * 1024 * 1024;
const MAX_JOB_SECONDS: i64 = 15 * 60;
const MAX_JSON_BYTES: usize = 256 * 1024;
const API_TIMEOUT: Duration = Duration::from_secs(60);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(300);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MusicRequest {
    pub kind: String,
    pub prompt: String,
    pub lyrics: String,
    pub duration_seconds: f64,
    pub language: String,
    pub seed: u32,
    pub steps: u32,
    pub cover_strength: Option<f64>,
    pub repaint_start_seconds: Option<f64>,
    pub repaint_end_seconds: Option<f64>,
    pub source_audio: Option<String>,
    pub rights_confirmed: bool,
    pub timeout_seconds: i64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct MusicCreateInput {
    pub kind: String,
    pub description: String,
    pub lyrics: Option<String>,
    pub duration_seconds: Option<f64>,
    pub language: Option<String>,
    pub seed: Option<u32>,
    pub steps: Option<u32>,
    pub cover_strength: Option<f64>,
    pub repaint_start_seconds: Option<f64>,
    pub repaint_end_seconds: Option<f64>,
    pub source_audio: Option<String>,
    pub rights_confirmed: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MusicJobView {
    pub id: i64,
    pub label: String,
    pub kind: String,
    pub status: String,
    pub error: Option<String>,
    pub error_code: Option<String>,
    pub parameters: MusicRequest,
    pub provenance: Option<Value>,
    pub outputs: Option<Value>,
    pub created_at_unix_ms: i64,
    pub started_at_unix_ms: Option<i64>,
    pub finished_at_unix_ms: Option<i64>,
    pub updated_at_unix_ms: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct MusicOverview {
    pub engine: MusicEngineStatus,
    pub jobs: Vec<MusicJobView>,
    pub profile: String,
    pub license: String,
    pub supported_kinds: Vec<String>,
    pub unsupported_kinds: Vec<String>,
    pub max_duration_seconds: f64,
    pub min_vram_gib: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct MusicAudioInput {
    pub relative_path: String,
    pub name: String,
    pub bytes: u64,
}

pub struct MusicService {
    storage: StorageRoot,
    fixed_endpoint: Option<Url>,
    engine: Option<Arc<MusicEngine>>,
    ffmpeg: Arc<FfmpegService>,
    client: Client,
    jobs: Option<Mutex<Connection>>,
    worker: Mutex<()>,
    export_lock: Mutex<()>,
    check_resources: bool,
}

impl MusicService {
    pub fn open(storage_root: &Path, engine: Arc<MusicEngine>) -> Result<Self, String> {
        Self::build(None, Some(engine), storage_root, true)
    }

    pub fn with_storage(endpoint: Option<Url>, storage_root: &Path) -> Result<Self, String> {
        Self::build(endpoint, None, storage_root, true)
    }

    /// Builds a service without probing the physical GPU/RAM. Used by local
    /// adapter tests that run on build machines without a CUDA device.
    pub fn with_storage_unchecked_resources(
        endpoint: Option<Url>,
        storage_root: &Path,
    ) -> Result<Self, String> {
        Self::build(endpoint, None, storage_root, false)
    }

    fn build(
        endpoint: Option<Url>,
        engine: Option<Arc<MusicEngine>>,
        storage_root: &Path,
        check_resources: bool,
    ) -> Result<Self, String> {
        let storage = StorageRoot::create(storage_root).map_err(|error| error.to_string())?;
        // FfmpegService marks the media directory for the Low-integrity
        // worker. Create its music subdirectories afterwards so they inherit
        // that mandatory label and remain writable by the sandboxed exporter.
        let ffmpeg = Arc::new(FfmpegService::open(storage_root)?);
        for directory in [
            "media/music/jobs",
            "media/music/exports",
            "media/music/inputs",
        ] {
            fs::create_dir_all(storage.canonical().join(directory))
                .map_err(|error| format!("create music data directory: {error}"))?;
        }
        let database_path = storage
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
        connection
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS music_jobs(
                   id INTEGER PRIMARY KEY AUTOINCREMENT,
                   label TEXT NOT NULL,
                   kind TEXT NOT NULL,
                   status TEXT NOT NULL,
                   request_json TEXT NOT NULL,
                   engine_task_id TEXT,
                   provenance_json TEXT,
                   outputs_json TEXT,
                   error TEXT,
                   error_code TEXT,
                   missing_checks INTEGER NOT NULL DEFAULT 0,
                   created_at_unix_ms INTEGER NOT NULL,
                   started_at_unix_ms INTEGER,
                   finished_at_unix_ms INTEGER,
                   updated_at_unix_ms INTEGER NOT NULL
                 );
                 CREATE INDEX IF NOT EXISTS idx_music_jobs_status ON music_jobs(status,id);",
            )
            .map_err(|error| error.to_string())?;
        let now = now_ms();
        connection
            .execute(
                "UPDATE music_jobs SET status='failed', error_code='interrupted', \
                 error=?1, finished_at_unix_ms=?2, updated_at_unix_ms=?2 \
                 WHERE status IN ('submitting','running')",
                params![
                    "UAW был перезапущен во время генерации. Задание можно повторить из истории.",
                    now
                ],
            )
            .map_err(|error| error.to_string())?;
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(3))
            .timeout(API_TIMEOUT)
            .build()
            .map_err(|error| error.to_string())?;
        Ok(Self {
            storage,
            fixed_endpoint: endpoint,
            engine,
            ffmpeg,
            client,
            jobs: Some(Mutex::new(connection)),
            worker: Mutex::new(()),
            export_lock: Mutex::new(()),
            check_resources,
        })
    }

    pub fn overview(&self, limit: u32) -> Result<MusicOverview, String> {
        let engine = match &self.engine {
            Some(engine) => engine.status(),
            None => external_status(self.fixed_endpoint.as_ref()),
        };
        Ok(MusicOverview {
            engine,
            jobs: self.list_jobs(limit)?,
            profile: ACE_STEP_PROFILE.to_owned(),
            license: ACE_STEP_LICENSE.to_owned(),
            supported_kinds: vec![
                "song".to_owned(),
                "instrumental".to_owned(),
                "cover".to_owned(),
                "repaint".to_owned(),
                "continue".to_owned(),
            ],
            unsupported_kinds: vec!["vocal_to_bgm".to_owned()],
            max_duration_seconds: MAX_DURATION_SECONDS,
            min_vram_gib: MIN_VRAM_BYTES as f64 / 1_073_741_824.0,
        })
    }

    pub fn list_inputs(&self) -> Result<Vec<MusicAudioInput>, String> {
        let directory = self
            .storage
            .canonical()
            .join("media")
            .join("music")
            .join("inputs");
        let mut inputs = Vec::new();
        let entries = match fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(_) => return Ok(inputs),
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|value| value.to_str()) else {
                continue;
            };
            let bytes = entry.metadata().map(|meta| meta.len()).unwrap_or(0);
            inputs.push(MusicAudioInput {
                relative_path: format!("media/music/inputs/{name}"),
                name: name.to_owned(),
                bytes,
            });
        }
        inputs.sort_by(|left, right| left.name.cmp(&right.name));
        Ok(inputs)
    }

    /// Copies a user-selected audio file into the UAW media root. The renderer
    /// never supplies arbitrary server paths to ACE-Step: only this imported
    /// relative artifact can become a cover or repaint source.
    pub fn import_audio(&self, source_path: &str) -> Result<MusicAudioInput, String> {
        let source = PathBuf::from(source_path.trim());
        if !source.is_absolute() {
            return Err("Выберите исходный аудиофайл через системный диалог.".to_owned());
        }
        let metadata = fs::metadata(&source)
            .map_err(|error| format!("Не удалось открыть аудиофайл: {error}"))?;
        if !metadata.is_file() {
            return Err("Исходный аудиофайл не найден.".to_owned());
        }
        if metadata.len() == 0 || metadata.len() > MAX_SOURCE_BYTES {
            return Err("Исходный аудиофайл должен быть непустым и не больше 500 МБ.".to_owned());
        }
        let extension = source
            .extension()
            .and_then(|value| value.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if !matches!(extension.as_str(), "wav" | "flac" | "mp3" | "ogg") {
            return Err("Поддерживаются исходные файлы WAV, FLAC, MP3 и OGG.".to_owned());
        }
        let hash = sha256_file(&source)?;
        let name = format!("{}.{}", &hash[..16], extension);
        let relative = format!("media/music/inputs/{name}");
        let destination = self
            .storage
            .resolve_for_write(Path::new(&relative))
            .map_err(|error| format!("Не удалось сохранить исходное аудио: {error}"))?;
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        if !destination.is_file() {
            fs::copy(&source, &destination)
                .map_err(|error| format!("Не удалось скопировать аудио: {error}"))?;
        }
        let original_name = source
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or("audio")
            .chars()
            .take(120)
            .collect::<String>();
        Ok(MusicAudioInput {
            relative_path: relative,
            name: original_name,
            bytes: metadata.len(),
        })
    }

    pub fn enqueue_job(&self, input: MusicCreateInput) -> Result<MusicJobView, String> {
        let request = self.normalize(input)?;
        if self.engine.is_some() {
            crate::local_models::ensure_music_profile(self.storage.canonical())?;
        }
        if self.check_resources {
            self.check_local_resources()?;
        }
        self.insert_job(&request)
    }

    fn insert_job(&self, request: &MusicRequest) -> Result<MusicJobView, String> {
        let label = label_for(request);
        let request_json = serde_json::to_string(request).map_err(|error| error.to_string())?;
        if request_json.len() > MAX_JSON_BYTES {
            return Err("Параметры музыкального задания слишком велики.".to_owned());
        }
        let connection = self.jobs()?;
        let connection = connection
            .lock()
            .map_err(|_| "Music queue lock poisoned".to_owned())?;
        let now = now_ms();
        connection
            .execute(
                "INSERT INTO music_jobs(label,kind,status,request_json,created_at_unix_ms,updated_at_unix_ms) \
                 VALUES(?1,?2,'queued',?3,?4,?4)",
                params![label, request.kind, request_json, now],
            )
            .map_err(|error| error.to_string())?;
        let id = connection.last_insert_rowid();
        drop(connection);
        self.get_job(id)
    }

    pub fn list_jobs(&self, limit: u32) -> Result<Vec<MusicJobView>, String> {
        let limit = limit.clamp(1, 200) as i64;
        let ids = {
            let connection = self.jobs()?;
            let connection = connection
                .lock()
                .map_err(|_| "Music queue lock poisoned".to_owned())?;
            let mut statement = connection
                .prepare("SELECT id FROM music_jobs ORDER BY id DESC LIMIT ?1")
                .map_err(|error| error.to_string())?;
            let ids = statement
                .query_map(params![limit], |row| row.get::<_, i64>(0))
                .map_err(|error| error.to_string())?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|error| error.to_string())?;
            ids
        };
        ids.into_iter().map(|id| self.get_job(id)).collect()
    }

    pub fn get_job(&self, id: i64) -> Result<MusicJobView, String> {
        let connection = self.jobs()?;
        let connection = connection
            .lock()
            .map_err(|_| "Music queue lock poisoned".to_owned())?;
        connection
            .query_row(
                "SELECT id,label,status,request_json,error,error_code,provenance_json,outputs_json, \
                 created_at_unix_ms,started_at_unix_ms,finished_at_unix_ms,updated_at_unix_ms \
                 FROM music_jobs WHERE id=?1",
                params![id],
                |row| {
                    let request_json: String = row.get(3)?;
                    let parameters: MusicRequest =
                        serde_json::from_str(&request_json).unwrap_or_else(|_| empty_request());
                    let provenance_json: Option<String> = row.get(6)?;
                    let outputs_json: Option<String> = row.get(7)?;
                    Ok(MusicJobView {
                        id: row.get(0)?,
                        label: row.get(1)?,
                        kind: parameters.kind.clone(),
                        status: row.get(2)?,
                        parameters,
                        error: row.get(4)?,
                        error_code: row.get(5)?,
                        provenance: provenance_json.and_then(|value| serde_json::from_str(&value).ok()),
                        outputs: outputs_json.and_then(|value| serde_json::from_str(&value).ok()),
                        created_at_unix_ms: row.get(8)?,
                        started_at_unix_ms: row.get(9)?,
                        finished_at_unix_ms: row.get(10)?,
                        updated_at_unix_ms: row.get(11)?,
                    })
                },
            )
            .map_err(|error| error.to_string())
    }

    pub fn cancel_job(&self, id: i64) -> Result<MusicJobView, String> {
        let job = self.get_job(id)?;
        if matches!(job.status.as_str(), "completed" | "failed" | "cancelled") {
            return Ok(job);
        }
        let was_running = job.status == "running";
        {
            let connection = self.jobs()?;
            let connection = connection
                .lock()
                .map_err(|_| "Music queue lock poisoned".to_owned())?;
            let now = now_ms();
            connection
                .execute(
                    "UPDATE music_jobs SET status='cancelled',error=?,error_code='cancelled', \
                     finished_at_unix_ms=?,updated_at_unix_ms=? \
                     WHERE id=? AND status IN ('queued','submitting','running')",
                    params![
                        "Отменено пользователем. Незавершённый файл не публикуется.",
                        now,
                        now,
                        id
                    ],
                )
                .map_err(|error| error.to_string())?;
        }
        // ACE-Step 1.5 has no public task-cancel endpoint. A running generation
        // is interrupted by stopping the managed engine; late results are
        // ignored because this job is already terminal.
        if was_running {
            if let Some(engine) = &self.engine {
                let _ = engine.interrupt();
            }
        }
        self.get_job(id)
    }

    pub fn retry_job(&self, id: i64) -> Result<MusicJobView, String> {
        let job = self.get_job(id)?;
        if self.check_resources {
            self.check_local_resources()?;
        }
        self.insert_job(&job.parameters)
    }

    pub fn stop_engine(&self) -> Result<MusicEngineStatus, String> {
        match &self.engine {
            Some(engine) => engine.stop(),
            None => Err("Управляемый ACE-Step не подключён.".to_owned()),
        }
    }

    pub fn start_engine(&self) -> Result<MusicEngineStatus, String> {
        match &self.engine {
            Some(engine) => engine.start(),
            None => Err("Управляемый ACE-Step не подключён.".to_owned()),
        }
    }

    pub fn engine_status(&self) -> MusicEngineStatus {
        match &self.engine {
            Some(engine) => engine.status(),
            None => external_status(self.fixed_endpoint.as_ref()),
        }
    }

    fn normalize(&self, input: MusicCreateInput) -> Result<MusicRequest, String> {
        let kind = input.kind.trim().to_ascii_lowercase().replace('-', "_");
        if !matches!(
            kind.as_str(),
            "song" | "instrumental" | "cover" | "repaint" | "continue"
        ) {
            return Err(
                "ACE-Step 1.5 в закреплённой версии не поддерживает vocal-to-BGM и другие неизвестные режимы. Доступны песня по описанию, инструментал, cover, repaint и продолжение."
                    .to_owned(),
            );
        }
        let prompt = input.description.trim().to_owned();
        if prompt.is_empty() {
            return Err("Опишите желаемую музыку или изменение фрагмента.".to_owned());
        }
        if prompt.chars().count() > 1000 {
            return Err("Описание должно быть не длиннее 1000 символов.".to_owned());
        }
        let mut lyrics = input
            .lyrics
            .unwrap_or_default()
            .trim()
            .replace("\r\n", "\n")
            .replace('\r', "\n");
        if lyrics.chars().count() > 4096 {
            return Err("Текст песни должен быть не длиннее 4096 символов.".to_owned());
        }
        if kind == "instrumental" {
            lyrics = "[Instrumental]".to_owned();
        }
        let duration = input.duration_seconds.unwrap_or(30.0);
        if !duration.is_finite()
            || !(MIN_DURATION_SECONDS..=MAX_DURATION_SECONDS).contains(&duration)
        {
            return Err("Длительность должна быть от 10 до 300 секунд.".to_owned());
        }
        let language = input
            .language
            .unwrap_or_else(|| "en".to_owned())
            .trim()
            .to_ascii_lowercase();
        if language.len() < 2
            || language.len() > 16
            || !language
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || character == '-')
        {
            return Err("Язык вокала должен быть кодом вроде en, ru или zh.".to_owned());
        }
        let steps = input.steps.unwrap_or(8);
        if !(1..=20).contains(&steps) {
            return Err("Число шагов turbo-модели должно быть от 1 до 20.".to_owned());
        }
        let seed = input.seed.unwrap_or_else(random_u32);
        let needs_source = matches!(kind.as_str(), "cover" | "repaint" | "continue");
        let mut source_audio = None;
        let mut cover_strength = None;
        let mut repaint_start = None;
        let mut repaint_end = None;
        let mut rights_confirmed = false;
        if needs_source {
            if input.rights_confirmed != Some(true) {
                return Err(
                    "Подтвердите, что у вас есть право использовать загруженный вокал или мелодию."
                        .to_owned(),
                );
            }
            rights_confirmed = true;
            let source = input
                .source_audio
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| "Для этого режима выберите исходный аудиофайл.".to_owned())?;
            let relative = normalize_music_relative(source)?;
            let resolved = self
                .storage
                .resolve_for_read(Path::new(&relative))
                .map_err(|error| format!("Исходный аудиофайл недоступен: {error}"))?;
            if !resolved.is_file() {
                return Err("Исходный аудиофайл не найден.".to_owned());
            }
            let extension = resolved
                .extension()
                .and_then(|value| value.to_str())
                .unwrap_or_default()
                .to_ascii_lowercase();
            if !matches!(extension.as_str(), "wav" | "flac" | "mp3" | "ogg") {
                return Err("Поддерживаются исходные файлы WAV, FLAC, MP3 и OGG.".to_owned());
            }
            source_audio = Some(relative);
            if kind == "cover" {
                let strength = input.cover_strength.unwrap_or(0.7);
                if !strength.is_finite() || !(0.0..=1.0).contains(&strength) {
                    return Err("Сила cover должна быть от 0 до 1.".to_owned());
                }
                cover_strength = Some(strength);
            } else {
                let start = input
                    .repaint_start_seconds
                    .ok_or_else(|| "Укажите начало перерисовываемого фрагмента.".to_owned())?;
                if !start.is_finite() || start < 0.0 || start >= duration {
                    return Err(
                        "Начало фрагмента должно быть не меньше нуля и меньше длительности."
                            .to_owned(),
                    );
                }
                repaint_start = Some(start);
                if kind == "continue" {
                    repaint_end = Some(-1.0);
                } else {
                    let end = input.repaint_end_seconds.unwrap_or(-1.0);
                    if !end.is_finite() || (end != -1.0 && end <= start) {
                        return Err(
                            "Конец фрагмента должен быть больше начала или равен -1 (до конца)."
                                .to_owned(),
                        );
                    }
                    repaint_end = Some(end);
                }
            }
        }
        Ok(MusicRequest {
            kind,
            prompt,
            lyrics,
            duration_seconds: (duration * 10.0).round() / 10.0,
            language,
            seed,
            steps,
            cover_strength,
            repaint_start_seconds: repaint_start,
            repaint_end_seconds: repaint_end,
            source_audio,
            rights_confirmed,
            timeout_seconds: MAX_JOB_SECONDS,
        })
    }

    fn check_local_resources(&self) -> Result<(), String> {
        if let Some(free) = available_disk_bytes(self.storage.canonical()) {
            if free < MIN_FREE_DISK_BYTES {
                return Err(format!(
                    "Недостаточно места на диске для музыкальной генерации: свободно {:.1} ГБ, нужно не меньше 2 ГБ. Задание не запущено.",
                    free as f64 / 1_073_741_824.0
                ));
            }
        }
        let report = detect_hardware();
        let vram = report
            .gpus
            .iter()
            .filter_map(|gpu| gpu.adapter_ram_bytes)
            .max()
            .unwrap_or(0);
        if vram < MIN_VRAM_BYTES {
            return Err(format!(
                "Недостаточно видеопамяти для профиля ACE-Step turbo + LM 0.6B: нужно не меньше 6 ГБ, обнаружено {:.1} ГБ. Задание не запущено.",
                vram as f64 / 1_073_741_824.0
            ));
        }
        if let Some(ram) = report.ram_bytes {
            if ram < MIN_RAM_BYTES {
                return Err(format!(
                    "Недостаточно оперативной памяти для ACE-Step: нужно не меньше 16 ГБ, обнаружено {:.1} ГБ. Задание не запущено.",
                    ram as f64 / 1_073_741_824.0
                ));
            }
        }
        Ok(())
    }

    fn endpoint(&self) -> Option<Url> {
        match &self.engine {
            Some(engine) => engine
                .endpoint()
                .and_then(|value| validate_endpoint(&value).ok()),
            None => self.fixed_endpoint.clone(),
        }
    }

    fn health_ok(&self, endpoint: &Url) -> bool {
        let url = match endpoint.join("health") {
            Ok(url) => url,
            Err(_) => return false,
        };
        let Ok(response) = self.client.get(url).timeout(Duration::from_secs(4)).send() else {
            return false;
        };
        response.status().is_success()
            && response
                .json::<Value>()
                .ok()
                .and_then(|value| {
                    value
                        .pointer("/data/status")
                        .and_then(Value::as_str)
                        .map(|status| status == "ok")
                })
                .unwrap_or(false)
    }

    /// Advances the durable queue by one step. Safe to call periodically: only
    /// one active job is polled and only one queued job is submitted at a time.
    pub fn process_queue_once(&self) -> Result<(), String> {
        let _guard = self
            .worker
            .lock()
            .map_err(|_| "Music worker lock poisoned".to_owned())?;
        if self.jobs.is_none() {
            return Ok(());
        }
        if let Some(job) = self.active_job()? {
            let Some(endpoint) = self.endpoint() else {
                let _ = self.fail_job(
                    job.id,
                    "interrupted",
                    "Движок ACE-Step был остановлен во время генерации. Задание можно повторить.",
                    false,
                );
                return Ok(());
            };
            self.poll_job(&job, &endpoint);
            return Ok(());
        }
        let Some(endpoint) = self.endpoint() else {
            return Ok(());
        };
        if !self.health_ok(&endpoint) {
            return Ok(());
        }
        if let Some(job) = self.next_queued_job()? {
            self.submit_job(&job, &endpoint);
        }
        Ok(())
    }

    fn active_job(&self) -> Result<Option<MusicJobView>, String> {
        let id = {
            let connection = self.jobs()?;
            let connection = connection
                .lock()
                .map_err(|_| "Music queue lock poisoned".to_owned())?;
            connection
                .query_row(
                    "SELECT id FROM music_jobs WHERE status IN ('submitting','running') ORDER BY id LIMIT 1",
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .optional()
                .map_err(|error| error.to_string())?
        };
        id.map(|id| self.get_job(id)).transpose()
    }

    fn next_queued_job(&self) -> Result<Option<MusicJobView>, String> {
        let id = {
            let connection = self.jobs()?;
            let connection = connection
                .lock()
                .map_err(|_| "Music queue lock poisoned".to_owned())?;
            connection
                .query_row(
                    "SELECT id FROM music_jobs WHERE status='queued' ORDER BY id LIMIT 1",
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .optional()
                .map_err(|error| error.to_string())?
        };
        id.map(|id| self.get_job(id)).transpose()
    }

    fn build_payload(&self, request: &MusicRequest) -> Result<Value, String> {
        let task_type = match request.kind.as_str() {
            "song" | "instrumental" => "text2music",
            "cover" => "cover",
            "repaint" | "continue" => "repaint",
            _ => return Err("Неподдерживаемый музыкальный режим.".to_owned()),
        };
        let mut payload = json!({
            "task_type": task_type,
            "prompt": request.prompt,
            "lyrics": request.lyrics,
            "thinking": false,
            "vocal_language": request.language,
            "audio_format": "wav",
            "audio_duration": request.duration_seconds,
            "inference_steps": request.steps,
            "use_random_seed": false,
            "seed": request.seed,
            "batch_size": 1,
            "model": "acestep-v15-turbo",
            "lm_model_path": "acestep-5Hz-lm-0.6B",
            "lm_backend": "pt",
            "use_format": false,
            "use_cot_caption": false,
            "use_cot_language": false,
            "use_cot_metas": false,
        });
        if let Some(relative) = &request.source_audio {
            let source = self
                .storage
                .resolve_for_read(Path::new(relative))
                .map_err(|error| format!("Исходный аудиофайл недоступен: {error}"))?;
            let absolute = external_path(&source).to_string_lossy().into_owned();
            let object = payload
                .as_object_mut()
                .ok_or_else(|| "cannot build ACE-Step payload".to_owned())?;
            object.insert("src_audio_path".to_owned(), Value::String(absolute));
            if request.kind == "cover" {
                object.insert(
                    "audio_cover_strength".to_owned(),
                    json!(request.cover_strength.unwrap_or(0.7)),
                );
            } else {
                object.insert(
                    "repainting_start".to_owned(),
                    json!(request.repaint_start_seconds.unwrap_or(0.0)),
                );
                object.insert(
                    "repainting_end".to_owned(),
                    json!(request.repaint_end_seconds.unwrap_or(-1.0)),
                );
                object.insert("chunk_mask_mode".to_owned(), json!("explicit"));
                object.insert("audio_cover_strength".to_owned(), json!(1.0));
            }
        }
        Ok(payload)
    }

    fn submit_job(&self, job: &MusicJobView, endpoint: &Url) {
        let payload = match self.build_payload(&job.parameters) {
            Ok(payload) => payload,
            Err(error) => {
                let _ = self.fail_job(job.id, "invalid_request", &error, false);
                return;
            }
        };
        let Ok(url) = endpoint.join("release_task") else {
            let _ = self.fail_job(
                job.id,
                "engine_unavailable",
                "Некорректный локальный адрес ACE-Step.",
                false,
            );
            return;
        };
        let source_path = match &job.parameters.source_audio {
            Some(relative) => match self.storage.resolve_for_read(Path::new(relative)) {
                Ok(path) => Some(path),
                Err(error) => {
                    let _ = self.fail_job(
                        job.id,
                        "invalid_request",
                        &format!("Исходный аудиофайл недоступен: {error}"),
                        false,
                    );
                    return;
                }
            },
            None => None,
        };
        let response = if let Some(source) = source_path {
            match multipart_music_request(&payload, &source) {
                Ok(form) => self.client.post(url).multipart(form).send(),
                Err(error) => {
                    let _ = self.fail_job(job.id, "invalid_request", &error, false);
                    return;
                }
            }
        } else {
            self.client.post(url).json(&payload).send()
        };
        match response {
            Ok(response) => {
                let status = response.status();
                let text = response.text().unwrap_or_default();
                if status.as_u16() == 429 {
                    return;
                }
                if !status.is_success() {
                    let message = extract_api_error(&text);
                    let (code, friendly) = classify_error(&message);
                    let _ = self.fail_job(job.id, &code, &friendly, false);
                    return;
                }
                let value: Value = match serde_json::from_str(&text) {
                    Ok(value) => value,
                    Err(_) => {
                        let _ = self.fail_job(
                            job.id,
                            "invalid_response",
                            "ACE-Step вернул некорректный ответ при постановке задания.",
                            false,
                        );
                        return;
                    }
                };
                let task_id = value
                    .pointer("/data/task_id")
                    .and_then(Value::as_str)
                    .filter(|value| !value.is_empty() && value.len() <= 128)
                    .map(str::to_owned);
                let Some(task_id) = task_id else {
                    let message = value
                        .get("error")
                        .map(error_value_text)
                        .unwrap_or_else(|| "ACE-Step не вернул идентификатор задания.".to_owned());
                    let (code, friendly) = classify_error(&message);
                    let _ = self.fail_job(job.id, &code, &friendly, false);
                    return;
                };
                if let Ok(connection) = self.jobs() {
                    if let Ok(connection) = connection.lock() {
                        let now = now_ms();
                        let _ = connection.execute(
                            "UPDATE music_jobs SET status='running',engine_task_id=?,error=NULL,error_code=NULL, \
                             missing_checks=0,started_at_unix_ms=COALESCE(started_at_unix_ms,?),updated_at_unix_ms=? \
                             WHERE id=? AND status='queued'",
                            params![task_id, now, now, job.id],
                        );
                    }
                }
            }
            Err(error) => {
                if error.is_connect() || error.is_timeout() && !error.is_request() {
                    // The server may still be starting. Do not send twice.
                    return;
                }
                let _ = self.fail_job(
                    job.id,
                    "engine_unavailable",
                    &format!("Локальный ACE-Step не принял задание: {error}"),
                    false,
                );
            }
        }
    }

    fn poll_job(&self, job: &MusicJobView, endpoint: &Url) {
        if let Some(started) = job.started_at_unix_ms {
            if now_ms() - started > job.parameters.timeout_seconds.saturating_mul(1000) {
                let _ = self.fail_job(
                    job.id,
                    "timeout",
                    "Генерация превысила лимит 15 минут и была остановлена. Уменьшите длительность или число шагов.",
                    true,
                );
                return;
            }
        }
        let Some(task_id) = job_task_id(self, job.id).ok().flatten() else {
            let _ = self.fail_job(
                job.id,
                "engine_lost",
                "У задания нет идентификатора ACE-Step. Повторите его из истории.",
                false,
            );
            return;
        };
        let Ok(url) = endpoint.join("query_result") else {
            return;
        };
        let response = self
            .client
            .post(url)
            .json(&json!({"task_id_list": [task_id]}))
            .send();
        let Ok(response) = response else {
            return;
        };
        if !response.status().is_success() {
            return;
        }
        let Ok(value) = response.json::<Value>() else {
            return;
        };
        let entries = value
            .get("data")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let Some(entry) = entries
            .iter()
            .find(|entry| entry.get("task_id").and_then(Value::as_str) == Some(task_id.as_str()))
        else {
            let misses = self.increment_missing_checks(job.id) + 1;
            if misses >= 3 {
                let _ = self.fail_job(
                    job.id,
                    "engine_lost",
                    "ACE-Step не нашёл задание после перезапуска сервера. Повторите его из истории.",
                    false,
                );
            }
            return;
        };
        let _ = self.clear_missing_checks(job.id);
        let task_status = entry.get("status").and_then(status_code).unwrap_or(0);
        if task_status == 2 {
            let message = entry
                .get("error")
                .map(error_value_text)
                .or_else(|| entry.get("result").map(error_value_text))
                .unwrap_or_else(|| "ACE-Step сообщил об ошибке генерации.".to_owned());
            let (code, friendly) = classify_error(&message);
            let _ = self.fail_job(job.id, &code, &friendly, false);
            return;
        }
        if task_status != 1 {
            return;
        }
        let result_value = match entry.get("result") {
            Some(Value::String(text)) => {
                serde_json::from_str::<Value>(text.trim()).unwrap_or(Value::Null)
            }
            Some(value) => value.clone(),
            None => Value::Null,
        };
        let items: Vec<Value> = match &result_value {
            Value::Array(items) => items.clone(),
            Value::Object(_) => vec![result_value.clone()],
            _ => Vec::new(),
        };
        let mut failed_message = None;
        let mut file_url = None;
        let mut metadata = None;
        for item in &items {
            let status = item.get("status").and_then(status_code).unwrap_or(1);
            if status == 2 {
                failed_message = Some(
                    item.get("error")
                        .map(error_value_text)
                        .unwrap_or_else(|| "ACE-Step не смог сгенерировать аудио.".to_owned()),
                );
                break;
            }
            if let Some(file) = item
                .get("file")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
            {
                file_url = Some(file.to_owned());
                metadata = Some(item.clone());
                break;
            }
        }
        if let Some(message) = failed_message {
            let (code, friendly) = classify_error(&message);
            let _ = self.fail_job(job.id, &code, &friendly, false);
            return;
        }
        let Some(file_url) = file_url else {
            return;
        };
        match self.download_result(job, endpoint, &file_url, metadata.unwrap_or(Value::Null)) {
            Ok(()) => {}
            Err((code, message)) => {
                let _ = self.fail_job(job.id, &code, &message, false);
            }
        }
    }

    fn download_result(
        &self,
        job: &MusicJobView,
        endpoint: &Url,
        file: &str,
        metadata: Value,
    ) -> Result<(), (String, String)> {
        let url =
            audio_url(endpoint, file).map_err(|error| ("invalid_result".to_owned(), error))?;
        let response = self
            .client
            .get(url)
            .timeout(DOWNLOAD_TIMEOUT)
            .send()
            .map_err(|error| {
                (
                    "engine_unavailable".to_owned(),
                    format!("Не удалось скачать WAV от ACE-Step: {error}"),
                )
            })?;
        if !response.status().is_success() {
            return Err((
                "invalid_result".to_owned(),
                format!(
                    "ACE-Step вернул HTTP {} при скачивании WAV.",
                    response.status().as_u16()
                ),
            ));
        }
        if response
            .content_length()
            .is_some_and(|length| length > MAX_OUTPUT_BYTES)
        {
            return Err((
                "output_too_large".to_owned(),
                "Результат ACE-Step превышает лимит 512 МБ.".to_owned(),
            ));
        }
        let relative_wav = format!("media/music/jobs/{}/source.wav", job.id);
        let final_path = self
            .storage
            .resolve_for_write(Path::new(&relative_wav))
            .map_err(|error| ("storage_error".to_owned(), error.to_string()))?;
        let directory = final_path.parent().ok_or_else(|| {
            (
                "storage_error".to_owned(),
                "Нет каталога результата.".to_owned(),
            )
        })?;
        fs::create_dir_all(directory)
            .map_err(|error| ("storage_error".to_owned(), error.to_string()))?;
        let part_path = directory.join(format!(".source-{}.part", now_ms()));
        let write_result = (|| -> Result<u64, String> {
            let mut file = File::create(&part_path).map_err(|error| error.to_string())?;
            let mut limited = response.take(MAX_OUTPUT_BYTES + 1);
            let bytes =
                std::io::copy(&mut limited, &mut file).map_err(|error| error.to_string())?;
            file.flush().map_err(|error| error.to_string())?;
            Ok(bytes)
        })();
        let bytes = match write_result {
            Ok(bytes) if bytes > MAX_OUTPUT_BYTES => {
                let _ = fs::remove_file(&part_path);
                return Err((
                    "output_too_large".to_owned(),
                    "Результат ACE-Step превышает лимит 512 МБ.".to_owned(),
                ));
            }
            Ok(bytes) if bytes >= 44 => bytes,
            Ok(_) => {
                let _ = fs::remove_file(&part_path);
                return Err((
                    "invalid_audio".to_owned(),
                    "ACE-Step вернул пустой или слишком короткий WAV.".to_owned(),
                ));
            }
            Err(error) => {
                let _ = fs::remove_file(&part_path);
                return Err(("storage_error".to_owned(), error));
            }
        };
        let mut header = [0u8; 12];
        let header_ok = File::open(&part_path)
            .and_then(|mut file| file.read_exact(&mut header))
            .is_ok()
            && &header[0..4] == b"RIFF"
            && &header[8..12] == b"WAVE";
        if !header_ok {
            let _ = fs::remove_file(&part_path);
            return Err((
                "invalid_audio".to_owned(),
                "ACE-Step вернул файл, который не является WAV RIFF/WAVE.".to_owned(),
            ));
        }
        if final_path.exists() {
            let _ = fs::remove_file(&final_path);
        }
        fs::rename(&part_path, &final_path).map_err(|error| {
            (
                "storage_error".to_owned(),
                format!("Не удалось сохранить WAV: {error}"),
            )
        })?;
        let sha256 =
            sha256_file(&final_path).map_err(|error| ("storage_error".to_owned(), error))?;
        let outputs = json!({
            "wav": {
                "relative_path": relative_wav,
                "bytes": bytes,
                "sha256": sha256,
                "decode_format": "wav",
            },
            "exports": [],
        });
        let payload = self
            .build_payload(&job.parameters)
            .unwrap_or_else(|_| json!({}));
        let provenance = provenance(job, &payload, &metadata, &relative_wav, &sha256);
        let connection = self
            .jobs()
            .map_err(|error| ("storage_error".to_owned(), error))?
            .lock()
            .map_err(|_| {
                (
                    "storage_error".to_owned(),
                    "Music queue lock poisoned".to_owned(),
                )
            })?;
        let now = now_ms();
        connection
            .execute(
                "UPDATE music_jobs SET status='completed',outputs_json=?,provenance_json=?,error=NULL, \
                 error_code=NULL,finished_at_unix_ms=?,updated_at_unix_ms=? WHERE id=?",
                params![outputs.to_string(), provenance.to_string(), now, now, job.id],
            )
            .map_err(|error| ("storage_error".to_owned(), error.to_string()))?;
        Ok(())
    }

    /// Exports the completed WAV through FFmpeg and stores a verified copy.
    pub fn export_job(&self, id: i64, format: &str) -> Result<MusicJobView, String> {
        let _guard = self
            .export_lock
            .lock()
            .map_err(|_| "Music export lock poisoned".to_owned())?;
        let job = self.get_job(id)?;
        if job.status != "completed" {
            return Err("Экспорт возможен только для завершённого задания.".to_owned());
        }
        let format = format.trim().to_ascii_lowercase();
        if !matches!(format.as_str(), "mp3" | "ogg" | "flac" | "wav") {
            return Err("Формат экспорта должен быть MP3, OGG, FLAC или WAV.".to_owned());
        }
        let outputs = job
            .outputs
            .clone()
            .ok_or_else(|| "У задания нет сохранённых артефактов.".to_owned())?;
        let wav_relative = outputs
            .pointer("/wav/relative_path")
            .and_then(Value::as_str)
            .ok_or_else(|| "Исходный WAV задания не найден.".to_owned())?
            .to_owned();
        let source = self
            .storage
            .resolve_for_read(Path::new(&wav_relative))
            .map_err(|error| format!("Исходный WAV недоступен: {error}"))?;
        if !source.is_file() {
            return Err("Исходный WAV был удалён с диска.".to_owned());
        }
        let exports = outputs
            .get("exports")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let destination_relative = format!(
            "media/music/exports/job-{id}-{}.{}",
            exports.len() + 1,
            format
        );
        let title = format!("UAW — {}", job.label);
        let source_media_relative = wav_relative
            .strip_prefix("media/")
            .ok_or_else(|| "Исходный WAV находится вне медиахранилища UAW.".to_owned())?;
        let destination_media_relative = destination_relative
            .strip_prefix("media/")
            .ok_or_else(|| "Каталог экспорта находится вне медиахранилища UAW.".to_owned())?;
        let result = self.ffmpeg.export_audio(
            source_media_relative,
            destination_media_relative,
            &format,
            Some(&title),
        )?;
        let exported_path = self
            .storage
            .resolve_for_read(Path::new(&destination_relative))
            .map_err(|error| error.to_string())?;
        let bytes = fs::metadata(&exported_path)
            .map_err(|error| error.to_string())?
            .len();
        if result.get("decode_verified").and_then(Value::as_bool) != Some(true) {
            return Err("FFmpeg не подтвердил декодирование экспортированного файла.".to_owned());
        }
        let artifact = json!({
            "format": format,
            "relative_path": destination_relative,
            "bytes": bytes,
            "sha256": sha256_file(&exported_path)?,
            "decode_verified": true,
            "created_at_unix_ms": now_ms(),
        });
        let mut updated_outputs = outputs;
        let next_exports = updated_outputs
            .get_mut("exports")
            .and_then(Value::as_array_mut)
            .ok_or_else(|| "Структура артефактов задания повреждена.".to_owned())?;
        next_exports.push(artifact);
        let connection = self.jobs()?;
        let connection = connection
            .lock()
            .map_err(|_| "Music queue lock poisoned".to_owned())?;
        connection
            .execute(
                "UPDATE music_jobs SET outputs_json=?,updated_at_unix_ms=? WHERE id=?",
                params![updated_outputs.to_string(), now_ms(), id],
            )
            .map_err(|error| error.to_string())?;
        drop(connection);
        self.get_job(id)
    }

    fn fail_job(
        &self,
        id: i64,
        code: &str,
        error: &str,
        interrupt_engine: bool,
    ) -> Result<(), String> {
        let message = clean_error(error);
        {
            let connection = self.jobs()?;
            let connection = connection
                .lock()
                .map_err(|_| "Music queue lock poisoned".to_owned())?;
            let now = now_ms();
            connection
                .execute(
                    "UPDATE music_jobs SET status='failed',error=?,error_code=?, \
                     finished_at_unix_ms=?,updated_at_unix_ms=? WHERE id=? AND status IN ('queued','submitting','running')",
                    params![message, code, now, now, id],
                )
                .map_err(|error| error.to_string())?;
        }
        if interrupt_engine {
            if let Some(engine) = &self.engine {
                let _ = engine.interrupt();
            }
        }
        Ok(())
    }

    fn increment_missing_checks(&self, id: i64) -> i64 {
        let Ok(connection) = self.jobs() else {
            return 0;
        };
        let Ok(connection) = connection.lock() else {
            return 0;
        };
        let current: i64 = connection
            .query_row(
                "SELECT missing_checks FROM music_jobs WHERE id=?1",
                params![id],
                |row| row.get(0),
            )
            .unwrap_or(0);
        let _ = connection.execute(
            "UPDATE music_jobs SET missing_checks=?,updated_at_unix_ms=? WHERE id=?",
            params![current + 1, now_ms(), id],
        );
        current
    }

    fn clear_missing_checks(&self, id: i64) -> Result<(), String> {
        let connection = self.jobs()?;
        let connection = connection
            .lock()
            .map_err(|_| "Music queue lock poisoned".to_owned())?;
        connection
            .execute(
                "UPDATE music_jobs SET missing_checks=0,updated_at_unix_ms=? WHERE id=? AND missing_checks<>0",
                params![now_ms(), id],
            )
            .map_err(|error| error.to_string())?;
        Ok(())
    }

    fn jobs(&self) -> Result<&Mutex<Connection>, String> {
        self.jobs
            .as_ref()
            .ok_or_else(|| "Music queue storage is not configured".to_owned())
    }
}

fn job_task_id(service: &MusicService, id: i64) -> Result<Option<String>, String> {
    let connection = service.jobs()?;
    let connection = connection
        .lock()
        .map_err(|_| "Music queue lock poisoned".to_owned())?;
    connection
        .query_row(
            "SELECT engine_task_id FROM music_jobs WHERE id=?1",
            params![id],
            |row| row.get::<_, Option<String>>(0),
        )
        .map_err(|error| error.to_string())
}

fn empty_request() -> MusicRequest {
    MusicRequest {
        kind: "song".to_owned(),
        prompt: String::new(),
        lyrics: String::new(),
        duration_seconds: 30.0,
        language: "en".to_owned(),
        seed: 0,
        steps: 8,
        cover_strength: None,
        repaint_start_seconds: None,
        repaint_end_seconds: None,
        source_audio: None,
        rights_confirmed: false,
        timeout_seconds: MAX_JOB_SECONDS,
    }
}

fn label_for(request: &MusicRequest) -> String {
    let prefix = match request.kind.as_str() {
        "song" => "Песня",
        "instrumental" => "Инструментал",
        "cover" => "Cover",
        "repaint" => "Repaint",
        "continue" => "Продолжение",
        _ => "Музыка",
    };
    let summary: String = request
        .prompt
        .chars()
        .take(72)
        .collect::<String>()
        .replace(['\r', '\n', '\t'], " ");
    let label = if summary.trim().is_empty() {
        prefix.to_owned()
    } else {
        format!("{prefix}: {}", summary.trim())
    };
    label.chars().take(120).collect()
}

fn normalize_music_relative(value: &str) -> Result<String, String> {
    if value.contains('\0') {
        return Err("Путь к аудио содержит недопустимый символ.".to_owned());
    }
    let path = Path::new(value.trim());
    if path.is_absolute() {
        return Err(
            "Исходное аудио должно быть импортировано в локальное хранилище UAW.".to_owned(),
        );
    }
    let mut clean = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => clean.push(part),
            Component::CurDir => {}
            _ => return Err("Переход по родительским каталогам запрещён.".to_owned()),
        }
    }
    let slash = clean.to_string_lossy().replace('\\', "/");
    if !slash.starts_with("media/music/") {
        return Err("Исходное аудио должно находиться в media/music UAW.".to_owned());
    }
    Ok(slash)
}

fn audio_url(endpoint: &Url, file: &str) -> Result<Url, String> {
    let url = endpoint
        .join(file)
        .map_err(|error| format!("ACE-Step вернул некорректный адрес результата: {error}"))?;
    if url.origin() != endpoint.origin() || url.path() != "/v1/audio" {
        return Err("ACE-Step вернул адрес результата вне локального API.".to_owned());
    }
    Ok(url)
}

fn multipart_music_request(payload: &Value, source: &Path) -> Result<Form, String> {
    let object = payload
        .as_object()
        .ok_or_else(|| "Некорректный запрос ACE-Step.".to_owned())?;
    let mut form = Form::new();
    for (key, value) in object {
        if key == "src_audio_path" || value.is_null() {
            continue;
        }
        let text = match value {
            Value::String(value) => value.clone(),
            other => other.to_string(),
        };
        form = form.text(key.clone(), text);
    }
    let filename = source
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("source.wav")
        .to_owned();
    let part = Part::file(source)
        .map_err(|error| format!("Не удалось прочитать исходный аудиофайл: {error}"))?
        .file_name(filename);
    Ok(form.part("ctx_audio", part))
}

fn extract_api_error(body: &str) -> String {
    serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|value| {
            value
                .get("error")
                .map(error_value_text)
                .or_else(|| value.get("detail").map(error_value_text))
        })
        .unwrap_or_else(|| body.chars().take(600).collect())
}

fn error_value_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn status_code(value: &Value) -> Option<i64> {
    value.as_i64().or_else(|| {
        value
            .as_str()
            .and_then(|text| text.trim().parse::<i64>().ok())
    })
}

fn classify_error(message: &str) -> (String, String) {
    let lower = message.to_ascii_lowercase();
    let display = clean_error(message);
    if lower.contains("out of memory")
        || lower.contains("outofmemory")
        || lower.contains("cudaerrormemoryallocation")
        || lower.contains("cudnn_status_alloc_failed")
        || lower.contains("bad_alloc")
        || (lower.contains("cuda") && lower.contains("oom"))
    {
        return (
            "insufficient_vram".to_owned(),
            format!(
                "Недостаточно видеопамяти для генерации. Уменьшите длительность или закройте другие GPU-программы. Движок сообщил: {display}"
            ),
        );
    }
    if lower.contains("no space left") || lower.contains("not enough space") {
        return (
            "insufficient_disk".to_owned(),
            format!("Недостаточно места на диске для результата. Движок сообщил: {display}"),
        );
    }
    if lower.contains("timed out") || lower.contains("timeout") {
        return (
            "timeout".to_owned(),
            format!("Локальный движок превысил лимит времени: {display}"),
        );
    }
    if lower.contains("no such file") || lower.contains("not found") {
        return (
            "invalid_request".to_owned(),
            format!("ACE-Step не принял параметры задания: {display}"),
        );
    }
    (
        "engine_error".to_owned(),
        format!("ACE-Step завершил задание с ошибкой: {display}"),
    )
}

fn clean_error(message: &str) -> String {
    message
        .chars()
        .filter(|character| !character.is_control() || *character == '\n' || *character == '\t')
        .take(900)
        .collect::<String>()
        .trim()
        .to_owned()
}

fn provenance(
    job: &MusicJobView,
    payload: &Value,
    metadata: &Value,
    relative_wav: &str,
    sha256: &str,
) -> Value {
    let task_type = payload.get("task_type").and_then(Value::as_str).unwrap_or(
        match job.parameters.kind.as_str() {
            "cover" => "cover",
            "repaint" | "continue" => "repaint",
            _ => "text2music",
        },
    );
    json!({
        "engine": ACE_STEP_ENGINE,
        "engine_version": ACE_STEP_VERSION,
        "engine_commit": ACE_STEP_COMMIT,
        "model_profile": ACE_STEP_PROFILE,
        "dit_model": metadata.get("dit_model").and_then(Value::as_str).unwrap_or("acestep-v15-turbo"),
        "dit_repo": ACE_STEP_MODEL_REPO,
        "dit_revision": ACE_STEP_MODEL_REVISION,
        "lm_model": metadata.get("lm_model").and_then(Value::as_str).unwrap_or("acestep-5Hz-lm-0.6B"),
        "lm_repo": ACE_STEP_LM_REPO,
        "lm_revision": ACE_STEP_LM_REVISION,
        "license": ACE_STEP_LICENSE,
        "task_type": task_type,
        "seed": job.parameters.seed,
        "seed_value": metadata.get("seed_value").cloned().unwrap_or(Value::Null),
        "steps": job.parameters.steps,
        "duration_seconds": job.parameters.duration_seconds,
        "language": job.parameters.language,
        "source_audio": job.parameters.source_audio,
        "source_audio_note": "path is relative to the UAW storage root; the uploaded source was supplied by the user",
        "rights_confirmed": job.parameters.rights_confirmed,
        "cover_strength": job.parameters.cover_strength,
        "repaint_start_seconds": job.parameters.repaint_start_seconds,
        "repaint_end_seconds": job.parameters.repaint_end_seconds,
        "metas": metadata.get("metas").cloned().unwrap_or(Value::Null),
        "generation_info": metadata.get("generation_info").cloned().unwrap_or(Value::Null),
        "output_format": "wav",
        "wav_sha256": sha256,
        "wav_relative_path": relative_wav,
        "local_only": true,
        "user_publishes_manually": true,
    })
}

fn validate_endpoint(value: &str) -> Result<Url, String> {
    let url =
        Url::parse(value.trim()).map_err(|error| format!("invalid ACE-Step endpoint: {error}"))?;
    if url.scheme() != "http"
        || url.username() != ""
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("ACE-Step endpoint must be a plain loopback HTTP URL".to_owned());
    }
    let host_ok = match url.host_str() {
        Some(host) => {
            let unbracketed = host.trim_start_matches('[').trim_end_matches(']');
            unbracketed == "127.0.0.1"
                || unbracketed == "::1"
                || host.eq_ignore_ascii_case("localhost")
        }
        None => false,
    };
    if !host_ok {
        return Err("ACE-Step endpoint must stay on loopback".to_owned());
    }
    Ok(url)
}

fn external_status(endpoint: Option<&Url>) -> MusicEngineStatus {
    match endpoint {
        Some(endpoint) => MusicEngineStatus {
            id: "acestep".to_owned(),
            lifecycle: crate::engine_supervisor::EngineLifecycle::Running,
            installed: true,
            executable: None,
            endpoint: Some(endpoint.as_str().trim_end_matches('/').to_owned()),
            pid: None,
            started_at_unix_ms: None,
            detail: "Внешний локальный ACE-Step API".to_owned(),
            log_tail: Vec::new(),
            home: None,
            model_profile: ACE_STEP_PROFILE.to_owned(),
            model_license: ACE_STEP_LICENSE.to_owned(),
        },
        None => MusicEngineStatus {
            id: "acestep".to_owned(),
            lifecycle: crate::engine_supervisor::EngineLifecycle::NotInstalled,
            installed: false,
            executable: None,
            endpoint: None,
            pid: None,
            started_at_unix_ms: None,
            detail: "ACE-Step 1.5 не подключён".to_owned(),
            log_tail: Vec::new(),
            home: None,
            model_profile: ACE_STEP_PROFILE.to_owned(),
            model_license: ACE_STEP_LICENSE.to_owned(),
        },
    }
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file = File::open(path).map_err(|error| error.to_string())?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer).map_err(|error| error.to_string())?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    let digest = hasher.finalize();
    Ok(digest.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn random_u32() -> u32 {
    let mut bytes = [0u8; 4];
    if getrandom::fill(&mut bytes).is_ok() {
        u32::from_le_bytes(bytes)
    } else {
        (now_ms() as u32) ^ 0x9e37_79b9
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(windows)]
fn available_disk_bytes(path: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut available = 0u64;
    let mut total = 0u64;
    let mut free = 0u64;
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut available, &mut total, &mut free) };
    if ok == 0 {
        None
    } else {
        Some(free)
    }
}

#[cfg(not(windows))]
fn available_disk_bytes(_path: &Path) -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    use std::thread;
    use tempfile::tempdir;

    #[derive(Clone)]
    struct FakeReply {
        status: u16,
        content_type: &'static str,
        body: Vec<u8>,
    }

    fn json_reply(value: Value) -> FakeReply {
        FakeReply {
            status: 200,
            content_type: "application/json",
            body: value.to_string().into_bytes(),
        }
    }

    fn spawn_fake_server(
        expected: usize,
        handler: impl Fn(usize, &str, &Value) -> FakeReply + Send + Sync + 'static,
    ) -> (Url, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            for index in 0..expected {
                let (stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request_line = String::new();
                reader.read_line(&mut request_line).unwrap();
                let mut content_length = 0usize;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" || line.is_empty() {
                        break;
                    }
                    if let Some(value) = line.strip_prefix("Content-Length:") {
                        content_length = value.trim().parse().unwrap_or(0);
                        let _ = value;
                    } else if let Some(value) = line.strip_prefix("content-length:") {
                        content_length = value.trim().parse().unwrap_or(0);
                    }
                }
                let mut body = vec![0u8; content_length];
                if content_length > 0 {
                    reader.read_exact(&mut body).unwrap();
                }
                let path = request_line
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("/")
                    .to_owned();
                let body_value: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                let reply = handler(index, &path, &body_value);
                let mut stream = stream;
                write!(
                    stream,
                    "HTTP/1.1 {} OK\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    reply.status,
                    reply.content_type,
                    reply.body.len()
                )
                .unwrap();
                stream.write_all(&reply.body).unwrap();
            }
        });
        (
            validate_endpoint(&format!("http://{address}")).unwrap(),
            handle,
        )
    }

    fn wav_bytes() -> Vec<u8> {
        let mut bytes = vec![0u8; 44];
        bytes[0..4].copy_from_slice(b"RIFF");
        bytes[4..8].copy_from_slice(&36u32.to_le_bytes());
        bytes[8..12].copy_from_slice(b"WAVE");
        bytes[12..16].copy_from_slice(b"fmt ");
        bytes[16..20].copy_from_slice(&16u32.to_le_bytes());
        bytes[20..22].copy_from_slice(&1u16.to_le_bytes());
        bytes[22..24].copy_from_slice(&1u16.to_le_bytes());
        bytes[24..28].copy_from_slice(&8000u32.to_le_bytes());
        bytes[28..32].copy_from_slice(&16000u32.to_le_bytes());
        bytes[32..34].copy_from_slice(&2u16.to_le_bytes());
        bytes[34..36].copy_from_slice(&16u16.to_le_bytes());
        bytes[36..40].copy_from_slice(b"data");
        bytes[40..44].copy_from_slice(&0u32.to_le_bytes());
        bytes
    }

    fn song_input(description: &str) -> MusicCreateInput {
        MusicCreateInput {
            kind: "song".to_owned(),
            description: description.to_owned(),
            lyrics: Some("la la".to_owned()),
            duration_seconds: Some(12.0),
            language: Some("en".to_owned()),
            seed: Some(42),
            steps: Some(4),
            cover_strength: None,
            repaint_start_seconds: None,
            repaint_end_seconds: None,
            source_audio: None,
            rights_confirmed: None,
        }
    }

    #[test]
    fn source_upload_uses_multipart_ctx_audio() {
        let directory = tempdir().unwrap();
        let root = directory.path().join("data");
        let original = directory.path().join("voice.wav");
        let wav = wav_bytes();
        fs::write(&original, &wav).unwrap();
        let service = MusicService::with_storage_unchecked_resources(None, &root).unwrap();
        let imported = service.import_audio(original.to_str().unwrap()).unwrap();
        let mut input = song_input("cover upload");
        input.kind = "cover".to_owned();
        input.source_audio = Some(imported.relative_path.clone());
        input.rights_confirmed = Some(true);
        let job = service.enqueue_job(input).unwrap();
        let payload = service.build_payload(&job.parameters).unwrap();
        let source = root.join(&imported.relative_path);

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request_line = String::new();
            reader.read_line(&mut request_line).unwrap();
            let mut content_length = 0usize;
            let mut content_type = String::new();
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" || line.is_empty() {
                    break;
                }
                let lower = line.to_ascii_lowercase();
                let value = line
                    .split_once(':')
                    .map(|(_, value)| value.trim())
                    .unwrap_or("");
                if lower.starts_with("content-length:") {
                    content_length = value.parse().unwrap_or(0);
                }
                if lower.starts_with("content-type:") {
                    content_type = value.to_owned();
                }
            }
            let mut body = vec![0u8; content_length];
            reader.read_exact(&mut body).unwrap();
            let mut stream = stream;
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
            )
            .unwrap();
            (content_type, body)
        });

        let form = multipart_music_request(&payload, &source).unwrap();
        let client = Client::builder().no_proxy().build().unwrap();
        let response = client
            .post(format!("http://{address}/release_task"))
            .multipart(form)
            .send()
            .unwrap();
        assert!(response.status().is_success());
        let (content_type, body) = handle.join().unwrap();
        assert!(
            content_type.starts_with("multipart/form-data"),
            "{content_type}"
        );
        assert!(body
            .windows(b"name=\"ctx_audio\"".len())
            .any(|part| part == b"name=\"ctx_audio\""));
        assert!(body
            .windows(b"name=\"task_type\"".len())
            .any(|part| part == b"name=\"task_type\""));
        assert!(body.windows(wav.len()).any(|part| part == wav.as_slice()));
        assert!(!body
            .windows(b"src_audio_path".len())
            .any(|part| part == b"src_audio_path"));
    }

    #[test]
    fn request_validation_rejects_unsupported_modes_and_missing_source_rights() {
        let directory = tempdir().unwrap();
        let service =
            MusicService::with_storage_unchecked_resources(None, directory.path()).unwrap();
        let mut vocal = song_input("vocals only");
        vocal.kind = "vocal_to_bgm".to_owned();
        let error = service.enqueue_job(vocal).unwrap_err();
        assert!(error.contains("vocal-to-BGM"), "{error}");

        let mut cover = song_input("jazz cover");
        cover.kind = "cover".to_owned();
        let error = service.enqueue_job(cover).unwrap_err();
        assert!(error.contains("право"), "{error}");

        let mut cover = song_input("jazz cover");
        cover.kind = "cover".to_owned();
        cover.rights_confirmed = Some(true);
        cover.source_audio = Some("../secret.wav".to_owned());
        let error = service.enqueue_job(cover).unwrap_err();
        assert!(
            error.contains("родительским") || error.contains("Исходный"),
            "{error}"
        );

        let mut too_long = song_input("long");
        too_long.duration_seconds = Some(301.0);
        assert!(service.enqueue_job(too_long).unwrap_err().contains("300"));
    }

    #[test]
    fn cover_repaint_and_continue_build_separate_documented_contracts() {
        let directory = tempdir().unwrap();
        let root = directory.path().join("data");
        let source = directory.path().join("voice.wav");
        fs::write(&source, wav_bytes()).unwrap();
        let service = MusicService::with_storage_unchecked_resources(None, &root).unwrap();
        let imported = service.import_audio(source.to_str().unwrap()).unwrap();
        let mut base = song_input("warm arrangement");
        base.kind = "cover".to_owned();
        base.source_audio = Some(imported.relative_path.clone());
        base.rights_confirmed = Some(true);
        base.cover_strength = Some(0.65);
        let cover = service.enqueue_job(base.clone()).unwrap();
        let cover_payload = service.build_payload(&cover.parameters).unwrap();
        assert_eq!(
            cover_payload.pointer("/task_type").and_then(Value::as_str),
            Some("cover")
        );
        assert_eq!(
            cover_payload
                .pointer("/audio_cover_strength")
                .and_then(Value::as_f64),
            Some(0.65)
        );
        let source_path = cover_payload
            .pointer("/src_audio_path")
            .and_then(Value::as_str)
            .unwrap_or_default();
        assert!(source_path.ends_with(".wav"));
        assert!(Path::new(source_path).is_file());
        assert!(source_path.contains("media"));
        assert!(
            !source_path.ends_with("voice.wav"),
            "the imported copy must be used"
        );
        assert!(cover.parameters.rights_confirmed);

        let mut repaint = base.clone();
        repaint.kind = "repaint".to_owned();
        repaint.repaint_start_seconds = Some(2.0);
        repaint.repaint_end_seconds = Some(5.0);
        let repaint = service.enqueue_job(repaint).unwrap();
        let repaint_payload = service.build_payload(&repaint.parameters).unwrap();
        assert_eq!(
            repaint_payload
                .pointer("/task_type")
                .and_then(Value::as_str),
            Some("repaint")
        );
        assert_eq!(
            repaint_payload
                .pointer("/repainting_start")
                .and_then(Value::as_f64),
            Some(2.0)
        );
        assert_eq!(
            repaint_payload
                .pointer("/repainting_end")
                .and_then(Value::as_f64),
            Some(5.0)
        );
        assert_eq!(
            repaint_payload
                .pointer("/chunk_mask_mode")
                .and_then(Value::as_str),
            Some("explicit")
        );

        let mut continuation = base.clone();
        continuation.kind = "continue".to_owned();
        continuation.repaint_start_seconds = Some(7.0);
        let continuation = service.enqueue_job(continuation).unwrap();
        let continuation_payload = service.build_payload(&continuation.parameters).unwrap();
        assert_eq!(
            continuation_payload
                .pointer("/task_type")
                .and_then(Value::as_str),
            Some("repaint")
        );
        assert_eq!(
            continuation_payload
                .pointer("/repainting_start")
                .and_then(Value::as_f64),
            Some(7.0)
        );
        assert_eq!(
            continuation_payload
                .pointer("/repainting_end")
                .and_then(Value::as_f64),
            Some(-1.0)
        );
    }

    #[test]
    fn queued_song_is_submitted_downloaded_and_reopened_after_restart() {
        let captured = Arc::new(Mutex::new(VecDeque::<Value>::new()));
        let captured_server = Arc::clone(&captured);
        let (endpoint, server) = spawn_fake_server(4, move |index, path, body| match index {
            0 => {
                assert_eq!(path, "/health");
                json_reply(json!({"data": {"status": "ok", "service": "ACE-Step API"}}))
            }
            1 => {
                assert_eq!(path, "/release_task");
                captured_server.lock().unwrap().push_back(body.clone());
                json_reply(json!({"data": {"task_id": "task-1", "status": "queued"}, "code": 200}))
            }
            2 => {
                assert_eq!(path, "/query_result");
                assert_eq!(
                    body.pointer("/task_id_list/0").and_then(Value::as_str),
                    Some("task-1")
                );
                let result = json!([{
                    "file": "/v1/audio?path=task-1.wav",
                    "status": 1,
                    "seed_value": "42",
                    "lm_model": "acestep-5Hz-lm-0.6B",
                    "dit_model": "acestep-v15-turbo",
                    "metas": {"bpm": 120, "duration": 12},
                    "generation_info": "test generation",
                }]);
                json_reply(json!({
                    "data": [{"task_id": "task-1", "status": 1, "result": result.to_string()}],
                    "code": 200
                }))
            }
            _ => {
                assert!(path.starts_with("/v1/audio?path="), "{path}");
                FakeReply {
                    status: 200,
                    content_type: "audio/wav",
                    body: wav_bytes(),
                }
            }
        });
        let directory = tempdir().unwrap();
        let root = directory.path().join("data");
        let service =
            MusicService::with_storage_unchecked_resources(Some(endpoint), &root).unwrap();
        let queued = service
            .enqueue_job(song_input("warm synthwave at night"))
            .unwrap();
        assert_eq!(queued.status, "queued");
        service.process_queue_once().unwrap();
        let running = service.get_job(queued.id).unwrap();
        assert_eq!(running.status, "running");
        service.process_queue_once().unwrap();
        let completed = service.get_job(queued.id).unwrap();
        assert_eq!(completed.status, "completed", "{:?}", completed.error);
        assert_eq!(
            completed
                .outputs
                .as_ref()
                .and_then(|value| value.pointer("/wav/relative_path"))
                .and_then(Value::as_str),
            Some(format!("media/music/jobs/{}/source.wav", queued.id).as_str())
        );
        assert_eq!(
            completed
                .provenance
                .as_ref()
                .and_then(|value| value.pointer("/license"))
                .and_then(Value::as_str),
            Some("MIT")
        );
        assert_eq!(
            completed
                .provenance
                .as_ref()
                .and_then(|value| value.pointer("/seed"))
                .and_then(Value::as_u64),
            Some(42)
        );
        assert_eq!(
            completed
                .provenance
                .as_ref()
                .and_then(|value| value.pointer("/engine_commit"))
                .and_then(Value::as_str),
            Some(ACE_STEP_COMMIT)
        );
        let wav_path = root
            .join("media")
            .join("music")
            .join("jobs")
            .join(queued.id.to_string())
            .join("source.wav");
        assert!(wav_path.is_file());
        assert_eq!(fs::read(&wav_path).unwrap(), wav_bytes());
        let payloads = captured.lock().unwrap();
        assert_eq!(payloads.len(), 1);
        let payload = &payloads[0];
        assert_eq!(
            payload.get("task_type").and_then(Value::as_str),
            Some("text2music")
        );
        assert_eq!(payload.get("seed").and_then(Value::as_u64), Some(42));
        assert_eq!(
            payload.get("audio_format").and_then(Value::as_str),
            Some("wav")
        );
        server.join().unwrap();

        let reopened = MusicService::with_storage_unchecked_resources(None, &root).unwrap();
        let jobs = reopened.list_jobs(10).unwrap();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].status, "completed");
        assert!(jobs[0].provenance.is_some());
        assert!(wav_path.is_file());
    }

    #[test]
    fn cancel_of_queued_job_is_terminal_and_oom_is_classified() {
        let directory = tempdir().unwrap();
        let root = directory.path().join("data");
        let service = MusicService::with_storage_unchecked_resources(None, &root).unwrap();
        let queued = service.enqueue_job(song_input("quiet piano")).unwrap();
        let cancelled = service.cancel_job(queued.id).unwrap();
        assert_eq!(cancelled.status, "cancelled");
        assert_eq!(cancelled.error_code.as_deref(), Some("cancelled"));

        let (endpoint, server) = spawn_fake_server(3, |index, path, _| match index {
            0 => {
                assert_eq!(path, "/health");
                json_reply(json!({"data": {"status": "ok"}}))
            }
            1 => {
                assert_eq!(path, "/release_task");
                json_reply(json!({"data": {"task_id": "task-oom", "status": "queued"}}))
            }
            _ => {
                assert_eq!(path, "/query_result");
                json_reply(json!({"data": [{
                    "task_id": "task-oom",
                    "status": 2,
                    "error": "CUDA out of memory. Tried to allocate 2 GiB"
                }]}))
            }
        });
        let service =
            MusicService::with_storage_unchecked_resources(Some(endpoint), &root).unwrap();
        let job = service.enqueue_job(song_input("orchestra")).unwrap();
        service.process_queue_once().unwrap();
        service.process_queue_once().unwrap();
        let failed = service.get_job(job.id).unwrap();
        assert_eq!(failed.status, "failed");
        assert_eq!(failed.error_code.as_deref(), Some("insufficient_vram"));
        assert!(failed
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("видеопамяти"));
        assert!(failed.outputs.is_none());
        server.join().unwrap();
        let previous = service.get_job(cancelled.id).unwrap();
        assert_eq!(previous.status, "cancelled");
    }

    #[test]
    fn bad_wav_fails_without_replacing_previous_result_and_import_stays_local() {
        let directory = tempdir().unwrap();
        let root = directory.path().join("data");
        let source = directory.path().join("voice.WAV");
        fs::write(&source, wav_bytes()).unwrap();

        let (endpoint, server) = spawn_fake_server(4, |index, path, _| match index {
            0 => json_reply(json!({"data": {"status": "ok"}})),
            1 => json_reply(json!({"data": {"task_id": "task-bad"}})),
            2 => {
                assert_eq!(path, "/query_result");
                let result = json!([{"file": "/v1/audio?path=bad.wav", "status": 1}]);
                json_reply(
                    json!({"data": [{"task_id": "task-bad", "status": 1, "result": result.to_string()}]}),
                )
            }
            _ => FakeReply {
                status: 200,
                content_type: "audio/wav",
                body: b"not a wave file".to_vec(),
            },
        });
        let service =
            MusicService::with_storage_unchecked_resources(Some(endpoint), &root).unwrap();
        let imported = service.import_audio(source.to_str().unwrap()).unwrap();
        assert!(imported.relative_path.starts_with("media/music/inputs/"));
        assert!(root.join(&imported.relative_path).is_file());

        let job = service.enqueue_job(song_input("night drive")).unwrap();
        service.process_queue_once().unwrap();
        service.process_queue_once().unwrap();
        let failed = service.get_job(job.id).unwrap();
        assert_eq!(failed.status, "failed");
        assert_eq!(failed.error_code.as_deref(), Some("invalid_audio"));
        let expected = root
            .join("media")
            .join("music")
            .join("jobs")
            .join(job.id.to_string())
            .join("source.wav");
        assert!(!expected.exists());
        server.join().unwrap();
    }
}
