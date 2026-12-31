//! Каталог моделей изображений и подготовка проверенных workflow ComfyUI.
//!
//! Веса не входят в установщик. UAW скачивает только закреплённые в каталоге
//! файлы, продолжает прерванную загрузку, сверяет размер и SHA-256 и хранит
//! отдельную отметку проверки. Сгенерированный workflow использует только
//! локальный ComfyUI и загруженный файл из управляемого каталога моделей.

use crate::hardware::{DataStatus, GpuKind, HardwareReport};
use crate::installer::{
    download_file_with_retries_cancellable, ensure_free_space, format_bytes_ru,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const GIB: u64 = 1024 * 1024 * 1024;
const MIB: u64 = 1024 * 1024;
pub const IMAGE_MODELS_DIR: &str = "engine-data/comfyui/models/checkpoints";

#[derive(Debug, Clone, Serialize)]
pub struct ImageModelSpec {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub file_name: &'static str,
    pub url: &'static str,
    pub homepage: &'static str,
    pub license: &'static str,
    pub sha256: &'static str,
    pub size_bytes: u64,
    pub min_ram_bytes: u64,
    pub recommended_vram_bytes: u64,
    pub recommended_width: u32,
    pub recommended_height: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct ImageModelView {
    pub id: String,
    pub name: String,
    pub description: String,
    pub file_name: String,
    pub homepage: String,
    pub license: String,
    pub sha256: String,
    pub size_bytes: u64,
    pub min_ram_bytes: u64,
    pub recommended_vram_bytes: u64,
    pub recommended_width: u32,
    pub recommended_height: u32,
    pub installed: bool,
    pub integrity: String,
    pub compatible: bool,
    pub resource_state: String,
    pub resource_note: String,
    pub recommended: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ImageModelCatalogView {
    pub schema_version: String,
    pub recommended_id: String,
    pub models: Vec<ImageModelView>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ImageModelDownloadProgress {
    pub model_id: String,
    pub phase: String,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ImageModelDownloadResult {
    pub model_id: String,
    pub file_name: String,
    pub path: String,
    pub size_bytes: u64,
    pub sha256: String,
    pub already_installed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImageGenerationRequest {
    pub model_id: String,
    pub prompt: String,
    #[serde(default)]
    pub negative_prompt: String,
    pub width: u32,
    pub height: u32,
    pub steps: u32,
    pub cfg_scale: f64,
    pub seed: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct InstalledMarker {
    model_id: String,
    sha256: String,
    size_bytes: u64,
    verified_at_unix_ms: u64,
}

/// Проверенные модели изображений, совместимые с CheckpointLoaderSimple.
pub fn catalog() -> &'static [ImageModelSpec] {
    static CATALOG: std::sync::OnceLock<Vec<ImageModelSpec>> = std::sync::OnceLock::new();
    CATALOG.get_or_init(|| {
        vec![
            ImageModelSpec {
                id: "sd15-fp16",
                name: "Stable Diffusion 1.5 FP16",
                description: "Универсальная компактная модель для первого запуска: портреты, предметы, иллюстрации и фоны.",
                file_name: "v1-5-pruned-emaonly-fp16.safetensors",
                url: "https://huggingface.co/Comfy-Org/stable-diffusion-1.5/resolve/main/v1-5-pruned-emaonly-fp16.safetensors",
                homepage: "https://huggingface.co/Comfy-Org/stable-diffusion-1.5",
                license: "CreativeML OpenRAIL-M",
                sha256: "e9476a13728cd75d8279f6ec8bad753a66a1957ca375a1464dc63b37db6e3916",
                size_bytes: 2_132_696_762,
                min_ram_bytes: 8 * GIB,
                recommended_vram_bytes: 4 * GIB,
                recommended_width: 512,
                recommended_height: 512,
            },
            ImageModelSpec {
                id: "interior-fp16",
                name: "Interior Design FP16",
                description: "Модель для интерьеров и архитектурных визуализаций на той же базе Stable Diffusion 1.5.",
                file_name: "interiordesignsuperm_v2.safetensors",
                url: "https://huggingface.co/Comfy-Org/stable-diffusion-1.5/resolve/main/interiordesignsuperm_v2.safetensors",
                homepage: "https://huggingface.co/Comfy-Org/stable-diffusion-1.5",
                license: "CreativeML OpenRAIL-M",
                sha256: "febd4483167b22ba467689dcc6289e63a6ebf484425be2c0a6e1b1f6ebbd7adf",
                size_bytes: 2_132_625_644,
                min_ram_bytes: 8 * GIB,
                recommended_vram_bytes: 4 * GIB,
                recommended_width: 512,
                recommended_height: 512,
            },
        ]
    })
}

pub fn find_model(model_id: &str) -> Result<&'static ImageModelSpec, String> {
    catalog()
        .iter()
        .find(|model| model.id == model_id)
        .ok_or_else(|| format!("unknown image model: {model_id}"))
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_millis().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0)
}

fn model_directory(storage_root: &Path) -> PathBuf {
    storage_root.join(IMAGE_MODELS_DIR)
}

pub fn model_path(storage_root: &Path, model: &ImageModelSpec) -> PathBuf {
    model_directory(storage_root).join(model.file_name)
}

fn marker_path(storage_root: &Path, model: &ImageModelSpec) -> PathBuf {
    model_directory(storage_root).join(format!("{}.uaw.json", model.file_name))
}

fn marker_matches(storage_root: &Path, model: &ImageModelSpec, path: &Path) -> bool {
    let Ok(metadata) = fs::metadata(path) else {
        return false;
    };
    if metadata.len() != model.size_bytes {
        return false;
    }
    let Ok(bytes) = fs::read(marker_path(storage_root, model)) else {
        return false;
    };
    serde_json::from_slice::<InstalledMarker>(&bytes).is_ok_and(|marker| {
        marker.model_id == model.id
            && marker.sha256 == model.sha256
            && marker.size_bytes == model.size_bytes
    })
}

pub fn model_integrity(storage_root: &Path, model: &ImageModelSpec) -> &'static str {
    let path = model_path(storage_root, model);
    if !path.is_file() {
        "not_installed"
    } else if marker_matches(storage_root, model, &path) {
        "ok"
    } else {
        "untracked"
    }
}

fn dedicated_vram_bytes(report: &HardwareReport) -> Option<u64> {
    report
        .gpus
        .iter()
        .filter(|gpu| gpu.kind != GpuKind::Software)
        .filter(|gpu| gpu.memory_status == DataStatus::Available)
        .filter_map(|gpu| gpu.adapter_ram_bytes)
        .max()
}

fn resource_assessment(
    model: &ImageModelSpec,
    hardware: Option<&HardwareReport>,
) -> (bool, &'static str, String) {
    let Some(report) = hardware else {
        return (
            true,
            "unknown",
            "Оборудование ещё не проверено. UAW допустит запуск, но не сможет оценить скорость."
                .to_owned(),
        );
    };
    let Some(ram) = report.ram_bytes else {
        return (
            true,
            "unknown",
            "Объём RAM неизвестен. Модель может работать медленнее или не поместиться в память."
                .to_owned(),
        );
    };
    if ram < model.min_ram_bytes {
        return (
            false,
            "insufficient",
            format!(
                "Нужно не менее {} RAM, доступно {}. Выберите другую модель или добавьте память.",
                format_bytes_ru(model.min_ram_bytes),
                format_bytes_ru(ram)
            ),
        );
    }
    match dedicated_vram_bytes(report) {
        Some(vram) if vram >= model.recommended_vram_bytes => (
            true,
            "ready",
            format!(
                "Видеопамяти {} достаточно для быстрой локальной генерации.",
                format_bytes_ru(vram)
            ),
        ),
        Some(vram) => (
            true,
            "limited",
            format!(
                "Видеопамяти {} может не хватить. Генерация возможна, но ComfyUI может использовать RAM и работать медленнее.",
                format_bytes_ru(vram)
            ),
        ),
        None => (
            true,
            "limited",
            "Дискретная видеопамять не подтверждена. Генерация возможна в режиме CPU, но будет заметно медленнее."
                .to_owned(),
        ),
    }
}

pub fn catalog_view(hardware: Option<&HardwareReport>) -> ImageModelCatalogView {
    let mut models = Vec::new();
    for model in catalog() {
        let (compatible, resource_state, resource_note) = resource_assessment(model, hardware);
        models.push(ImageModelView {
            id: model.id.to_owned(),
            name: model.name.to_owned(),
            description: model.description.to_owned(),
            file_name: model.file_name.to_owned(),
            homepage: model.homepage.to_owned(),
            license: model.license.to_owned(),
            sha256: model.sha256.to_owned(),
            size_bytes: model.size_bytes,
            min_ram_bytes: model.min_ram_bytes,
            recommended_vram_bytes: model.recommended_vram_bytes,
            recommended_width: model.recommended_width,
            recommended_height: model.recommended_height,
            installed: false,
            integrity: "not_installed".to_owned(),
            compatible,
            resource_state: resource_state.to_owned(),
            resource_note,
            recommended: model.id == "sd15-fp16",
        });
    }
    ImageModelCatalogView {
        schema_version: "1.0".to_owned(),
        recommended_id: "sd15-fp16".to_owned(),
        models,
    }
}

/// Версия каталога для конкретного корня данных. Хранится отдельно от
/// каталога движков, потому что веса пользователя не являются компонентом
/// приложения и могут быть удалены независимо.
pub fn catalog_view_for_storage(
    storage_root: &Path,
    hardware: Option<&HardwareReport>,
) -> ImageModelCatalogView {
    let mut view = catalog_view(hardware);
    for entry in &mut view.models {
        let Ok(model) = find_model(&entry.id) else {
            continue;
        };
        let integrity = model_integrity(storage_root, model);
        entry.installed = integrity == "ok";
        entry.integrity = integrity.to_owned();
    }
    view
}

fn sha256_file_cancellable(path: &Path, cancel: &AtomicBool) -> Result<String, String> {
    let mut file = File::open(path)
        .map_err(|error| format!("image-model-integrity: cannot open model: {error}"))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; MIB as usize];
    loop {
        if cancel.load(Ordering::SeqCst) {
            return Err("image-model-cancelled: operation was cancelled".to_owned());
        }
        let read = file
            .read(&mut buffer)
            .map_err(|error| format!("image-model-integrity: checksum failed: {error}"))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

fn write_marker(storage_root: &Path, model: &ImageModelSpec) -> Result<(), String> {
    let marker = InstalledMarker {
        model_id: model.id.to_owned(),
        sha256: model.sha256.to_owned(),
        size_bytes: model.size_bytes,
        verified_at_unix_ms: now_ms(),
    };
    let path = marker_path(storage_root, model);
    let temporary = path.with_extension("json.tmp");
    fs::write(
        &temporary,
        serde_json::to_vec_pretty(&marker).map_err(|error| error.to_string())?,
    )
    .map_err(|error| format!("image-model-integrity: cannot save verification: {error}"))?;
    if path.exists() {
        fs::remove_file(&path).map_err(|error| {
            format!("image-model-integrity: cannot replace verification: {error}")
        })?;
    }
    fs::rename(&temporary, &path)
        .map_err(|error| format!("image-model-integrity: cannot finalize verification: {error}"))
}

/// Скачивает модель с продолжением, проверяет SHA-256 и только после этого
/// переносит файл в каталог моделей ComfyUI.
pub fn download_model<F>(
    storage_root: &Path,
    model_id: &str,
    cancel: &AtomicBool,
    mut on_progress: F,
) -> Result<ImageModelDownloadResult, String>
where
    F: FnMut(ImageModelDownloadProgress),
{
    let model = find_model(model_id)?;
    let final_path = model_path(storage_root, model);
    if model_integrity(storage_root, model) == "ok" {
        on_progress(ImageModelDownloadProgress {
            model_id: model.id.to_owned(),
            phase: "done".to_owned(),
            downloaded_bytes: model.size_bytes,
            total_bytes: model.size_bytes,
            message: "Модель уже загружена и проверена".to_owned(),
        });
        return Ok(ImageModelDownloadResult {
            model_id: model.id.to_owned(),
            file_name: model.file_name.to_owned(),
            path: final_path.to_string_lossy().to_string(),
            size_bytes: model.size_bytes,
            sha256: model.sha256.to_owned(),
            already_installed: true,
        });
    }
    if cancel.load(Ordering::SeqCst) {
        return Err("image-model-cancelled: operation was cancelled".to_owned());
    }
    let downloads = storage_root.join("downloads").join("models");
    fs::create_dir_all(&downloads)
        .map_err(|error| format!("image-model-destination: cannot create downloads: {error}"))?;
    ensure_free_space(&downloads, model.size_bytes, model.name)?;
    let partial = downloads.join(format!("{}.part", model.file_name));
    on_progress(ImageModelDownloadProgress {
        model_id: model.id.to_owned(),
        phase: "download".to_owned(),
        downloaded_bytes: fs::metadata(&partial).map(|item| item.len()).unwrap_or(0),
        total_bytes: model.size_bytes,
        message: format!("Загрузка модели {}", model.name),
    });
    let mut last_report = 0u64;
    let downloaded = download_file_with_retries_cancellable(
        model.url,
        &partial,
        Some(model.size_bytes),
        cancel,
        |downloaded, total| {
            let total = total.unwrap_or(model.size_bytes);
            if downloaded == total || downloaded.saturating_sub(last_report) >= 2 * MIB {
                last_report = downloaded;
                on_progress(ImageModelDownloadProgress {
                    model_id: model.id.to_owned(),
                    phase: "download".to_owned(),
                    downloaded_bytes: downloaded,
                    total_bytes: total,
                    message: format!("Загрузка модели {}", model.name),
                });
            }
        },
    )
    .map_err(|error| {
        if error == "download cancelled" {
            "image-model-cancelled: operation was cancelled".to_owned()
        } else {
            format!("image-model-download: {error}")
        }
    })?;
    if downloaded != model.size_bytes {
        return Err(format!(
            "image-model-integrity: downloaded {downloaded} bytes, expected {}",
            model.size_bytes
        ));
    }
    on_progress(ImageModelDownloadProgress {
        model_id: model.id.to_owned(),
        phase: "verifying".to_owned(),
        downloaded_bytes: downloaded,
        total_bytes: model.size_bytes,
        message: "Проверка SHA-256 модели".to_owned(),
    });
    let actual = sha256_file_cancellable(&partial, cancel)?;
    if !actual.eq_ignore_ascii_case(model.sha256) {
        let _ = fs::remove_file(&partial);
        return Err(format!(
            "image-model-integrity: SHA-256 mismatch for {}: got {actual}",
            model.file_name
        ));
    }
    let models_dir = model_directory(storage_root);
    fs::create_dir_all(&models_dir).map_err(|error| {
        format!("image-model-destination: cannot create model directory: {error}")
    })?;
    if final_path.exists() {
        fs::remove_file(&final_path).map_err(|error| {
            format!("image-model-destination: cannot replace damaged model: {error}")
        })?;
    }
    fs::rename(&partial, &final_path)
        .map_err(|error| format!("image-model-destination: cannot install model: {error}"))?;
    let _ = fs::remove_file(partial.with_extension("part.resume.json"));
    write_marker(storage_root, model)?;
    on_progress(ImageModelDownloadProgress {
        model_id: model.id.to_owned(),
        phase: "done".to_owned(),
        downloaded_bytes: model.size_bytes,
        total_bytes: model.size_bytes,
        message: "Модель готова к генерации".to_owned(),
    });
    Ok(ImageModelDownloadResult {
        model_id: model.id.to_owned(),
        file_name: model.file_name.to_owned(),
        path: final_path.to_string_lossy().to_string(),
        size_bytes: model.size_bytes,
        sha256: model.sha256.to_owned(),
        already_installed: false,
    })
}

/// Активирует уже распакованный и проверенный офлайн-пакетом файл модели.
/// Хеш и размер повторно сверяются с закреплённым каталогом.
pub fn install_verified_model_file(
    storage_root: &Path,
    model_id: &str,
    staged_path: &Path,
    actual_sha256: &str,
) -> Result<ImageModelDownloadResult, String> {
    let model = find_model(model_id)?;
    let metadata = fs::metadata(staged_path)
        .map_err(|error| format!("image-model-integrity: cannot inspect model: {error}"))?;
    if metadata.len() != model.size_bytes || !actual_sha256.eq_ignore_ascii_case(model.sha256) {
        return Err("image-model-integrity: model does not match the verified catalog".to_owned());
    }
    let models_dir = model_directory(storage_root);
    fs::create_dir_all(&models_dir).map_err(|error| {
        format!("image-model-destination: cannot create model directory: {error}")
    })?;
    let final_path = model_path(storage_root, model);
    if final_path.exists() {
        fs::remove_file(&final_path)
            .map_err(|error| format!("image-model-destination: cannot replace model: {error}"))?;
    }
    fs::rename(staged_path, &final_path)
        .map_err(|error| format!("image-model-destination: cannot install model: {error}"))?;
    write_marker(storage_root, model)?;
    Ok(ImageModelDownloadResult {
        model_id: model.id.to_owned(),
        file_name: model.file_name.to_owned(),
        path: final_path.to_string_lossy().to_string(),
        size_bytes: model.size_bytes,
        sha256: model.sha256.to_owned(),
        already_installed: false,
    })
}

/// Собирает стандартный workflow ComfyUI. Все пользовательские значения
/// проверяются до подстановки, а имя checkpoint берётся только из каталога.
pub fn build_workflow(
    model: &ImageModelSpec,
    request: &ImageGenerationRequest,
) -> Result<Value, String> {
    build_workflow_for_file(model.file_name, request)
}

/// Собирает тот же ограниченный workflow для произвольного checkpoint из
/// папки UAW. Имя файла уже проверено реестром своих моделей.
pub fn build_workflow_for_file(
    file_name: &str,
    request: &ImageGenerationRequest,
) -> Result<Value, String> {
    if file_name.is_empty()
        || file_name.contains('/')
        || file_name.contains('\\')
        || file_name.contains("..")
    {
        return Err("Недопустимое имя файла своей модели.".to_owned());
    }
    let prompt = request.prompt.trim();
    if prompt.is_empty() {
        return Err("Опишите, что нужно нарисовать.".to_owned());
    }
    if prompt.chars().count() > 4000 {
        return Err("Описание изображения длиннее 4000 символов.".to_owned());
    }
    if request.negative_prompt.chars().count() > 2000 {
        return Err("Негативный запрос длиннее 2000 символов.".to_owned());
    }
    if !(256..=1536).contains(&request.width)
        || !(256..=1536).contains(&request.height)
        || !request.width.is_multiple_of(64)
        || !request.height.is_multiple_of(64)
    {
        return Err("Ширина и высота должны быть от 256 до 1536 пикселей и кратны 64.".to_owned());
    }
    if !(1..=60).contains(&request.steps) {
        return Err("Число шагов должно быть от 1 до 60.".to_owned());
    }
    if !request.cfg_scale.is_finite() || !(0.0..=20.0).contains(&request.cfg_scale) {
        return Err("CFG должен быть числом от 0 до 20.".to_owned());
    }
    let negative = if request.negative_prompt.trim().is_empty() {
        "blurry, low quality, watermark, text"
    } else {
        request.negative_prompt.trim()
    };
    Ok(json!({
        "4": {
            "class_type": "CheckpointLoaderSimple",
            "inputs": { "ckpt_name": file_name }
        },
        "5": {
            "class_type": "EmptyLatentImage",
            "inputs": {
                "width": request.width,
                "height": request.height,
                "batch_size": 1
            }
        },
        "6": {
            "class_type": "CLIPTextEncode",
            "inputs": { "text": prompt, "clip": ["4", 1] }
        },
        "7": {
            "class_type": "CLIPTextEncode",
            "inputs": { "text": negative, "clip": ["4", 1] }
        },
        "3": {
            "class_type": "KSampler",
            "inputs": {
                "seed": request.seed,
                "steps": request.steps,
                "cfg": request.cfg_scale,
                "sampler_name": "euler",
                "scheduler": "normal",
                "denoise": 1.0,
                "model": ["4", 0],
                "positive": ["6", 0],
                "negative": ["7", 0],
                "latent_image": ["5", 0]
            }
        },
        "8": {
            "class_type": "VAEDecode",
            "inputs": { "samples": ["3", 0], "vae": ["4", 2] }
        },
        "9": {
            "class_type": "SaveImage",
            "inputs": { "filename_prefix": "UAW", "images": ["8", 0] }
        }
    }))
}

/// Подготовленное изображение вместе с параметрами и провенансом для
/// сохраняемой очереди: отдельно для модели каталога и своей модели.
#[derive(Debug, Clone, Serialize)]
pub struct PreparedImageGeneration {
    pub label: String,
    pub workflow: Value,
    pub parameters: Value,
    pub provenance: Value,
}

fn workflow_sha256(workflow: &Value) -> String {
    let bytes = serde_json::to_vec(workflow).unwrap_or_default();
    Sha256::digest(&bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub fn prepare_generation_with_provenance(
    storage_root: &Path,
    hardware: Option<&HardwareReport>,
    request: &ImageGenerationRequest,
) -> Result<PreparedImageGeneration, String> {
    if request
        .model_id
        .starts_with(crate::local_models::IMAGE_CUSTOM_PREFIX)
    {
        let record = crate::local_models::ready_image_model(storage_root, &request.model_id)?;
        let workflow = build_workflow_for_file(&record.file_name, request)?;
        let label = format!(
            "{} (своя) · {}×{} · {} шагов",
            record.name, request.width, request.height, request.steps
        );
        let provenance = json!({
            "model_id": record.id,
            "model_name": record.name,
            "custom": true,
            "source": "local_file",
            "file_name": record.file_name,
            "relative_path": record.relative_path,
            "path": record.path,
            "size_bytes": record.size_bytes,
            "sha256": record.sha256,
            "verified_at_unix_ms": record.verified_at_unix_ms,
            "engine": {"name": "ComfyUI", "version": "0.49.0"},
            "workflow_name": "uaw-checkpoint-simple-v1",
            "workflow_sha256": workflow_sha256(&workflow),
            "local_only": true
        });
        return Ok(PreparedImageGeneration {
            label,
            workflow,
            parameters: serde_json::to_value(request).map_err(|error| error.to_string())?,
            provenance,
        });
    }
    let model = find_model(&request.model_id)?;
    if model_integrity(storage_root, model) != "ok" {
        return Err(format!(
            "Сначала загрузите и проверьте модель «{}».",
            model.name
        ));
    }
    let (compatible, _, note) = resource_assessment(model, hardware);
    if !compatible {
        return Err(note);
    }
    let workflow = build_workflow(model, request)?;
    let label = format!(
        "{} · {}×{} · {} шагов",
        model.name, request.width, request.height, request.steps
    );
    let provenance = json!({
        "model_id": model.id,
        "model_name": model.name,
        "custom": false,
        "source": "catalog",
        "file_name": model.file_name,
        "size_bytes": model.size_bytes,
        "sha256": model.sha256,
        "url": model.url,
        "license": model.license,
        "engine": {"name": "ComfyUI", "version": "0.49.0"},
        "workflow_name": "uaw-checkpoint-simple-v1",
        "workflow_sha256": workflow_sha256(&workflow),
        "local_only": true
    });
    Ok(PreparedImageGeneration {
        label,
        workflow,
        parameters: serde_json::to_value(request).map_err(|error| error.to_string())?,
        provenance,
    })
}

/// Проверяет модель и оборудование перед постановкой задания в очередь.
pub fn prepare_generation(
    storage_root: &Path,
    hardware: Option<&HardwareReport>,
    request: &ImageGenerationRequest,
) -> Result<(String, Value), String> {
    let prepared = prepare_generation_with_provenance(storage_root, hardware, request)?;
    Ok((prepared.label, prepared.workflow))
}

/// Отметка для диагностики: не даёт повторно считать модель исправной после
/// удаления или подмены файла.
pub fn stored_model_summary(storage_root: &Path) -> Vec<(String, String, u64)> {
    catalog()
        .iter()
        .filter(|model| model_integrity(storage_root, model) == "ok")
        .map(|model| {
            (
                model.id.to_owned(),
                model.file_name.to_owned(),
                model.size_bytes,
            )
        })
        .collect()
}

/// Удаляет только управляемую модель и её отметку. Произвольные файлы в
/// каталоге ComfyUI не затрагиваются.
pub fn remove_model(storage_root: &Path, model_id: &str) -> Result<(), String> {
    let model = find_model(model_id)?;
    let path = model_path(storage_root, model);
    if path.exists() {
        fs::remove_file(&path)
            .map_err(|error| format!("image-model-destination: cannot remove model: {error}"))?;
    }
    let marker = marker_path(storage_root, model);
    if marker.exists() {
        fs::remove_file(marker).map_err(|error| {
            format!("image-model-destination: cannot remove verification: {error}")
        })?;
    }
    Ok(())
}

/// Небольшая диагностическая сводка для журнала установки.
pub fn storage_model_bytes(storage_root: &Path) -> u64 {
    catalog()
        .iter()
        .filter(|model| model_integrity(storage_root, model) == "ok")
        .map(|model| model.size_bytes)
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> ImageGenerationRequest {
        ImageGenerationRequest {
            model_id: "sd15-fp16".to_owned(),
            prompt: "A quiet wooden desk near a window".to_owned(),
            negative_prompt: String::new(),
            width: 512,
            height: 512,
            steps: 20,
            cfg_scale: 7.0,
            seed: 42,
        }
    }

    #[test]
    fn workflow_is_a_bounded_comfy_prompt() {
        let model = find_model("sd15-fp16").unwrap();
        let workflow = build_workflow(model, &request()).unwrap();
        assert_eq!(workflow["4"]["class_type"], "CheckpointLoaderSimple");
        assert_eq!(workflow["4"]["inputs"]["ckpt_name"], model.file_name);
        assert_eq!(workflow["3"]["inputs"]["seed"], 42);
        assert_eq!(workflow["5"]["inputs"]["width"], 512);
        assert_eq!(workflow["9"]["class_type"], "SaveImage");
    }

    #[test]
    fn generation_rejects_bad_size_steps_and_empty_prompt() {
        let model = find_model("sd15-fp16").unwrap();
        let mut bad = request();
        bad.width = 500;
        assert!(build_workflow(model, &bad).is_err());
        let mut bad = request();
        bad.steps = 0;
        assert!(build_workflow(model, &bad).is_err());
        let mut bad = request();
        bad.prompt = "   ".to_owned();
        assert!(build_workflow(model, &bad).is_err());
    }

    #[test]
    fn catalog_has_verified_sources_and_hardware_assessment() {
        let mut report = crate::hardware::detect_hardware();
        report.ram_bytes = Some(16 * GIB);
        let view = catalog_view_for_storage(Path::new(""), Some(&report));
        assert_eq!(view.models.len(), 2);
        assert!(view.models.iter().all(|model| model.sha256.len() == 64));
        assert!(view.models.iter().all(|model| model.compatible));
        report.ram_bytes = Some(4 * GIB);
        let view = catalog_view(Some(&report));
        assert!(view.models.iter().all(|model| !model.compatible));
    }

    #[test]
    fn model_without_matching_marker_is_not_trusted() {
        let directory = tempfile::tempdir().unwrap();
        let model = find_model("sd15-fp16").unwrap();
        let directory_model = model_directory(directory.path());
        fs::create_dir_all(&directory_model).unwrap();
        fs::write(directory_model.join(model.file_name), b"not a model").unwrap();
        assert_eq!(model_integrity(directory.path(), model), "untracked");
        remove_model(directory.path(), model.id).unwrap();
        assert_eq!(model_integrity(directory.path(), model), "not_installed");
    }
}
