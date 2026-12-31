//! Свои уже скачанные модели: папки UAW, обнаружение, проверка формата,
//! реестр провенанса и подключение к установленным движкам.
//!
//! Реестр хранится в `metadata/local-models.json`. Пользовательские файлы
//! никогда не удаляются и не изменяются: действия «скрыть» и «убрать из
//! списка» касаются только записей реестра.

use crate::cad::{CAD_INPUT_FORMATS, MAX_INPUT_BYTES};
use crate::ollama_setup;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

pub const REGISTRY_SCHEMA_VERSION: u32 = 1;
pub const REGISTRY_RELATIVE_PATH: &str = "metadata/local-models.json";
pub const MIN_MODEL_BYTES: u64 = 16 * 1024 * 1024;
const MAX_SAFETENSORS_HEADER_BYTES: u64 = 64 * 1024 * 1024;
const MAX_IGNORED_ENTRIES: usize = 512;
const MAX_GGUF_METADATA_BYTES: u64 = 16 * 1024 * 1024;
const MAX_GGUF_STRING_BYTES: u64 = 4 * 1024 * 1024;
const MAX_GGUF_ARRAY_ITEMS: u64 = 16_000_000;

/// Архитектуры GGUF, которые Ollama использует для локального текста и
/// embeddings. Остальные форматы, например CLIP, UMT5, Stable Diffusion или
/// видеомодели, не должны попадать в список текстовых моделей.
const TEXT_GGUF_ARCHITECTURES: &[&str] = &[
    "baichuan",
    "bert",
    "bloom",
    "cohere2",
    "command-r",
    "dbrx",
    "deepseek",
    "deepseek2",
    "deepseek3",
    "deepseekocr",
    "deepseekocr2",
    "distilbert",
    "ernie4_5",
    "ernie4_5_moe",
    "exaone",
    "exaone4",
    "falcon",
    "gemma",
    "gemma2",
    "gemma3",
    "gemma3n",
    "glm4",
    "glm4moe",
    "gpt-oss",
    "gpt2",
    "gptj",
    "gptneox",
    "gptoss",
    "granite",
    "granitehybrid",
    "hunyuan",
    "hunyuan-vl",
    "internlm2",
    "jina-bert-v2",
    "llama",
    "llama4",
    "minicpm",
    "minicpm3",
    "minicpmv",
    "mistral",
    "mixtral",
    "mllama",
    "mpt",
    "nemotron",
    "nomic-bert",
    "nomic-bert-moe",
    "olmo",
    "olmo2",
    "olmo3",
    "phi",
    "phi2",
    "phi3",
    "phi3v",
    "qwen2",
    "qwen2_5vl",
    "qwen25vl",
    "qwen2moe",
    "qwen2vl",
    "qwen3",
    "qwen3moe",
    "qwen3next",
    "qwen3vl",
    "qwen3vlmoe",
    "roberta",
    "smollm",
    "smollm2",
    "smollm3",
    "starcoder",
    "starcoder2",
];

pub const IMAGE_CUSTOM_PREFIX: &str = "custom-image-";
pub const VIDEO_CUSTOM_ID: &str = "custom-video-wan22-ti2v-5b-fp16";
pub const MUSIC_CUSTOM_ID: &str = "custom-music-acestep-v15-turbo";
pub const TEXT_DIR: &str = "models/ollama";

/// Профиль ACE-Step 1.5, который поддерживает закреплённый API-сервер.
pub const MUSIC_PROFILE_DIRS: &[(&str, &str)] = &[
    ("acestep-v15-turbo", "Основная модель ACE-Step 1.5 turbo"),
    ("vae", "VAE ACE-Step"),
    (
        "Qwen3-Embedding-0.6B",
        "Текстовый энкодер Qwen3-Embedding-0.6B",
    ),
    ("acestep-5Hz-lm-0.6B", "Языковая модель acestep-5Hz-lm-0.6B"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LocalModelKind {
    Image,
    Video,
    Music,
    Cad,
    Text,
}

impl LocalModelKind {
    pub const ALL: [LocalModelKind; 5] = [
        LocalModelKind::Image,
        LocalModelKind::Video,
        LocalModelKind::Music,
        LocalModelKind::Cad,
        LocalModelKind::Text,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            LocalModelKind::Image => "image",
            LocalModelKind::Video => "video",
            LocalModelKind::Music => "music",
            LocalModelKind::Cad => "cad",
            LocalModelKind::Text => "text",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModelDirectoryView {
    pub label: String,
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelLocationView {
    pub kind: LocalModelKind,
    pub directories: Vec<ModelDirectoryView>,
    pub accepted: Vec<String>,
    pub hint: String,
    pub engine_installed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalModelFileView {
    pub role: Option<String>,
    pub label: Option<String>,
    pub file_name: String,
    pub relative_path: String,
    pub path: String,
    pub size_bytes: u64,
    pub modified_at_unix_ms: u64,
    pub sha256: String,
    pub verified_at_unix_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalModelView {
    pub id: String,
    pub kind: LocalModelKind,
    pub name: String,
    pub custom: bool,
    /// `ready`, `incompatible` или `missing`.
    pub status: String,
    pub compatible: bool,
    pub hidden: bool,
    pub reason: Option<String>,
    pub file_name: String,
    pub relative_path: String,
    pub path: String,
    pub size_bytes: u64,
    pub modified_at_unix_ms: u64,
    pub sha256: String,
    pub discovered_at_unix_ms: u64,
    pub verified_at_unix_ms: u64,
    pub files: Vec<LocalModelFileView>,
    #[serde(default)]
    pub ollama_model: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct LocalModelKindView {
    pub kind: LocalModelKind,
    pub location: ModelLocationView,
    pub models: Vec<LocalModelView>,
    pub scanned_at_unix_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct IgnoredFile {
    kind: LocalModelKind,
    relative_path: String,
    size_bytes: u64,
    modified_at_unix_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Registry {
    schema_version: u32,
    #[serde(default)]
    records: Vec<LocalModelView>,
    #[serde(default)]
    ignored: Vec<IgnoredFile>,
}

impl Default for Registry {
    fn default() -> Self {
        Self {
            schema_version: REGISTRY_SCHEMA_VERSION,
            records: Vec::new(),
            ignored: Vec::new(),
        }
    }
}

static REGISTRY_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
static LAST_SCAN: std::sync::Mutex<Option<HashMap<String, u64>>> = std::sync::Mutex::new(None);

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_millis().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0)
}

fn slash_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn relative_path(storage_root: &Path, path: &Path) -> String {
    path.strip_prefix(storage_root)
        .map(slash_path)
        .unwrap_or_else(|_| slash_path(path))
}

fn modified_ms(metadata: &fs::Metadata) -> u64 {
    metadata
        .modified()
        .ok()
        .and_then(|value| value.duration_since(UNIX_EPOCH).ok())
        .map(|value| value.as_millis().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn sha256_bytes(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file = File::open(path).map_err(|error| format!("Не удалось открыть файл: {error}"))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| format!("Не удалось прочитать файл: {error}"))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex(&hasher.finalize()))
}

fn stable_id(kind: LocalModelKind, key: &str) -> String {
    format!(
        "{}{}",
        IMAGE_CUSTOM_PREFIX,
        &sha256_bytes(format!("{}:{key}", kind.as_str()).as_bytes())[..16]
    )
}

fn registry_path(storage_root: &Path) -> PathBuf {
    storage_root.join(REGISTRY_RELATIVE_PATH)
}

fn load_registry(storage_root: &Path) -> Registry {
    let path = registry_path(storage_root);
    let Ok(bytes) = fs::read(path) else {
        return Registry::default();
    };
    let registry: Registry = match serde_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(_) => return Registry::default(),
    };
    if registry.schema_version != REGISTRY_SCHEMA_VERSION {
        return Registry::default();
    }
    registry
}

fn save_registry(storage_root: &Path, registry: &Registry) -> Result<(), String> {
    let path = registry_path(storage_root);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("Не удалось создать каталог реестра моделей: {error}"))?;
    }
    let bytes = serde_json::to_vec_pretty(registry).map_err(|error| error.to_string())?;
    let temporary = path.with_extension("json.tmp");
    fs::write(&temporary, bytes)
        .map_err(|error| format!("Не удалось сохранить реестр моделей: {error}"))?;
    if path.exists() {
        fs::remove_file(&path)
            .map_err(|error| format!("Не удалось заменить реестр моделей: {error}"))?;
    }
    fs::rename(&temporary, &path)
        .map_err(|error| format!("Не удалось завершить сохранение реестра моделей: {error}"))
}

fn set_last_scan(kind: LocalModelKind, at: u64) {
    if let Ok(mut guard) = LAST_SCAN.lock() {
        guard
            .get_or_insert_with(HashMap::new)
            .insert(kind.as_str().to_owned(), at);
    }
}

fn last_scan(kind: LocalModelKind) -> Option<u64> {
    LAST_SCAN.lock().ok().and_then(|guard| {
        guard
            .as_ref()
            .and_then(|map| map.get(kind.as_str()).copied())
    })
}

fn markdown_list(names: &[String]) -> String {
    names.join(", ")
}

// ---------------------------------------------------------------------------
// Расположение папок
// ---------------------------------------------------------------------------

fn comfy_models_dir(storage_root: &Path) -> PathBuf {
    storage_root.join("engine-data/comfyui/models")
}

pub fn image_models_dir(storage_root: &Path) -> PathBuf {
    storage_root.join(crate::image_models::IMAGE_MODELS_DIR)
}

fn music_checkpoints_dir(storage_root: &Path) -> Option<PathBuf> {
    crate::music_engine::locate_acestep_home(storage_root).map(|home| home.join("checkpoints"))
}

fn cad_models_dir(storage_root: &Path) -> PathBuf {
    storage_root.join(crate::cad::CAD_INPUTS_DIR)
}

fn text_models_dir(storage_root: &Path) -> PathBuf {
    storage_root.join(TEXT_DIR)
}

fn comfy_engine_installed(storage_root: &Path) -> bool {
    let engines = storage_root.join("engines").join("comfyui");
    contains_comfy_install(&engines)
        || fs::read_dir(&engines)
            .map(|entries| {
                entries
                    .flatten()
                    .any(|entry| contains_comfy_install(&entry.path()))
            })
            .unwrap_or(false)
}

fn contains_comfy_install(path: &Path) -> bool {
    path.join("python.exe").is_file() && path.join("ComfyUI").join("main.py").is_file()
}

fn path_view(label: &str, path: &Path) -> ModelDirectoryView {
    ModelDirectoryView {
        label: label.to_owned(),
        path: slash_path(path),
    }
}

pub fn location(storage_root: &Path, kind: LocalModelKind) -> ModelLocationView {
    let (directories, accepted, hint, engine_installed) = match kind {
        LocalModelKind::Image => {
            let engine = comfy_engine_installed(storage_root);
            (
                vec![path_view(
                    "Checkpoints ComfyUI",
                    &image_models_dir(storage_root),
                )],
                vec![".safetensors".to_owned()],
                "Положите сюда уже скачанный файл .safetensors. UAW проверит формат и добавит модель в выбор изображений.".to_owned(),
                engine,
            )
        }
        LocalModelKind::Video => {
            let base = comfy_models_dir(storage_root);
            let engine = comfy_engine_installed(storage_root);
            (
                vec![
                    path_view("Диффузионная модель", &base.join("diffusion_models")),
                    path_view("Текстовый энкодер", &base.join("text_encoders")),
                    path_view("VAE", &base.join("vae")),
                ],
                vec![video_profile_names()],
                "Текущий профиль видео — Wan2.2 TI2V-5B. Положите три файла .safetensors с именами из подсказки в соответствующие папки.".to_owned(),
                engine,
            )
        }
        LocalModelKind::Music => {
            let checkpoints = music_checkpoints_dir(storage_root);
            let installed = checkpoints.is_some();
            (
                checkpoints
                    .into_iter()
                    .map(|path| path_view("Checkpoints ACE-Step", &path))
                    .collect(),
                vec!["папки ACE-Step: acestep-v15-turbo, vae, Qwen3-Embedding-0.6B, acestep-5Hz-lm-0.6B".to_owned()],
                "Файлы весов ACE-Step 1.5 кладутся в checkpoints установленного движка. Поддерживается закреплённый профиль turbo.".to_owned(),
                installed,
            )
        }
        LocalModelKind::Cad => (
            vec![path_view("Исходные модели UAW", &cad_models_dir(storage_root))],
            CAD_INPUT_FORMATS
                .iter()
                .map(|value| format!(".{value}"))
                .collect(),
            "Положите сюда файл STL, OBJ, GLB или FCStd не больше 100 МБ. Он появится в выборе исходной модели 3D/CAD.".to_owned(),
            true,
        ),
        LocalModelKind::Text => (
            vec![path_view("Файлы GGUF для Ollama", &text_models_dir(storage_root))],
            vec![".gguf".to_owned()],
            "Положите сюда уже скачанный файл .gguf. После проверки нажмите «Подключить», и UAW импортирует его в локальную Ollama.".to_owned(),
            ollama_setup::locate_ollama_server().is_some(),
        ),
    };
    ModelLocationView {
        kind,
        directories,
        accepted,
        hint,
        engine_installed,
    }
}

fn video_profile_names() -> String {
    let mut names = Vec::new();
    for file in crate::video::catalog()[0].files {
        names.push(format!(
            "{}/{} ({})",
            file.directory, file.file_name, file.label
        ));
    }
    names.join("; ")
}

/// Создаёт папки UAW для выбранного типа и возвращает их описание.
pub fn ensure_location(
    storage_root: &Path,
    kind: LocalModelKind,
) -> Result<ModelLocationView, String> {
    let view = location(storage_root, kind);
    for directory in &view.directories {
        fs::create_dir_all(Path::new(&directory.path))
            .map_err(|error| format!("Не удалось создать папку «{}»: {error}", directory.path))?;
    }
    Ok(view)
}

/// Открывает папку моделей в системном проводнике. Путь всегда берётся из
/// доверенного расположения UAW, а не из аргумента интерфейса.
pub fn open_directory(path: &Path) -> Result<(), String> {
    if !path.is_dir() {
        return Err(format!("Папка моделей не найдена: {}", path.display()));
    }
    #[cfg(windows)]
    {
        Command::new("explorer.exe")
            .arg(path.as_os_str())
            .spawn()
            .map(|_| ())
            .map_err(|error| format!("Не удалось открыть папку моделей: {error}"))
    }
    #[cfg(not(windows))]
    {
        Err("Открытие папки поддерживается только в Windows.".to_owned())
    }
}

// ---------------------------------------------------------------------------
// Проверка форматов
// ---------------------------------------------------------------------------

fn read_prefix(path: &Path, length: usize) -> Result<Vec<u8>, String> {
    let mut file = File::open(path).map_err(|error| format!("Не удалось открыть файл: {error}"))?;
    let mut buffer = vec![0u8; length];
    let read = file
        .read(&mut buffer)
        .map_err(|error| format!("Не удалось прочитать файл: {error}"))?;
    buffer.truncate(read);
    Ok(buffer)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SafetensorsRole {
    ImageCheckpoint,
    VideoDiffusion,
    VideoTextEncoder,
    VideoVae,
    MusicAceStep,
    MusicVae,
    MusicEmbedding,
    MusicLm,
}

#[derive(Debug)]
struct SafetensorsHeader {
    tensors: HashMap<String, Vec<u64>>,
}

impl SafetensorsHeader {
    fn has(&self, name: &str) -> bool {
        self.tensors.contains_key(name)
    }

    fn has_prefix(&self, prefix: &str) -> bool {
        self.tensors.keys().any(|name| name.starts_with(prefix))
    }

    fn has_rank(&self, name: &str, rank: usize) -> bool {
        self.tensors
            .get(name)
            .is_some_and(|shape| shape.len() == rank)
    }
}

/// Проверяет формат safetensors: размер, заголовок JSON, описания тензоров и
/// границы data_offsets. Пикл-файлы и переименованные архивы не принимаются.
pub fn validate_safetensors(path: &Path) -> Result<(), String> {
    inspect_safetensors(path).map(|_| ())
}

fn validate_safetensors_for(path: &Path, role: SafetensorsRole) -> Result<(), String> {
    let header = inspect_safetensors(path)?;
    validate_safetensors_role(&header, role)
}

fn inspect_safetensors(path: &Path) -> Result<SafetensorsHeader, String> {
    let metadata = fs::metadata(path).map_err(|error| format!("Файл недоступен: {error}"))?;
    if !metadata.is_file() {
        return Err("Это не файл модели.".to_owned());
    }
    let length = metadata.len();
    if length < MIN_MODEL_BYTES {
        return Err(format!(
            "Файл слишком мал для модели: {} байт. Минимум — {} байт.",
            length, MIN_MODEL_BYTES
        ));
    }
    let mut file = File::open(path).map_err(|error| format!("Не удалось открыть файл: {error}"))?;
    let mut size_bytes = [0u8; 8];
    file.read_exact(&mut size_bytes)
        .map_err(|_| "Файл повреждён: не удалось прочитать заголовок safetensors.".to_owned())?;
    let header_len = u64::from_le_bytes(size_bytes);
    if !(2..=MAX_SAFETENSORS_HEADER_BYTES).contains(&header_len)
        || header_len.saturating_add(8) > length
    {
        return Err("Файл не является моделью safetensors: неверная длина заголовка.".to_owned());
    }
    let mut header = vec![0u8; header_len as usize];
    file.seek(SeekFrom::Start(8))
        .and_then(|_| file.read_exact(&mut header))
        .map_err(|_| "Файл повреждён: заголовок safetensors обрезан.".to_owned())?;
    let parsed: Value = serde_json::from_slice(&header)
        .map_err(|_| "Файл не является моделью safetensors: заголовок не JSON.".to_owned())?;
    let object = parsed
        .as_object()
        .ok_or_else(|| "Файл не является моделью safetensors: заголовок не объект.".to_owned())?;
    let data_len = length - 8 - header_len;
    let mut tensors = 0usize;
    let mut tensor_shapes = HashMap::new();
    let mut maximum_end = 0u64;
    for (name, value) in object {
        if name == "__metadata__" {
            if !value.is_object() {
                return Err("Файл не является моделью safetensors: неверные метаданные.".to_owned());
            }
            continue;
        }
        let tensor = value
            .as_object()
            .ok_or_else(|| format!("Файл повреждён: описание тензора «{name}» не объект."))?;
        let dtype_ok = tensor
            .get("dtype")
            .and_then(Value::as_str)
            .is_some_and(|dtype| !dtype.is_empty());
        let shape_ok = tensor
            .get("shape")
            .and_then(Value::as_array)
            .is_some_and(|shape| shape.iter().all(Value::is_u64));
        let shape: Vec<u64> = tensor
            .get("shape")
            .and_then(Value::as_array)
            .map(|shape| shape.iter().filter_map(Value::as_u64).collect())
            .unwrap_or_default();
        let offsets = tensor
            .get("data_offsets")
            .and_then(Value::as_array)
            .and_then(|values| {
                if values.len() == 2 {
                    Some((values[0].as_u64()?, values[1].as_u64()?))
                } else {
                    None
                }
            });
        let Some((start, end)) = offsets else {
            return Err(format!(
                "Файл повреждён: у тензора «{name}» нет корректных data_offsets."
            ));
        };
        if !dtype_ok || !shape_ok || start > end || end > data_len {
            return Err(format!(
                "Файл повреждён: тензор «{name}» выходит за границы данных."
            ));
        }
        tensors += 1;
        tensor_shapes.insert(name.clone(), shape);
        maximum_end = maximum_end.max(end);
    }
    if tensors == 0 || maximum_end == 0 {
        return Err("Файл не содержит весов модели.".to_owned());
    }
    Ok(SafetensorsHeader {
        tensors: tensor_shapes,
    })
}

fn validate_safetensors_role(
    header: &SafetensorsHeader,
    role: SafetensorsRole,
) -> Result<(), String> {
    match role {
        SafetensorsRole::ImageCheckpoint => {
            let diffusion = header.has_prefix("model.diffusion_model.");
            let vae = header.has_prefix("first_stage_model.") || header.has_prefix("vae.");
            let text = header.has_prefix("cond_stage_model.")
                || header.has_prefix("conditioner.embedders.")
                || header.has_prefix("text_encoders.");
            if diffusion && vae && text {
                return Ok(());
            }
            let mut missing = Vec::new();
            if !diffusion {
                missing.push("диффузионной модели");
            }
            if !vae {
                missing.push("VAE");
            }
            if !text {
                missing.push("текстового энкодера");
            }
            Err(format!(
                "Файл не является полным checkpoint модели изображений: не найдены компоненты {}. Текстовый checkpoint, LoRA или отдельный VAE не подходит.",
                missing.join(", ")
            ))
        }
        SafetensorsRole::VideoDiffusion => {
            let required = [
                "patch_embedding.weight",
                "text_embedding.0.weight",
                "time_embedding.0.weight",
                "head.head.weight",
            ];
            let blocks = header.has_prefix("blocks.0.self_attn.")
                || header.has_prefix("blocks.0.attn.")
                || header.has_prefix("blocks.0.cross_attn.");
            let missing: Vec<&str> = required
                .iter()
                .filter(|name| !header.has(name))
                .copied()
                .collect();
            if blocks && missing.is_empty() {
                return Ok(());
            }
            let mut detail = missing.join(", ");
            if !blocks {
                if !detail.is_empty() {
                    detail.push_str(", ");
                }
                detail.push_str("блоки blocks.0.self_attn.*");
            }
            Err(format!(
                "Файл не является диффузионной моделью Wan2.2 TI2V-5B: не найдены характерные тензоры {detail}."
            ))
        }
        SafetensorsRole::VideoTextEncoder => {
            let present = header.has("shared.weight")
                && header.has("encoder.final_layer_norm.weight")
                && header.has_prefix("encoder.block.0.layer.0.SelfAttention.");
            if present {
                Ok(())
            } else {
                Err("Файл не является текстовым энкодером UMT5 XXL: не найдены encoder.block.*, shared.weight и итоговая норма.".to_owned())
            }
        }
        SafetensorsRole::VideoVae => {
            let required = [
                "conv1.weight",
                "encoder.conv1.weight",
                "decoder.conv1.weight",
                "decoder.head.2.weight",
            ];
            if required.iter().all(|name| header.has_rank(name, 5)) {
                Ok(())
            } else {
                Err("Файл не является трёхмерным VAE Wan2.2: не найдены обязательные пятимерные свёрточные слои.".to_owned())
            }
        }
        SafetensorsRole::MusicAceStep => {
            let present = header.has("decoder.condition_embedder.weight")
                && header.has("decoder.layers.0.cross_attn.q_proj.weight")
                && header.has_prefix("decoder.layers.0.");
            if present {
                Ok(())
            } else {
                Err("Файл не является основной моделью ACE-Step 1.5 turbo: не найдены decoder.layers.* и decoder.condition_embedder.*.".to_owned())
            }
        }
        SafetensorsRole::MusicVae => {
            let present = header.has("decoder.block.0.conv_t1.weight_v")
                && header.has("decoder.block.0.res_unit1.conv1.weight_v")
                && header.has("decoder.block.0.snake1.alpha");
            if present {
                Ok(())
            } else {
                Err(
                    "Файл не является аудио-VAE ACE-Step: не найдены блоки decoder.block.0.*."
                        .to_owned(),
                )
            }
        }
        SafetensorsRole::MusicEmbedding => {
            let present = header.has("embed_tokens.weight")
                && header.has("layers.0.self_attn.q_proj.weight")
                && header.has("layers.0.mlp.gate_proj.weight");
            if present {
                Ok(())
            } else {
                Err("Файл не является embedding-моделью Qwen3-Embedding-0.6B: нужны тензоры embed_tokens.* и layers.0.* без префикса model.".to_owned())
            }
        }
        SafetensorsRole::MusicLm => {
            let present = header.has("model.embed_tokens.weight")
                && header.has("model.layers.0.self_attn.q_proj.weight")
                && header.has("model.layers.0.mlp.gate_proj.weight");
            if present {
                Ok(())
            } else {
                Err("Файл не является языковой моделью acestep-5Hz-lm-0.6B: нужны тензоры model.embed_tokens.* и model.layers.0.*.".to_owned())
            }
        }
    }
}

fn video_safetensors_role(role: &str) -> Result<SafetensorsRole, String> {
    match role {
        "diffusion" => Ok(SafetensorsRole::VideoDiffusion),
        "text_encoder" => Ok(SafetensorsRole::VideoTextEncoder),
        "vae" => Ok(SafetensorsRole::VideoVae),
        _ => Err(format!("Неизвестное назначение видео-файла: {role}.")),
    }
}

fn music_safetensors_role(directory: &str) -> Result<SafetensorsRole, String> {
    match directory {
        "acestep-v15-turbo" => Ok(SafetensorsRole::MusicAceStep),
        "vae" => Ok(SafetensorsRole::MusicVae),
        "Qwen3-Embedding-0.6B" => Ok(SafetensorsRole::MusicEmbedding),
        "acestep-5Hz-lm-0.6B" => Ok(SafetensorsRole::MusicLm),
        _ => Err(format!("Неизвестная папка весов ACE-Step: {directory}.")),
    }
}

fn validate_gguf(path: &Path) -> Result<(), String> {
    let metadata = fs::metadata(path).map_err(|error| format!("Файл недоступен: {error}"))?;
    if !metadata.is_file() {
        return Err("Это не файл модели.".to_owned());
    }
    if metadata.len() < MIN_MODEL_BYTES {
        return Err(format!(
            "Файл слишком мал для модели: {} байт. Минимум — {} байт.",
            metadata.len(),
            MIN_MODEL_BYTES
        ));
    }
    let prefix = read_prefix(path, 24)?;
    if prefix.len() < 24 || &prefix[..4] != b"GGUF" {
        return Err("Файл не является моделью GGUF: нет сигнатуры GGUF.".to_owned());
    }
    let version = u32::from_le_bytes([prefix[4], prefix[5], prefix[6], prefix[7]]);
    if !(1..=3).contains(&version) {
        return Err(format!("Неподдерживаемая версия GGUF: {version}."));
    }
    let tensor_count = u64::from_le_bytes(prefix[8..16].try_into().unwrap_or([0; 8]));
    let kv_count = u64::from_le_bytes(prefix[16..24].try_into().unwrap_or([0; 8]));
    if tensor_count == 0 || tensor_count > 10_000_000 || kv_count > 10_000_000 {
        return Err("Файл GGUF повреждён: неверное число тензоров или параметров.".to_owned());
    }
    let Some(architecture) = read_gguf_architecture(path)? else {
        return Err("Файл GGUF не содержит общую архитектуру general.architecture. Нельзя подтвердить, что это текстовая модель.".to_owned());
    };
    let normalized = architecture.to_ascii_lowercase();
    if !TEXT_GGUF_ARCHITECTURES.contains(&normalized.as_str()) {
        return Err(format!(
            "Файл GGUF относится к архитектуре «{architecture}» и не подходит для локальной текстовой модели Ollama. Нужен чат или embedding GGUF."
        ));
    }
    Ok(())
}

fn gguf_fixed_size(kind: u32) -> Option<u64> {
    match kind {
        0 | 1 | 7 => Some(1),
        2..=3 => Some(2),
        4..=6 => Some(4),
        10..=12 => Some(8),
        _ => None,
    }
}

struct GgufMetadataReader<R> {
    reader: R,
    remaining: u64,
}

impl<R: Read> GgufMetadataReader<R> {
    fn new(reader: R) -> Self {
        Self {
            reader,
            remaining: MAX_GGUF_METADATA_BYTES,
        }
    }

    fn take(&mut self, count: u64) -> Result<Vec<u8>, String> {
        if count > self.remaining {
            return Err("Файл GGUF повреждён: метаданные слишком велики или обрезаны.".to_owned());
        }
        self.remaining -= count;
        let mut bytes = vec![0u8; count as usize];
        self.reader
            .read_exact(&mut bytes)
            .map_err(|_| "Файл GGUF повреждён: не удалось прочитать метаданные.".to_owned())?;
        Ok(bytes)
    }

    fn skip(&mut self, count: u64) -> Result<(), String> {
        if count > self.remaining {
            return Err("Файл GGUF повреждён: метаданные слишком велики или обрезаны.".to_owned());
        }
        self.remaining -= count;
        let mut left = count;
        let mut buffer = [0u8; 8192];
        while left > 0 {
            let chunk = left.min(buffer.len() as u64) as usize;
            self.reader
                .read_exact(&mut buffer[..chunk])
                .map_err(|_| "Файл GGUF повреждён: не удалось прочитать метаданные.".to_owned())?;
            left -= chunk as u64;
        }
        Ok(())
    }

    fn read_u32(&mut self) -> Result<u32, String> {
        let bytes = self.take(4)?;
        Ok(u32::from_le_bytes(bytes.try_into().unwrap_or([0; 4])))
    }

    fn read_u64(&mut self) -> Result<u64, String> {
        let bytes = self.take(8)?;
        Ok(u64::from_le_bytes(bytes.try_into().unwrap_or([0; 8])))
    }

    fn read_string(&mut self) -> Result<String, String> {
        let length = self.read_u64()?;
        if length > MAX_GGUF_STRING_BYTES {
            return Err("Файл GGUF повреждён: слишком длинная строка метаданных.".to_owned());
        }
        let bytes = self.take(length)?;
        String::from_utf8(bytes)
            .map_err(|_| "Файл GGUF повреждён: строка метаданных не в UTF-8.".to_owned())
    }

    fn skip_value(&mut self, kind: u32, depth: u8) -> Result<(), String> {
        if let Some(size) = gguf_fixed_size(kind) {
            return self.skip(size);
        }
        match kind {
            8 => {
                let length = self.read_u64()?;
                if length > MAX_GGUF_STRING_BYTES {
                    return Err(
                        "Файл GGUF повреждён: слишком длинная строка метаданных.".to_owned()
                    );
                }
                self.skip(length)
            }
            9 => {
                let element = self.read_u32()?;
                let count = self.read_u64()?;
                if count > MAX_GGUF_ARRAY_ITEMS {
                    return Err(
                        "Файл GGUF повреждён: слишком большой массив метаданных.".to_owned()
                    );
                }
                if let Some(size) = gguf_fixed_size(element) {
                    let bytes = count.checked_mul(size).ok_or_else(|| {
                        "Файл GGUF повреждён: переполнение размера массива метаданных.".to_owned()
                    })?;
                    self.skip(bytes)
                } else {
                    if depth >= 8 {
                        return Err(
                            "Файл GGUF повреждён: слишком глубокая вложенность метаданных."
                                .to_owned(),
                        );
                    }
                    for _ in 0..count {
                        self.skip_value(element, depth + 1)?;
                    }
                    Ok(())
                }
            }
            _ => Err(format!(
                "Файл GGUF повреждён: неизвестный тип значения метаданных {kind}."
            )),
        }
    }
}

fn read_gguf_architecture(path: &Path) -> Result<Option<String>, String> {
    let mut file = File::open(path).map_err(|error| format!("Не удалось открыть файл: {error}"))?;
    let mut prefix = [0u8; 24];
    file.read_exact(&mut prefix)
        .map_err(|_| "Файл GGUF повреждён: не удалось прочитать заголовок.".to_owned())?;
    let version = u32::from_le_bytes([prefix[4], prefix[5], prefix[6], prefix[7]]);
    if version < 2 {
        return Ok(None);
    }
    let kv_count = u64::from_le_bytes(prefix[16..24].try_into().unwrap_or([0; 8]));
    let mut reader = GgufMetadataReader::new(BufReader::new(file));
    for _ in 0..kv_count.min(4096) {
        let key = reader.read_string()?;
        let kind = reader.read_u32()?;
        if key == "general.architecture" {
            if kind != 8 {
                return Err(
                    "Файл GGUF повреждён: general.architecture должен быть строкой.".to_owned(),
                );
            }
            let architecture = reader.read_string()?;
            if architecture.is_empty() {
                return Err("Файл GGUF повреждён: архитектура не указана.".to_owned());
            }
            return Ok(Some(architecture));
        }
        reader.skip_value(kind, 0)?;
    }
    Ok(None)
}

pub(crate) fn validate_cad_file(path: &Path, kind: &str) -> Result<(), String> {
    if !CAD_INPUT_FORMATS.contains(&kind) {
        return Err(format!(
            "Формат .{} не поддерживается. Поддерживаются STL, OBJ, GLB и FCStd.",
            kind
        ));
    }
    let metadata = fs::metadata(path).map_err(|error| format!("Файл недоступен: {error}"))?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > MAX_INPUT_BYTES {
        return Err("Файл модели должен быть непустым и не больше 100 МБ.".to_owned());
    }
    let bytes =
        fs::read(path).map_err(|error| format!("Не удалось прочитать файл модели: {error}"))?;
    if !crate::cad::looks_like_model(&bytes, kind) {
        return Err("Файл не прошёл проверку сигнатуры выбранного формата.".to_owned());
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Сканирование
// ---------------------------------------------------------------------------

struct FileCache {
    by_path: HashMap<String, (u64, u64, String, u64)>,
}

impl FileCache {
    fn from_records(registry: &Registry, kind: LocalModelKind) -> Self {
        let mut by_path = HashMap::new();
        for record in registry.records.iter().filter(|record| record.kind == kind) {
            for file in &record.files {
                by_path.insert(
                    file.relative_path.clone(),
                    (
                        file.size_bytes,
                        file.modified_at_unix_ms,
                        file.sha256.clone(),
                        file.verified_at_unix_ms,
                    ),
                );
            }
        }
        Self { by_path }
    }

    fn sha_or_hash(
        &self,
        path: &Path,
        relative: &str,
        size: u64,
        modified: u64,
    ) -> Result<(String, u64), String> {
        if let Some((cached_size, cached_modified, sha, verified)) = self.by_path.get(relative) {
            if *cached_size == size && *cached_modified == modified && !sha.is_empty() {
                return Ok((sha.clone(), *verified));
            }
        }
        Ok((sha256_file(path)?, now_ms()))
    }
}

struct FileSpec {
    path: PathBuf,
    role: Option<String>,
    label: Option<String>,
}

fn build_file(
    storage_root: &Path,
    spec: &FileSpec,
    cache: &FileCache,
    hash: bool,
) -> Result<LocalModelFileView, String> {
    let metadata = fs::metadata(&spec.path).map_err(|error| format!("Файл недоступен: {error}"))?;
    let size = metadata.len();
    let modified = modified_ms(&metadata);
    let relative = relative_path(storage_root, &spec.path);
    let (sha256, verified_at) = if hash && size > 0 {
        cache.sha_or_hash(&spec.path, &relative, size, modified)?
    } else {
        (String::new(), now_ms())
    };
    Ok(LocalModelFileView {
        role: spec.role.clone(),
        label: spec.label.clone(),
        file_name: spec
            .path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default()
            .to_owned(),
        relative_path: relative,
        path: slash_path(&spec.path),
        size_bytes: size,
        modified_at_unix_ms: modified,
        sha256,
        verified_at_unix_ms: verified_at,
    })
}

fn is_ignored(
    ignored: &[IgnoredFile],
    kind: LocalModelKind,
    relative: &str,
    size: u64,
    modified: u64,
) -> bool {
    ignored.iter().any(|item| {
        item.kind == kind
            && item.relative_path == relative
            && item.size_bytes == size
            && item.modified_at_unix_ms == modified
    })
}

#[allow(clippy::too_many_arguments)]
fn primary_record(
    id: String,
    kind: LocalModelKind,
    name: String,
    files: Vec<LocalModelFileView>,
    status: &str,
    reason: Option<String>,
    existing: Option<&LocalModelView>,
    ollama_model: Option<String>,
    fallback: &Path,
) -> LocalModelView {
    let first = files.first();
    let verified = first
        .map(|file| file.verified_at_unix_ms)
        .unwrap_or_else(now_ms);
    LocalModelView {
        id,
        kind,
        name,
        custom: true,
        status: status.to_owned(),
        compatible: status == "ready",
        hidden: existing.is_some_and(|record| record.hidden),
        reason,
        file_name: first.map(|file| file.file_name.clone()).unwrap_or_else(|| {
            fallback
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default()
                .to_owned()
        }),
        relative_path: first
            .map(|file| file.relative_path.clone())
            .unwrap_or_else(|| slash_path(fallback)),
        path: first
            .map(|file| file.path.clone())
            .unwrap_or_else(|| slash_path(fallback)),
        size_bytes: files.iter().map(|file| file.size_bytes).sum(),
        modified_at_unix_ms: files
            .iter()
            .map(|file| file.modified_at_unix_ms)
            .max()
            .unwrap_or(0),
        sha256: first.map(|file| file.sha256.clone()).unwrap_or_default(),
        discovered_at_unix_ms: existing
            .map(|record| record.discovered_at_unix_ms)
            .unwrap_or_else(now_ms),
        verified_at_unix_ms: verified,
        files,
        ollama_model,
    }
}

fn valid_safetensors_file(
    storage_root: &Path,
    path: &Path,
    cache: &FileCache,
    role: SafetensorsRole,
) -> Result<LocalModelFileView, String> {
    validate_safetensors_for(path, role)?;
    build_file(
        storage_root,
        &FileSpec {
            path: path.to_path_buf(),
            role: None,
            label: None,
        },
        cache,
        true,
    )
}

fn scan_image(
    storage_root: &Path,
    existing: &HashMap<String, LocalModelView>,
    cache: &FileCache,
    ignored: &[IgnoredFile],
) -> Vec<LocalModelView> {
    let dir = image_models_dir(storage_root);
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_file())
        .collect();
    paths.sort();
    let mut records = Vec::new();
    for path in paths {
        let Some(name) = path
            .file_name()
            .and_then(|value| value.to_str())
            .map(str::to_owned)
        else {
            continue;
        };
        if name.starts_with('.')
            || name.ends_with(".uaw.json")
            || name.ends_with(".tmp")
            || name.ends_with(".part")
        {
            continue;
        }
        if crate::image_models::catalog()
            .iter()
            .any(|model| model.file_name == name)
        {
            continue;
        }
        let ext = path
            .extension()
            .and_then(|value| value.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let Ok(metadata) = fs::metadata(&path) else {
            continue;
        };
        let size = metadata.len();
        let modified = modified_ms(&metadata);
        let relative = relative_path(storage_root, &path);
        if is_ignored(ignored, LocalModelKind::Image, &relative, size, modified) {
            continue;
        }
        let display_name = path
            .file_stem()
            .and_then(|value| value.to_str())
            .unwrap_or(&name)
            .to_owned();
        let id = stable_id(LocalModelKind::Image, &relative);
        let old = existing.get(&id);
        if ext != "safetensors" {
            let file = build_file(
                storage_root,
                &FileSpec {
                    path: path.clone(),
                    role: None,
                    label: None,
                },
                cache,
                false,
            )
            .unwrap_or_else(|_| unreachable_file_view(&path));
            records.push(primary_record(id, LocalModelKind::Image, display_name, vec![file], "incompatible", Some("Формат файла не поддерживается. Для моделей изображений нужен файл .safetensors.".to_owned()), old, None, &path));
            continue;
        }
        match valid_safetensors_file(storage_root, &path, cache, SafetensorsRole::ImageCheckpoint) {
            Ok(file) => records.push(primary_record(
                id,
                LocalModelKind::Image,
                display_name,
                vec![file],
                "ready",
                None,
                old,
                None,
                &path,
            )),
            Err(reason) => {
                let file = build_file(
                    storage_root,
                    &FileSpec {
                        path: path.clone(),
                        role: None,
                        label: None,
                    },
                    cache,
                    false,
                )
                .unwrap_or_else(|_| unreachable_file_view(&path));
                records.push(primary_record(
                    id,
                    LocalModelKind::Image,
                    display_name,
                    vec![file],
                    "incompatible",
                    Some(reason),
                    old,
                    None,
                    &path,
                ));
            }
        }
    }
    records
}

fn unreachable_file_view(path: &Path) -> LocalModelFileView {
    LocalModelFileView {
        role: None,
        label: None,
        file_name: path
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or_default()
            .to_owned(),
        relative_path: slash_path(path),
        path: slash_path(path),
        size_bytes: 0,
        modified_at_unix_ms: 0,
        sha256: String::new(),
        verified_at_unix_ms: now_ms(),
    }
}

fn scan_video(
    storage_root: &Path,
    existing: &HashMap<String, LocalModelView>,
    cache: &FileCache,
    ignored: &[IgnoredFile],
) -> Vec<LocalModelView> {
    let model = &crate::video::catalog()[0];
    let overall = crate::video::model_integrity(storage_root, model);
    let base = comfy_models_dir(storage_root);
    let mut records = Vec::new();
    let mut expected_files: Vec<LocalModelFileView> = Vec::new();
    let mut missing: Vec<String> = Vec::new();
    let mut invalid: Vec<String> = Vec::new();
    let mut any_expected = false;
    let base_relative = relative_path(storage_root, &base);
    let mut profile_size = 0u64;
    let mut profile_modified = 0u64;
    for file in model.files {
        let path = base.join(file.directory).join(file.file_name);
        if let Ok(metadata) = fs::metadata(&path) {
            profile_size = profile_size.saturating_add(metadata.len());
            profile_modified = profile_modified.max(modified_ms(&metadata));
        }
    }
    let profile_ignored = is_ignored(
        ignored,
        LocalModelKind::Video,
        &base_relative,
        profile_size,
        profile_modified,
    );
    for file in model.files {
        let path = base.join(file.directory).join(file.file_name);
        if !path.is_file() {
            missing.push(file.file_name.to_owned());
            continue;
        }
        any_expected = true;
        let role = match video_safetensors_role(file.role) {
            Ok(role) => role,
            Err(reason) => {
                invalid.push(format!("{}: {reason}", file.file_name));
                continue;
            }
        };
        match validate_safetensors_for(&path, role).and_then(|_| {
            build_file(
                storage_root,
                &FileSpec {
                    path: path.clone(),
                    role: Some(file.role.to_owned()),
                    label: Some(file.label.to_owned()),
                },
                cache,
                true,
            )
        }) {
            Ok(view) => expected_files.push(view),
            Err(reason) => {
                invalid.push(format!("{}: {reason}", file.file_name));
                if let Ok(view) = build_file(
                    storage_root,
                    &FileSpec {
                        path: path.clone(),
                        role: Some(file.role.to_owned()),
                        label: Some(file.label.to_owned()),
                    },
                    cache,
                    false,
                ) {
                    expected_files.push(view);
                }
            }
        }
    }
    if any_expected && overall != "ok" && !profile_ignored {
        let old = existing.get(VIDEO_CUSTOM_ID);
        let mut reason_parts: Vec<String> = Vec::new();
        if !missing.is_empty() {
            reason_parts.push(format!("Не хватает файлов: {}.", markdown_list(&missing)));
        }
        if !invalid.is_empty() {
            reason_parts.push(format!(
                "Файлы не прошли проверку: {}.",
                markdown_list(&invalid)
            ));
        }
        let ready = reason_parts.is_empty() && expected_files.len() == model.files.len();
        let reason = if ready {
            None
        } else {
            Some(format!(
                "{} Активный профиль видео Wan2.2 TI2V-5B требует все три файла .safetensors.",
                reason_parts.join(" ")
            ))
        };
        let mut record = primary_record(
            VIDEO_CUSTOM_ID.to_owned(),
            LocalModelKind::Video,
            format!("{} — свои файлы", model.name),
            expected_files,
            if ready { "ready" } else { "incompatible" },
            reason,
            old,
            None,
            &base,
        );
        record.relative_path = base_relative.clone();
        record.path = slash_path(&base);
        record.file_name = model.files[0].file_name.to_owned();
        records.push(record);
    }
    // Отклонённые файлы: всё, что лежит в папках видео и не входит в профиль.
    let mut extras: Vec<PathBuf> = Vec::new();
    for directory in ["diffusion_models", "text_encoders", "vae"] {
        if let Ok(entries) = fs::read_dir(base.join(directory)) {
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.is_file() {
                    continue;
                }
                let name = path
                    .file_name()
                    .and_then(|value| value.to_str())
                    .unwrap_or_default();
                if name.ends_with(".uaw.json") || name.starts_with('.') {
                    continue;
                }
                let expected = model
                    .files
                    .iter()
                    .any(|file| file.directory == directory && file.file_name == name);
                if !expected {
                    extras.push(path);
                }
            }
        }
    }
    extras.sort();
    for path in extras {
        let Ok(metadata) = fs::metadata(&path) else {
            continue;
        };
        let size = metadata.len();
        let modified = modified_ms(&metadata);
        let relative = relative_path(storage_root, &path);
        if is_ignored(ignored, LocalModelKind::Video, &relative, size, modified) {
            continue;
        }
        let id = stable_id(LocalModelKind::Video, &relative);
        let old = existing.get(&id);
        let name = path
            .file_stem()
            .and_then(|value| value.to_str())
            .unwrap_or("модель")
            .to_owned();
        let file = build_file(
            storage_root,
            &FileSpec {
                path: path.clone(),
                role: None,
                label: None,
            },
            cache,
            false,
        )
        .unwrap_or_else(|_| unreachable_file_view(&path));
        records.push(primary_record(id, LocalModelKind::Video, name, vec![file], "incompatible", Some("Текущий профиль видео поддерживает только три файла Wan2.2 TI2V-5B: wan2.2_ti2v_5B_fp16.safetensors, wan2.2_vae.safetensors и umt5_xxl_fp8_e4m3fn_scaled.safetensors в своих папках.".to_owned()), old, None, &path));
    }
    records
}

struct MusicInspection {
    files: Vec<LocalModelFileView>,
    missing_dirs: Vec<String>,
    invalid: Vec<String>,
    digest: String,
}

fn inspect_music(
    checkpoints: &Path,
    storage_root: &Path,
    cache: &FileCache,
    hash: bool,
) -> MusicInspection {
    let mut files = Vec::new();
    let mut missing_dirs = Vec::new();
    let mut invalid = Vec::new();
    let mut digest_input = String::new();
    for (directory, label) in MUSIC_PROFILE_DIRS {
        let dir = checkpoints.join(directory);
        if !dir.is_dir() {
            missing_dirs.push((*directory).to_owned());
            continue;
        }
        let config_ok = fs::read(dir.join("config.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .is_some_and(|value| value.is_object());
        if !config_ok {
            invalid.push(format!("{directory}: нет корректного config.json"));
        }
        let mut weights: Vec<PathBuf> = fs::read_dir(&dir)
            .map(|entries| {
                entries
                    .flatten()
                    .map(|entry| entry.path())
                    .filter(|path| {
                        path.is_file()
                            && path
                                .extension()
                                .and_then(|value| value.to_str())
                                .is_some_and(|ext| ext.eq_ignore_ascii_case("safetensors"))
                    })
                    .collect()
            })
            .unwrap_or_default();
        weights.sort();
        if weights.is_empty() {
            invalid.push(format!("{directory}: нет файлов .safetensors с весами"));
            continue;
        }
        for weight in weights {
            let role = match music_safetensors_role(directory) {
                Ok(role) => role,
                Err(reason) => {
                    invalid.push(format!("{directory}: {reason}"));
                    continue;
                }
            };
            match validate_safetensors_for(&weight, role) {
                Ok(()) => match build_file(
                    storage_root,
                    &FileSpec {
                        path: weight.clone(),
                        role: Some((*directory).to_owned()),
                        label: Some((*label).to_owned()),
                    },
                    cache,
                    hash,
                ) {
                    Ok(file) => {
                        digest_input.push_str(&format!("{}/{}\n", directory, file.sha256));
                        files.push(file);
                    }
                    Err(reason) => invalid.push(format!("{directory}: {reason}")),
                },
                Err(reason) => invalid.push(format!("{directory}: {reason}")),
            }
        }
    }
    MusicInspection {
        files,
        missing_dirs,
        invalid,
        digest: sha256_bytes(digest_input.as_bytes()),
    }
}

fn scan_music(
    storage_root: &Path,
    existing: &HashMap<String, LocalModelView>,
    cache: &FileCache,
    ignored: &[IgnoredFile],
) -> Vec<LocalModelView> {
    let Some(checkpoints) = music_checkpoints_dir(storage_root) else {
        return Vec::new();
    };
    let _ = fs::create_dir_all(&checkpoints);
    let inspection = inspect_music(&checkpoints, storage_root, cache, true);
    let old = existing.get(MUSIC_CUSTOM_ID);
    let relative = relative_path(storage_root, &checkpoints);
    let size: u64 = inspection.files.iter().map(|file| file.size_bytes).sum();
    let modified = inspection
        .files
        .iter()
        .map(|file| file.modified_at_unix_ms)
        .max()
        .unwrap_or(0);
    if is_ignored(ignored, LocalModelKind::Music, &relative, size, modified) {
        return Vec::new();
    }
    let ready = inspection.missing_dirs.is_empty()
        && inspection.invalid.is_empty()
        && !inspection.files.is_empty();
    let mut parts: Vec<String> = Vec::new();
    if !inspection.missing_dirs.is_empty() {
        parts.push(format!(
            "Не хватает папок весов: {}.",
            markdown_list(&inspection.missing_dirs)
        ));
    }
    if !inspection.invalid.is_empty() {
        parts.push(format!(
            "Проблемы с файлами: {}.",
            markdown_list(&inspection.invalid)
        ));
    }
    let reason = if ready {
        None
    } else {
        Some(format!("{} Закреплённый API ACE-Step 1.5 принимает профиль acestep-v15-turbo с VAE, Qwen3-Embedding-0.6B и acestep-5Hz-lm-0.6B.", parts.join(" ")))
    };
    let mut record = primary_record(
        MUSIC_CUSTOM_ID.to_owned(),
        LocalModelKind::Music,
        "ACE-Step 1.5 turbo — свои веса".to_owned(),
        inspection.files,
        if ready { "ready" } else { "incompatible" },
        reason,
        old,
        None,
        &checkpoints,
    );
    record.relative_path = relative.clone();
    record.path = slash_path(&checkpoints);
    record.file_name = "acestep-v15-turbo".to_owned();
    record.sha256 = inspection.digest;
    vec![record]
}

fn is_hashed_cad_name(name: &str) -> bool {
    let Some((stem, ext)) = name.rsplit_once('.') else {
        return false;
    };
    stem.len() == 16
        && stem.bytes().all(|byte| byte.is_ascii_hexdigit())
        && CAD_INPUT_FORMATS
            .iter()
            .any(|allowed| ext.eq_ignore_ascii_case(allowed))
}

fn scan_cad(
    storage_root: &Path,
    existing: &HashMap<String, LocalModelView>,
    cache: &FileCache,
    ignored: &[IgnoredFile],
) -> Vec<LocalModelView> {
    let dir = cad_models_dir(storage_root);
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_file())
        .collect();
    paths.sort();
    let mut records = Vec::new();
    for path in paths {
        let Some(name) = path
            .file_name()
            .and_then(|value| value.to_str())
            .map(str::to_owned)
        else {
            continue;
        };
        if name.starts_with('.') || is_hashed_cad_name(&name) {
            continue;
        }
        let Ok(metadata) = fs::metadata(&path) else {
            continue;
        };
        let size = metadata.len();
        let modified = modified_ms(&metadata);
        let relative = relative_path(storage_root, &path);
        if is_ignored(ignored, LocalModelKind::Cad, &relative, size, modified) {
            continue;
        }
        let id = stable_id(LocalModelKind::Cad, &relative);
        let old = existing.get(&id);
        let ext = path
            .extension()
            .and_then(|value| value.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let display = path
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or("модель")
            .to_owned();
        match validate_cad_file(&path, &ext) {
            Ok(()) => match build_file(
                storage_root,
                &FileSpec {
                    path: path.clone(),
                    role: None,
                    label: None,
                },
                cache,
                true,
            ) {
                Ok(file) => records.push(primary_record(
                    id,
                    LocalModelKind::Cad,
                    display,
                    vec![file],
                    "ready",
                    None,
                    old,
                    None,
                    &path,
                )),
                Err(reason) => {
                    let file = build_file(
                        storage_root,
                        &FileSpec {
                            path: path.clone(),
                            role: None,
                            label: None,
                        },
                        cache,
                        false,
                    )
                    .unwrap_or_else(|_| unreachable_file_view(&path));
                    records.push(primary_record(
                        id,
                        LocalModelKind::Cad,
                        display,
                        vec![file],
                        "incompatible",
                        Some(reason),
                        old,
                        None,
                        &path,
                    ));
                }
            },
            Err(reason) => {
                let file = build_file(
                    storage_root,
                    &FileSpec {
                        path: path.clone(),
                        role: None,
                        label: None,
                    },
                    cache,
                    false,
                )
                .unwrap_or_else(|_| unreachable_file_view(&path));
                records.push(primary_record(
                    id,
                    LocalModelKind::Cad,
                    display,
                    vec![file],
                    "incompatible",
                    Some(reason),
                    old,
                    None,
                    &path,
                ));
            }
        }
    }
    records
}

fn scan_text(
    storage_root: &Path,
    existing: &HashMap<String, LocalModelView>,
    cache: &FileCache,
    ignored: &[IgnoredFile],
) -> Vec<LocalModelView> {
    let dir = text_models_dir(storage_root);
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_file())
        .collect();
    paths.sort();
    let mut records = Vec::new();
    for path in paths {
        let Some(name) = path
            .file_name()
            .and_then(|value| value.to_str())
            .map(str::to_owned)
        else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        let Ok(metadata) = fs::metadata(&path) else {
            continue;
        };
        let size = metadata.len();
        let modified = modified_ms(&metadata);
        let relative = relative_path(storage_root, &path);
        if is_ignored(ignored, LocalModelKind::Text, &relative, size, modified) {
            continue;
        }
        let ext = path
            .extension()
            .and_then(|value| value.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if ext != "gguf" {
            continue;
        }
        let id = stable_id(LocalModelKind::Text, &relative);
        let old = existing.get(&id);
        let display = path
            .file_stem()
            .and_then(|value| value.to_str())
            .unwrap_or(&name)
            .to_owned();
        let connected = old
            .filter(|record| record.size_bytes == size && record.modified_at_unix_ms == modified)
            .and_then(|record| record.ollama_model.clone());
        match validate_gguf(&path) {
            Ok(()) => match build_file(
                storage_root,
                &FileSpec {
                    path: path.clone(),
                    role: None,
                    label: None,
                },
                cache,
                true,
            ) {
                Ok(file) => records.push(primary_record(
                    id,
                    LocalModelKind::Text,
                    display,
                    vec![file],
                    "ready",
                    None,
                    old,
                    connected,
                    &path,
                )),
                Err(reason) => {
                    let file = build_file(
                        storage_root,
                        &FileSpec {
                            path: path.clone(),
                            role: None,
                            label: None,
                        },
                        cache,
                        false,
                    )
                    .unwrap_or_else(|_| unreachable_file_view(&path));
                    records.push(primary_record(
                        id,
                        LocalModelKind::Text,
                        display,
                        vec![file],
                        "incompatible",
                        Some(reason),
                        old,
                        None,
                        &path,
                    ));
                }
            },
            Err(reason) => {
                let file = build_file(
                    storage_root,
                    &FileSpec {
                        path: path.clone(),
                        role: None,
                        label: None,
                    },
                    cache,
                    false,
                )
                .unwrap_or_else(|_| unreachable_file_view(&path));
                records.push(primary_record(
                    id,
                    LocalModelKind::Text,
                    display,
                    vec![file],
                    "incompatible",
                    Some(reason),
                    old,
                    None,
                    &path,
                ));
            }
        }
    }
    records
}

pub fn scan_models(
    storage_root: &Path,
    kind: LocalModelKind,
) -> Result<LocalModelKindView, String> {
    let location = ensure_location(storage_root, kind)?;
    let _guard = REGISTRY_LOCK
        .lock()
        .map_err(|_| "реестр моделей недоступен".to_owned())?;
    let mut registry = load_registry(storage_root);
    let existing: HashMap<String, LocalModelView> = registry
        .records
        .iter()
        .filter(|record| record.kind == kind)
        .map(|record| (record.id.clone(), record.clone()))
        .collect();
    let cache = FileCache::from_records(&registry, kind);
    let discovered = match kind {
        LocalModelKind::Image => scan_image(storage_root, &existing, &cache, &registry.ignored),
        LocalModelKind::Video => scan_video(storage_root, &existing, &cache, &registry.ignored),
        LocalModelKind::Music => scan_music(storage_root, &existing, &cache, &registry.ignored),
        LocalModelKind::Cad => scan_cad(storage_root, &existing, &cache, &registry.ignored),
        LocalModelKind::Text => scan_text(storage_root, &existing, &cache, &registry.ignored),
    };
    let discovered_ids: Vec<String> = discovered.iter().map(|record| record.id.clone()).collect();
    let mut records = Vec::new();
    for mut record in registry.records.drain(..) {
        if record.kind != kind {
            records.push(record);
            continue;
        }
        if discovered_ids.contains(&record.id) {
            continue;
        }
        // Импортированная в Ollama модель остаётся у пользователя даже после
        // удаления исходного GGUF: blob уже находится в хранилище Ollama.
        if kind == LocalModelKind::Text && record.ollama_model.is_some() {
            record.status = "ready".to_owned();
            record.compatible = true;
            record.reason = None;
            records.push(record);
        }
    }
    records.extend(discovered);
    records.sort_by(|left, right| {
        left.kind
            .as_str()
            .cmp(right.kind.as_str())
            .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
    });
    registry.schema_version = REGISTRY_SCHEMA_VERSION;
    registry.records = records;
    save_registry(storage_root, &registry)?;
    let at = now_ms();
    set_last_scan(kind, at);
    let models = registry
        .records
        .iter()
        .filter(|record| record.kind == kind)
        .cloned()
        .map(with_live_state)
        .collect();
    Ok(LocalModelKindView {
        kind,
        location,
        models,
        scanned_at_unix_ms: Some(at),
    })
}

pub fn scan_all(storage_root: &Path) {
    for kind in LocalModelKind::ALL {
        let _ = scan_models(storage_root, kind);
    }
}

fn with_live_state(mut record: LocalModelView) -> LocalModelView {
    if record.kind == LocalModelKind::Text && record.ollama_model.is_some() {
        return record;
    }
    let mut changed = false;
    let mut missing = false;
    for file in &record.files {
        match fs::metadata(&file.path) {
            Ok(metadata) => {
                if metadata.len() != file.size_bytes
                    || modified_ms(&metadata) != file.modified_at_unix_ms
                {
                    changed = true;
                }
            }
            Err(_) => missing = true,
        }
    }
    if missing {
        record.status = "missing".to_owned();
        record.compatible = false;
        record.reason = Some(
            "Файл модели не найден по сохранённому пути. Верните файл или нажмите «Обновить»."
                .to_owned(),
        );
    } else if changed && record.status == "ready" {
        record.status = "incompatible".to_owned();
        record.compatible = false;
        record.reason = Some(
            "Файл модели изменился после проверки. Нажмите «Обновить», чтобы проверить его заново."
                .to_owned(),
        );
    }
    record
}

pub fn list_models(storage_root: &Path, kind: LocalModelKind) -> LocalModelKindView {
    let registry = load_registry(storage_root);
    let models = registry
        .records
        .iter()
        .filter(|record| record.kind == kind)
        .cloned()
        .map(with_live_state)
        .collect();
    LocalModelKindView {
        kind,
        location: location(storage_root, kind),
        models,
        scanned_at_unix_ms: last_scan(kind),
    }
}

fn find_record(storage_root: &Path, id: &str) -> Result<LocalModelView, String> {
    let registry = load_registry(storage_root);
    registry
        .records
        .into_iter()
        .find(|record| record.id == id)
        .ok_or_else(|| "Своя модель не найдена в списке. Обновите список.".to_owned())
}

pub fn set_hidden(
    storage_root: &Path,
    id: &str,
    hidden: bool,
) -> Result<Vec<LocalModelView>, String> {
    let _guard = REGISTRY_LOCK
        .lock()
        .map_err(|_| "реестр моделей недоступен".to_owned())?;
    let mut registry = load_registry(storage_root);
    let record = registry
        .records
        .iter_mut()
        .find(|record| record.id == id)
        .ok_or_else(|| "Своя модель не найдена в списке. Обновите список.".to_owned())?;
    record.hidden = hidden;
    let kind = record.kind;
    save_registry(storage_root, &registry)?;
    Ok(registry
        .records
        .iter()
        .filter(|record| record.kind == kind)
        .cloned()
        .map(with_live_state)
        .collect())
}

/// Убирает запись из списка UAW. Сам файл пользователя и модель в Ollama не
/// удаляются. Пока файл не изменился, сканирование не вернёт его в список.
pub fn forget_model(storage_root: &Path, id: &str) -> Result<Vec<LocalModelView>, String> {
    let _guard = REGISTRY_LOCK
        .lock()
        .map_err(|_| "реестр моделей недоступен".to_owned())?;
    let mut registry = load_registry(storage_root);
    let Some(index) = registry.records.iter().position(|record| record.id == id) else {
        return Err("Своя модель не найдена в списке. Обновите список.".to_owned());
    };
    let record = registry.records.remove(index);
    let kind = record.kind;
    if matches!(kind, LocalModelKind::Video | LocalModelKind::Music) {
        registry.ignored.push(IgnoredFile {
            kind,
            relative_path: record.relative_path.clone(),
            size_bytes: record.size_bytes,
            modified_at_unix_ms: record.modified_at_unix_ms,
        });
    } else {
        for file in &record.files {
            registry.ignored.push(IgnoredFile {
                kind,
                relative_path: file.relative_path.clone(),
                size_bytes: file.size_bytes,
                modified_at_unix_ms: file.modified_at_unix_ms,
            });
        }
    }
    if registry.ignored.len() > MAX_IGNORED_ENTRIES {
        let overflow = registry.ignored.len() - MAX_IGNORED_ENTRIES;
        registry.ignored.drain(0..overflow);
    }
    save_registry(storage_root, &registry)?;
    Ok(registry
        .records
        .iter()
        .filter(|record| record.kind == kind)
        .cloned()
        .map(with_live_state)
        .collect())
}

// ---------------------------------------------------------------------------
// Проверка перед запуском задания
// ---------------------------------------------------------------------------

fn live_ready(record: &LocalModelView) -> Result<(), String> {
    let live = with_live_state(record.clone());
    if live.status == "ready" && live.compatible {
        return Ok(());
    }
    Err(format!(
        "Своя модель «{}» недоступна: {}",
        record.name,
        live.reason
            .unwrap_or_else(|| "файл не прошёл проверку.".to_owned())
    ))
}

/// Возвращает проверенную свою модель изображения или понятную ошибку.
pub fn ready_image_model(storage_root: &Path, id: &str) -> Result<LocalModelView, String> {
    let record = find_record(storage_root, id)?;
    if record.kind != LocalModelKind::Image {
        return Err("Указанная модель не относится к изображениям.".to_owned());
    }
    live_ready(&record)?;
    Ok(record)
}

/// Проверяет готовность набора своих файлов видео к запуску.
pub fn ready_video_model(storage_root: &Path, id: &str) -> Result<LocalModelView, String> {
    let record = find_record(storage_root, id)?;
    if record.kind != LocalModelKind::Video {
        return Err("Указанная модель не относится к видео.".to_owned());
    }
    live_ready(&record)?;
    Ok(record)
}

/// Проверяет совместимость весов ACE-Step перед постановкой задания.
pub fn ensure_music_profile(storage_root: &Path) -> Result<(), String> {
    let Some(checkpoints) = music_checkpoints_dir(storage_root) else {
        return Err(
            "ACE-Step 1.5 не установлен: не найдены папка движка и его checkpoints с весами."
                .to_owned(),
        );
    };
    let cache = FileCache {
        by_path: HashMap::new(),
    };
    let inspection = inspect_music(&checkpoints, storage_root, &cache, false);
    if inspection.missing_dirs.is_empty()
        && inspection.invalid.is_empty()
        && !inspection.files.is_empty()
    {
        return Ok(());
    }
    let mut parts = Vec::new();
    if !inspection.missing_dirs.is_empty() {
        parts.push(format!(
            "не хватает папок: {}",
            markdown_list(&inspection.missing_dirs)
        ));
    }
    if !inspection.invalid.is_empty() {
        parts.push(format!(
            "ошибки файлов: {}",
            markdown_list(&inspection.invalid)
        ));
    }
    Err(format!(
        "Свои веса ACE-Step 1.5 не готовы к запуску ({}). Откройте «Расположение моделей» на экране музыки и проверьте профиль turbo.",
        parts.join("; ")
    ))
}

// ---------------------------------------------------------------------------
// Локальные текстовые модели Ollama
// ---------------------------------------------------------------------------

fn slug(value: &str) -> String {
    let mut result = String::new();
    let mut previous_dash = false;
    for character in value.chars() {
        if character.is_ascii_alphanumeric() {
            result.push(character.to_ascii_lowercase());
            previous_dash = false;
        } else if !previous_dash && !result.is_empty() {
            result.push('-');
            previous_dash = true;
        }
        if result.len() >= 60 {
            break;
        }
    }
    while result.ends_with('-') {
        result.pop();
    }
    if result.is_empty() {
        "model".to_owned()
    } else {
        result
    }
}

#[cfg(windows)]
fn hidden_command(program: &Path) -> Command {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut command = Command::new(program);
    command.creation_flags(CREATE_NO_WINDOW);
    command
}

#[cfg(not(windows))]
fn hidden_command(program: &Path) -> Command {
    Command::new(program)
}

/// Импортирует проверенный GGUF в локальную Ollama через `ollama create`.
/// Исходный файл остаётся на месте, временная жёсткая ссылка удаляется.
pub fn import_ollama_model(storage_root: &Path, id: &str) -> Result<LocalModelView, String> {
    let record = find_record(storage_root, id)?;
    if record.kind != LocalModelKind::Text {
        return Err("Указанная модель не относится к локальным текстовым моделям.".to_owned());
    }
    live_ready(&record)?;
    if record.ollama_model.is_some() {
        return Ok(with_live_state(record));
    }
    if !ollama_setup::is_ready() {
        return Err(
            "Ollama не запущена. Запустите локальную Ollama и повторите подключение.".to_owned(),
        );
    }
    let executable = ollama_setup::locate_ollama_server().ok_or_else(|| {
        "Исполняемый файл ollama.exe не найден. Установите Ollama и повторите.".to_owned()
    })?;
    let source = PathBuf::from(&record.path);
    let suffix = id.rsplit('-').next().unwrap_or("local");
    let tag = format!(
        "uaw/{}-{}:latest",
        slug(&record.name),
        &suffix[..suffix.len().min(8)]
    );
    let runtime = storage_root.join("runtime/local-models/ollama").join(id);
    fs::create_dir_all(&runtime)
        .map_err(|error| format!("Не удалось подготовить импорт в Ollama: {error}"))?;
    let link = runtime.join("model.gguf");
    if link.exists() {
        let _ = fs::remove_file(&link);
    }
    fs::hard_link(&source, &link)
        .map_err(|error| format!("Не удалось подготовить файл GGUF для Ollama: {error}"))?;
    let modelfile = runtime.join("Modelfile");
    fs::write(&modelfile, "FROM ./model.gguf\n")
        .map_err(|error| format!("Не удалось записать Modelfile: {error}"))?;
    let output = hidden_command(&executable)
        .arg("create")
        .arg(&tag)
        .arg("-f")
        .arg("Modelfile")
        .current_dir(&runtime)
        .env(
            "OLLAMA_HOST",
            format!(
                "{}:{}",
                ollama_setup::OLLAMA_HOST,
                ollama_setup::OLLAMA_PORT
            ),
        )
        .stdin(Stdio::null())
        .output();
    let _ = fs::remove_file(&link);
    let output = match output {
        Ok(output) => output,
        Err(error) => return Err(format!("Не удалось запустить ollama.exe: {error}")),
    };
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let detail = format!("{} {}", stderr.trim(), stdout.trim());
        let detail: String = detail.chars().take(400).collect();
        return Err(format!(
            "Ollama не смогла подключить модель: {}",
            if detail.is_empty() {
                "неизвестная ошибка".to_owned()
            } else {
                detail
            }
        ));
    }
    let installed = crate::ollama_models::list_installed_models().unwrap_or_default();
    if !installed.iter().any(|name| name == &tag) {
        return Err(format!(
            "Ollama завершила импорт, но модель {tag} не появилась в списке установленных."
        ));
    }
    let _guard = REGISTRY_LOCK
        .lock()
        .map_err(|_| "реестр моделей недоступен".to_owned())?;
    let mut registry = load_registry(storage_root);
    if let Some(stored) = registry.records.iter_mut().find(|item| item.id == id) {
        stored.ollama_model = Some(tag);
        stored.verified_at_unix_ms = now_ms();
    }
    save_registry(storage_root, &registry)?;
    drop(registry);
    drop(_guard);
    let updated = find_record(storage_root, id)?;
    Ok(with_live_state(updated))
}

/// Строки своих текстовых моделей для выбора рядом с каталогом Ollama.
pub fn ollama_catalog_entries(
    storage_root: &Path,
) -> Vec<crate::ollama_models::OllamaModelCatalogEntry> {
    let registry = load_registry(storage_root);
    registry
        .records
        .iter()
        .filter(|record| record.kind == LocalModelKind::Text && !record.hidden)
        .filter_map(|record| {
            let ollama_model = record.ollama_model.as_ref()?;
            Some(crate::ollama_models::OllamaModelCatalogEntry {
                id: ollama_model.clone(),
                display_name: record.name.clone(),
                parameters: "GGUF".to_owned(),
                size_bytes: record.size_bytes,
                min_ram_bytes: 0,
                recommended_vram_bytes: 0,
                source_url: record.path.clone(),
                recommended: false,
                installed: true,
                custom: true,
                path: Some(record.path.clone()),
                sha256: Some(record.sha256.clone()),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn sparse_tensors(path: &Path, tensors: &[(&str, &[u64])], tensor_bytes: u64) {
        let mut header = serde_json::Map::new();
        for (index, (name, shape)) in tensors.iter().enumerate() {
            let end = if index == 0 { tensor_bytes } else { 0 };
            header.insert(
                (*name).to_owned(),
                serde_json::json!({
                    "dtype": "F16",
                    "shape": shape,
                    "data_offsets": [0, end]
                }),
            );
        }
        let header = Value::Object(header).to_string();
        let mut file = File::create(path).expect("create model");
        file.write_all(&(header.len() as u64).to_le_bytes())
            .expect("write header length");
        file.write_all(header.as_bytes()).expect("write header");
        file.set_len(8 + header.len() as u64 + tensor_bytes)
            .expect("set length");
    }

    fn sparse_model(path: &Path, tensor_bytes: u64) {
        sparse_tensors(path, &[("weight", &[1, tensor_bytes / 2])], tensor_bytes);
    }

    fn image_checkpoint_model(path: &Path, tensor_bytes: u64) {
        sparse_tensors(
            path,
            &[
                (
                    "model.diffusion_model.input_blocks.0.0.weight",
                    &[320, 4, 3, 3],
                ),
                ("first_stage_model.decoder.conv_in.weight", &[512, 4, 3, 3]),
                (
                    "cond_stage_model.transformer.text_model.embeddings.token_embedding.weight",
                    &[49_408, 768],
                ),
            ],
            tensor_bytes,
        );
    }

    fn video_role_model(path: &Path, directory: &str, tensor_bytes: u64) {
        match directory {
            "diffusion_models" => sparse_tensors(
                path,
                &[
                    ("patch_embedding.weight", &[3072, 48, 1, 2, 2]),
                    ("text_embedding.0.weight", &[3072, 4096]),
                    ("time_embedding.0.weight", &[3072, 256]),
                    ("blocks.0.self_attn.q.weight", &[3072, 3072]),
                    ("head.head.weight", &[16, 3072]),
                ],
                tensor_bytes,
            ),
            "text_encoders" => sparse_tensors(
                path,
                &[
                    ("shared.weight", &[32_128, 4096]),
                    (
                        "encoder.block.0.layer.0.SelfAttention.q.weight",
                        &[64, 4096],
                    ),
                    ("encoder.final_layer_norm.weight", &[4096]),
                ],
                tensor_bytes,
            ),
            "vae" => sparse_tensors(
                path,
                &[
                    ("conv1.weight", &[96, 96, 1, 1, 1]),
                    ("encoder.conv1.weight", &[160, 12, 3, 3, 3]),
                    ("decoder.conv1.weight", &[1024, 48, 3, 3, 3]),
                    ("decoder.head.2.weight", &[12, 256, 3, 3, 3]),
                ],
                tensor_bytes,
            ),
            _ => panic!("unknown video role fixture: {directory}"),
        }
    }

    fn music_role_model(path: &Path, directory: &str, tensor_bytes: u64) {
        match directory {
            "acestep-v15-turbo" => sparse_tensors(
                path,
                &[
                    ("decoder.condition_embedder.weight", &[2048, 2048]),
                    ("decoder.layers.0.cross_attn.q_proj.weight", &[2048, 2048]),
                ],
                tensor_bytes,
            ),
            "vae" => sparse_tensors(
                path,
                &[
                    ("decoder.block.0.conv_t1.weight_v", &[2048, 1024, 20]),
                    ("decoder.block.0.res_unit1.conv1.weight_v", &[1024, 1024, 7]),
                    ("decoder.block.0.snake1.alpha", &[1, 1024, 1]),
                ],
                tensor_bytes,
            ),
            "Qwen3-Embedding-0.6B" => sparse_tensors(
                path,
                &[
                    ("embed_tokens.weight", &[151_669, 1024]),
                    ("layers.0.self_attn.q_proj.weight", &[2048, 1024]),
                    ("layers.0.mlp.gate_proj.weight", &[3072, 1024]),
                ],
                tensor_bytes,
            ),
            "acestep-5Hz-lm-0.6B" => sparse_tensors(
                path,
                &[
                    ("model.embed_tokens.weight", &[217_204, 1024]),
                    ("model.layers.0.self_attn.q_proj.weight", &[2048, 1024]),
                    ("model.layers.0.mlp.gate_proj.weight", &[3072, 1024]),
                ],
                tensor_bytes,
            ),
            _ => panic!("unknown music role fixture: {directory}"),
        }
    }

    fn write_gguf_string(file: &mut File, value: &str) {
        file.write_all(&(value.len() as u64).to_le_bytes())
            .expect("string length");
        file.write_all(value.as_bytes()).expect("string value");
    }

    fn gguf_with_architecture(path: &Path, architecture: Option<&str>) {
        let mut file = File::create(path).expect("create gguf");
        file.write_all(b"GGUF").expect("magic");
        file.write_all(&3u32.to_le_bytes()).expect("version");
        file.write_all(&1u64.to_le_bytes()).expect("tensors");
        file.write_all(&(u64::from(architecture.is_some())).to_le_bytes())
            .expect("kv");
        if let Some(architecture) = architecture {
            write_gguf_string(&mut file, "general.architecture");
            file.write_all(&8u32.to_le_bytes()).expect("string type");
            write_gguf_string(&mut file, architecture);
        }
        file.set_len(MIN_MODEL_BYTES).expect("set length");
    }

    fn gguf(path: &Path) {
        gguf_with_architecture(path, Some("llama"));
    }

    #[test]
    fn safetensors_validation_accepts_real_header_and_rejects_junk_and_pickle() {
        let dir = tempfile::tempdir().expect("tempdir");
        let good = dir.path().join("model.safetensors");
        sparse_model(&good, MIN_MODEL_BYTES);
        validate_safetensors(&good).expect("valid safetensors");

        let junk = dir.path().join("junk.safetensors");
        fs::write(&junk, vec![0u8; MIN_MODEL_BYTES as usize]).expect("junk");
        assert!(validate_safetensors(&junk)
            .expect_err("junk")
            .contains("safetensors"));

        let tiny = dir.path().join("tiny.safetensors");
        fs::write(&tiny, b"small").expect("tiny");
        assert!(validate_safetensors(&tiny)
            .expect_err("tiny")
            .contains("мал"));

        let zip = dir.path().join("pickle.safetensors");
        let mut file = File::create(&zip).expect("zip");
        file.write_all(b"PK\x03\x04").expect("zip magic");
        file.set_len(MIN_MODEL_BYTES).expect("length");
        assert!(validate_safetensors(&zip).is_err());
    }

    #[test]
    fn gguf_validation_checks_magic_version_size_and_counts() {
        let dir = tempfile::tempdir().expect("tempdir");
        let good = dir.path().join("model.gguf");
        gguf(&good);
        validate_gguf(&good).expect("valid gguf");

        let bad = dir.path().join("bad.gguf");
        let mut file = File::create(&bad).expect("bad");
        file.write_all(b"NOTGGUF").expect("bad magic");
        file.set_len(MIN_MODEL_BYTES).expect("length");
        assert!(validate_gguf(&bad).expect_err("bad").contains("GGUF"));
    }

    #[test]
    fn gguf_validation_requires_a_text_capable_architecture() {
        let dir = tempfile::tempdir().expect("tempdir");
        let image = dir.path().join("clip.gguf");
        gguf_with_architecture(&image, Some("clip"));
        let error = validate_gguf(&image).expect_err("CLIP must be rejected for text");
        assert!(error.contains("clip"), "{error}");
        assert!(error.contains("текстовой модели"), "{error}");

        let unknown = dir.path().join("unknown.gguf");
        gguf_with_architecture(&unknown, None);
        let error = validate_gguf(&unknown).expect_err("architecture is required");
        assert!(error.contains("general.architecture"), "{error}");

        let qwen = dir.path().join("qwen.gguf");
        gguf_with_architecture(&qwen, Some("qwen3"));
        validate_gguf(&qwen).expect("Qwen3 text architecture");
    }

    #[test]
    fn image_scan_registers_own_model_with_provenance_and_survives_reload() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let models = ensure_location(root, LocalModelKind::Image).expect("location");
        let folder = PathBuf::from(&models.directories[0].path);
        let file = folder.join("my-style.safetensors");
        image_checkpoint_model(&file, MIN_MODEL_BYTES);

        let first = scan_models(root, LocalModelKind::Image).expect("scan");
        let record = first
            .models
            .iter()
            .find(|item| item.name == "my-style")
            .expect("record");
        assert_eq!(record.status, "ready");
        assert!(record.compatible && record.custom);
        assert_eq!(record.size_bytes, fs::metadata(&file).expect("meta").len());
        assert_eq!(record.sha256.len(), 64);
        assert!(record.path.ends_with("my-style.safetensors"));
        assert_eq!(record.files.len(), 1);

        let again = list_models(root, LocalModelKind::Image);
        assert_eq!(again.models.len(), 1);
        assert_eq!(again.models[0].sha256, record.sha256);
        assert_eq!(
            again.models[0].verified_at_unix_ms,
            record.verified_at_unix_ms
        );
    }

    #[test]
    fn image_scan_rejects_a_text_checkpoint_even_with_safetensors_extension() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let location = ensure_location(root, LocalModelKind::Image).expect("location");
        let folder = PathBuf::from(&location.directories[0].path);
        let file = folder.join("qwen-chat.safetensors");
        sparse_tensors(
            &file,
            &[
                ("model.embed_tokens.weight", &[151_936, 1536]),
                ("model.layers.0.self_attn.q_proj.weight", &[1536, 1536]),
                ("model.layers.0.mlp.gate_proj.weight", &[8960, 1536]),
                ("model.norm.weight", &[1536]),
            ],
            MIN_MODEL_BYTES,
        );

        let scanned = scan_models(root, LocalModelKind::Image).expect("scan");
        let record = scanned
            .models
            .iter()
            .find(|item| item.name == "qwen-chat")
            .expect("record");
        assert_eq!(record.status, "incompatible");
        let reason = record.reason.as_deref().unwrap_or_default();
        assert!(reason.contains("checkpoint модели изображений"), "{reason}");
        assert!(reason.contains("VAE"), "{reason}");
        assert!(ready_image_model(root, &record.id).is_err());
    }

    #[test]
    fn bad_image_file_is_rejected_and_hide_forget_never_delete_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let location = ensure_location(root, LocalModelKind::Image).expect("location");
        let folder = PathBuf::from(&location.directories[0].path);
        let bad = folder.join("broken.safetensors");
        fs::write(&bad, vec![1u8; 1024]).expect("bad file");
        let scanned = scan_models(root, LocalModelKind::Image).expect("scan");
        let record = scanned
            .models
            .iter()
            .find(|item| item.name == "broken")
            .expect("record");
        assert_eq!(record.status, "incompatible");
        assert!(record.reason.as_deref().unwrap_or_default().contains("мал"));

        let hidden = set_hidden(root, &record.id, true).expect("hide");
        assert!(hidden
            .iter()
            .any(|item| item.id == record.id && item.hidden));
        assert!(bad.is_file());
        let forgotten = forget_model(root, &record.id).expect("forget");
        assert!(forgotten.iter().all(|item| item.id != record.id));
        assert!(bad.is_file());
        let rescan = scan_models(root, LocalModelKind::Image).expect("rescan");
        assert!(rescan.models.iter().all(|item| item.id != record.id));
    }

    #[test]
    fn custom_image_catalog_ignores_builtin_names_and_manager_removal_is_safe() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let location = ensure_location(root, LocalModelKind::Image).expect("location");
        let folder = PathBuf::from(&location.directories[0].path);
        fs::write(folder.join("notes.txt"), b"hello").expect("text");
        let scanned = scan_models(root, LocalModelKind::Image).expect("scan");
        let record = scanned
            .models
            .iter()
            .find(|item| item.name == "notes")
            .expect("record");
        assert_eq!(record.status, "incompatible");
        assert!(record
            .reason
            .as_deref()
            .unwrap_or_default()
            .contains(".safetensors"));
    }

    #[test]
    fn video_profile_accepts_three_own_files_and_reports_missing_ones() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let location = ensure_location(root, LocalModelKind::Video).expect("location");
        let base = comfy_models_dir(root);
        let model = &crate::video::catalog()[0];
        let first = base
            .join(model.files[0].directory)
            .join(model.files[0].file_name);
        video_role_model(&first, model.files[0].directory, MIN_MODEL_BYTES);
        let partial = scan_models(root, LocalModelKind::Video).expect("scan");
        let record = partial
            .models
            .iter()
            .find(|item| item.id == VIDEO_CUSTOM_ID)
            .expect("custom video");
        assert_eq!(record.status, "incompatible");
        assert!(record
            .reason
            .as_deref()
            .unwrap_or_default()
            .contains("Не хватает файлов"));
        assert_eq!(location.directories.len(), 3);

        for file in &model.files[1..] {
            video_role_model(
                &base.join(file.directory).join(file.file_name),
                file.directory,
                MIN_MODEL_BYTES,
            );
        }
        let ready = scan_models(root, LocalModelKind::Video).expect("scan ready");
        let record = ready
            .models
            .iter()
            .find(|item| item.id == VIDEO_CUSTOM_ID)
            .expect("custom video");
        assert_eq!(record.status, "ready", "{:?}", record.reason);
        assert_eq!(record.files.len(), 3);
        ready_video_model(root, VIDEO_CUSTOM_ID).expect("ready for job");
    }

    #[test]
    fn video_roles_reject_a_text_model_with_the_expected_file_name() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        ensure_location(root, LocalModelKind::Video).expect("location");
        let base = comfy_models_dir(root);
        let model = &crate::video::catalog()[0];
        let diffusion = base
            .join(model.files[0].directory)
            .join(model.files[0].file_name);
        sparse_tensors(
            &diffusion,
            &[
                ("model.embed_tokens.weight", &[151_936, 1536]),
                ("model.layers.0.self_attn.q_proj.weight", &[1536, 1536]),
                ("model.norm.weight", &[1536]),
            ],
            MIN_MODEL_BYTES,
        );
        for file in &model.files[1..] {
            video_role_model(
                &base.join(file.directory).join(file.file_name),
                file.directory,
                MIN_MODEL_BYTES,
            );
        }

        let scanned = scan_models(root, LocalModelKind::Video).expect("scan");
        let record = scanned
            .models
            .iter()
            .find(|item| item.id == VIDEO_CUSTOM_ID)
            .expect("custom video");
        assert_eq!(record.status, "incompatible");
        let reason = record.reason.as_deref().unwrap_or_default();
        assert!(reason.contains("Wan2.2 TI2V-5B"), "{reason}");
        assert!(reason.contains("patch_embedding.weight"), "{reason}");
        assert!(ready_video_model(root, VIDEO_CUSTOM_ID).is_err());
    }

    #[test]
    fn video_rejects_unknown_file_with_clear_reason() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        ensure_location(root, LocalModelKind::Video).expect("location");
        let extra = comfy_models_dir(root)
            .join("diffusion_models")
            .join("other-model.safetensors");
        fs::write(&extra, vec![0u8; MIN_MODEL_BYTES as usize]).expect("extra");
        let scanned = scan_models(root, LocalModelKind::Video).expect("scan");
        let record = scanned
            .models
            .iter()
            .find(|item| item.name == "other-model")
            .expect("extra record");
        assert_eq!(record.status, "incompatible");
        assert!(record
            .reason
            .as_deref()
            .unwrap_or_default()
            .contains("Wan2.2"));
    }

    #[test]
    fn music_profile_requires_pinned_directories_and_valid_safetensors() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let install = root.join("engines/acestep/ace-portable");
        fs::create_dir_all(install.join("acestep")).expect("engine");
        fs::create_dir_all(install.join("python_embeded")).expect("python");
        fs::write(install.join("acestep/api_server.py"), b"# stub").expect("api");
        fs::write(install.join("python_embeded/python.exe"), b"stub").expect("exe");
        let checkpoints = install.join("checkpoints");
        fs::create_dir_all(checkpoints.join("acestep-v15-turbo")).expect("dir");
        fs::write(checkpoints.join("acestep-v15-turbo/config.json"), b"{}").expect("config");
        music_role_model(
            &checkpoints.join("acestep-v15-turbo/model.safetensors"),
            "acestep-v15-turbo",
            MIN_MODEL_BYTES,
        );
        let scanned = scan_models(root, LocalModelKind::Music).expect("scan");
        let record = scanned
            .models
            .iter()
            .find(|item| item.id == MUSIC_CUSTOM_ID)
            .expect("music record");
        assert_eq!(record.status, "incompatible");
        assert!(record.reason.as_deref().unwrap_or_default().contains("vae"));

        for (directory, _) in MUSIC_PROFILE_DIRS {
            let folder = checkpoints.join(directory);
            fs::create_dir_all(&folder).expect("folder");
            fs::write(folder.join("config.json"), b"{}").expect("config");
            music_role_model(
                &folder.join("model.safetensors"),
                directory,
                MIN_MODEL_BYTES,
            );
        }
        let ready = scan_models(root, LocalModelKind::Music).expect("rescan");
        let record = ready
            .models
            .iter()
            .find(|item| item.id == MUSIC_CUSTOM_ID)
            .expect("music record");
        assert_eq!(record.status, "ready", "{:?}", record.reason);
        assert_eq!(record.sha256.len(), 64);
        ensure_music_profile(root).expect("profile ready");
    }

    #[test]
    fn music_profile_rejects_swapped_embedding_and_language_models() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let install = root.join("engines/acestep/ace-portable");
        fs::create_dir_all(install.join("acestep")).expect("engine");
        fs::create_dir_all(install.join("python_embeded")).expect("python");
        fs::write(install.join("acestep/api_server.py"), b"# stub").expect("api");
        fs::write(install.join("python_embeded/python.exe"), b"stub").expect("exe");
        let checkpoints = install.join("checkpoints");
        for (directory, _) in MUSIC_PROFILE_DIRS {
            let folder = checkpoints.join(directory);
            fs::create_dir_all(&folder).expect("folder");
            fs::write(folder.join("config.json"), b"{}").expect("config");
            let fixture_directory = if *directory == "acestep-5Hz-lm-0.6B" {
                "Qwen3-Embedding-0.6B"
            } else {
                directory
            };
            music_role_model(
                &folder.join("model.safetensors"),
                fixture_directory,
                MIN_MODEL_BYTES,
            );
        }

        let scanned = scan_models(root, LocalModelKind::Music).expect("scan");
        let record = scanned
            .models
            .iter()
            .find(|item| item.id == MUSIC_CUSTOM_ID)
            .expect("music record");
        assert_eq!(record.status, "incompatible");
        let reason = record.reason.as_deref().unwrap_or_default();
        assert!(reason.contains("acestep-5Hz-lm-0.6B"), "{reason}");
        assert!(ensure_music_profile(root).is_err());
    }

    #[test]
    fn cad_scan_marks_dropped_model_own_and_rejects_broken_signature() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let location = ensure_location(root, LocalModelKind::Cad).expect("location");
        let folder = PathBuf::from(&location.directories[0].path);
        fs::write(
            folder.join("cube.stl"),
            b"solid cube\nfacet normal 0 0 1\nendsolid cube\n",
        )
        .expect("stl");
        fs::write(folder.join("broken.glb"), b"not a glb").expect("broken");
        fs::write(
            folder.join("0123456789abcdef.stl"),
            b"solid x\nfacet normal 0 0 1",
        )
        .expect("imported");
        let scanned = scan_models(root, LocalModelKind::Cad).expect("scan");
        assert!(scanned
            .models
            .iter()
            .any(|item| item.name == "cube.stl" && item.status == "ready"));
        assert!(scanned
            .models
            .iter()
            .any(|item| item.name == "broken.glb" && item.status == "incompatible"));
        assert!(scanned
            .models
            .iter()
            .all(|item| item.name != "0123456789abcdef.stl"));
    }

    #[test]
    fn text_scan_validates_gguf_and_tracks_connected_state() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let location = ensure_location(root, LocalModelKind::Text).expect("location");
        let folder = PathBuf::from(&location.directories[0].path);
        gguf(&folder.join("my-qwen.gguf"));
        fs::write(folder.join("readme.txt"), b"not a model").expect("text");
        let scanned = scan_models(root, LocalModelKind::Text).expect("scan");
        assert_eq!(scanned.models.len(), 1);
        let record = &scanned.models[0];
        assert_eq!(record.status, "ready");
        assert_eq!(record.name, "my-qwen");
        assert!(record.ollama_model.is_none());
        assert!(ollama_catalog_entries(root).is_empty());
    }
}
