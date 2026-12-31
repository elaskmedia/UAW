//! Local video generation through the existing durable ComfyUI queue.
//!
//! The first profile is Wan2.2 TI2V-5B with the three official ComfyUI
//! repackaged files. UAW builds a bounded native workflow, pins every model
//! checksum, records workflow/model provenance and exports a checked MP4.

use crate::comfy::{ComfyJobView, ComfyService};
use crate::hardware::{DataStatus, GpuKind, HardwareReport};
use crate::installer::{
    download_file_with_retries_cancellable, ensure_free_space, format_bytes_ru,
};
use crate::media::FfmpegService;
use crate::security::StorageRoot;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

const GIB: u64 = 1024 * 1024 * 1024;
const MIB: u64 = 1024 * 1024;
const MIN_FREE_OUTPUT_BYTES: u64 = 2 * GIB;
const MIN_RAM_BYTES: u64 = 16 * GIB;
// DXGI reports a nominal 8 GiB laptop GPU a little below 8 GiB after reserved
// memory is accounted for. The 8 GB profile therefore uses a 7.5 GB floor.
const MIN_VRAM_BYTES: u64 = 7_500 * MIB;
pub const MAX_SOURCE_BYTES: u64 = 25 * MIB;
pub const VIDEO_MODEL_ID: &str = "wan22-ti2v-5b-fp16";
pub const VIDEO_PROFILE: &str = "Wan2.2 TI2V-5B FP16 · ComfyUI 0.49.0";
pub const VIDEO_WORKFLOW_NAME: &str = "native-wan22-ti2v-5b-v1";
pub const VIDEO_LICENSE: &str = "Apache-2.0";
const MODELS_DIR: &str = "engine-data/comfyui/models";
const VIDEO_INPUTS_DIR: &str = "media/video/inputs";

#[derive(Debug, Clone)]
pub struct VideoModelFileSpec {
    pub role: &'static str,
    pub label: &'static str,
    pub directory: &'static str,
    pub file_name: &'static str,
    pub url: &'static str,
    pub sha256: &'static str,
    pub size_bytes: u64,
}

#[derive(Debug, Clone)]
pub struct VideoModelSpec {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub homepage: &'static str,
    pub license: &'static str,
    pub min_ram_bytes: u64,
    pub min_vram_bytes: u64,
    pub recommended_width: u32,
    pub recommended_height: u32,
    pub default_frames: u32,
    pub default_fps: u32,
    pub files: &'static [VideoModelFileSpec],
}

#[derive(Debug, Clone, Serialize)]
pub struct VideoModelFileView {
    pub role: String,
    pub label: String,
    pub directory: String,
    pub file_name: String,
    pub url: String,
    pub sha256: String,
    pub size_bytes: u64,
    pub installed: bool,
    pub integrity: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct VideoModelView {
    pub id: String,
    pub name: String,
    pub description: String,
    pub homepage: String,
    pub license: String,
    pub min_ram_bytes: u64,
    pub min_vram_bytes: u64,
    pub recommended_width: u32,
    pub recommended_height: u32,
    pub default_frames: u32,
    pub default_fps: u32,
    pub size_bytes: u64,
    pub installed: bool,
    pub integrity: String,
    pub compatible: bool,
    pub resource_state: String,
    pub resource_note: String,
    pub files: Vec<VideoModelFileView>,
}

#[derive(Debug, Clone, Serialize)]
pub struct VideoModelCatalogView {
    pub schema_version: String,
    pub recommended_id: String,
    pub models: Vec<VideoModelView>,
}

#[derive(Debug, Clone, Serialize)]
pub struct VideoModelDownloadProgress {
    pub model_id: String,
    pub role: String,
    pub phase: String,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct VideoModelDownloadResult {
    pub model_id: String,
    pub installed: bool,
    pub already_installed: bool,
    pub total_bytes: u64,
    pub files: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct VideoCreateInput {
    pub kind: String,
    pub prompt: String,
    #[serde(default)]
    pub negative_prompt: String,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub frames: u32,
    pub steps: u32,
    pub cfg_scale: f64,
    pub seed: u64,
    #[serde(default)]
    pub source_image: Option<String>,
    /// `None` — закреплённый профиль каталога; `custom-video-…` — свои файлы.
    #[serde(default)]
    pub model_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct VideoOverview {
    pub profile: String,
    pub workflow: String,
    pub license: String,
    pub supported_kinds: Vec<String>,
    pub unsupported_kinds: Vec<String>,
    pub model: VideoModelCatalogView,
    pub jobs: Vec<ComfyJobView>,
    pub limits: Value,
}

#[derive(Debug, Clone, Serialize)]
pub struct VideoImageInput {
    pub relative_path: String,
    pub name: String,
    pub bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct InstalledMarker {
    model_id: String,
    role: String,
    sha256: String,
    size_bytes: u64,
    verified_at_unix_ms: u64,
}

pub fn catalog() -> &'static [VideoModelSpec] {
    static CATALOG: std::sync::OnceLock<Vec<VideoModelSpec>> = std::sync::OnceLock::new();
    CATALOG.get_or_init(|| {
        vec![VideoModelSpec {
            id: VIDEO_MODEL_ID,
            name: "Wan2.2 TI2V-5B FP16",
            description: "Нативный workflow ComfyUI для текста в видео и изображения в видео. Профиль рассчитан на штатный offload при 8 ГБ видеопамяти.",
            homepage: "https://huggingface.co/Comfy-Org/Wan_2.2_ComfyUI_Repackaged",
            license: VIDEO_LICENSE,
            min_ram_bytes: MIN_RAM_BYTES,
            min_vram_bytes: MIN_VRAM_BYTES,
            recommended_width: 512,
            recommended_height: 512,
            default_frames: 25,
            default_fps: 24,
            files: &[
                VideoModelFileSpec {
                    role: "diffusion",
                    label: "Диффузионная модель Wan2.2 TI2V-5B",
                    directory: "diffusion_models",
                    file_name: "wan2.2_ti2v_5B_fp16.safetensors",
                    url: "https://huggingface.co/Comfy-Org/Wan_2.2_ComfyUI_Repackaged/resolve/main/split_files/diffusion_models/wan2.2_ti2v_5B_fp16.safetensors",
                    sha256: "456f901338bd9eadbded3828b819109a9b68e8a525ca5cf8d0049a69fcfeca1e",
                    size_bytes: 9_999_658_848,
                },
                VideoModelFileSpec {
                    role: "vae",
                    label: "VAE Wan2.2",
                    directory: "vae",
                    file_name: "wan2.2_vae.safetensors",
                    url: "https://huggingface.co/Comfy-Org/Wan_2.2_ComfyUI_Repackaged/resolve/main/split_files/vae/wan2.2_vae.safetensors",
                    sha256: "e40321bd36b9709991dae2530eb4ac303dd168276980d3e9bc4b6e2b75fed156",
                    size_bytes: 1_409_400_960,
                },
                VideoModelFileSpec {
                    role: "text_encoder",
                    label: "Текстовый энкодер UMT5 XXL FP8",
                    directory: "text_encoders",
                    file_name: "umt5_xxl_fp8_e4m3fn_scaled.safetensors",
                    url: "https://huggingface.co/Comfy-Org/Wan_2.2_ComfyUI_Repackaged/resolve/main/split_files/text_encoders/umt5_xxl_fp8_e4m3fn_scaled.safetensors",
                    sha256: "c3355d30191f1f066b26d93fba017ae9809dce6c627dda5f6a66eaa651204f68",
                    size_bytes: 6_735_906_897,
                },
            ],
        }]
    })
}

pub fn find_model(model_id: &str) -> Result<&'static VideoModelSpec, String> {
    catalog()
        .iter()
        .find(|model| model.id == model_id)
        .ok_or_else(|| format!("unknown video model: {model_id}"))
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_millis().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0)
}

fn file_path(storage_root: &Path, file: &VideoModelFileSpec) -> PathBuf {
    storage_root
        .join(MODELS_DIR)
        .join(file.directory)
        .join(file.file_name)
}

fn marker_path(storage_root: &Path, file: &VideoModelFileSpec) -> PathBuf {
    file_path(storage_root, file).with_extension("safetensors.uaw.json")
}

pub(crate) fn file_integrity(
    storage_root: &Path,
    model: &VideoModelSpec,
    file: &VideoModelFileSpec,
) -> &'static str {
    let path = file_path(storage_root, file);
    let Ok(metadata) = fs::metadata(&path) else {
        return "not_installed";
    };
    if !path.is_file() || metadata.len() != file.size_bytes {
        return "untracked";
    }
    let Ok(bytes) = fs::read(marker_path(storage_root, file)) else {
        return "untracked";
    };
    if serde_json::from_slice::<InstalledMarker>(&bytes).is_ok_and(|marker| {
        marker.model_id == model.id
            && marker.role == file.role
            && marker.sha256 == file.sha256
            && marker.size_bytes == file.size_bytes
    }) {
        "ok"
    } else {
        "untracked"
    }
}

pub fn model_integrity(storage_root: &Path, model: &VideoModelSpec) -> &'static str {
    let states: Vec<_> = model
        .files
        .iter()
        .map(|file| file_integrity(storage_root, model, file))
        .collect();
    if states.iter().all(|state| *state == "ok") {
        "ok"
    } else if states.iter().all(|state| *state == "not_installed") {
        "not_installed"
    } else if states.contains(&"untracked") {
        "untracked"
    } else {
        "partial"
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
    model: &VideoModelSpec,
    hardware: Option<&HardwareReport>,
) -> (bool, &'static str, String) {
    let Some(report) = hardware else {
        return (
            true,
            "unknown",
            "Оборудование ещё не проверено. Перед запуском UAW повторно проверит RAM и видеопамять."
                .to_owned(),
        );
    };
    let Some(ram) = report.ram_bytes else {
        return (
            false,
            "unknown",
            "Не удалось определить объём RAM. Для Wan2.2 TI2V-5B нужно не менее 16 ГБ RAM."
                .to_owned(),
        );
    };
    if ram < model.min_ram_bytes {
        return (
            false,
            "insufficient",
            format!(
                "Нужно не менее {} RAM, доступно {}. Уменьшите другие нагрузки или добавьте память.",
                format_bytes_ru(model.min_ram_bytes),
                format_bytes_ru(ram)
            ),
        );
    }
    let Some(vram) = dedicated_vram_bytes(report) else {
        return (
            false,
            "insufficient",
            "Дискретная видеопамять не подтверждена. Для этого профиля нужна видеокарта с 8 ГБ VRAM."
                .to_owned(),
        );
    };
    if vram < model.min_vram_bytes {
        return (
            false,
            "insufficient",
            format!(
                "Нужно не менее {} VRAM, доступно {}. Профиль 512×512 с offload не будет запущен.",
                format_bytes_ru(model.min_vram_bytes),
                format_bytes_ru(vram)
            ),
        );
    }
    (
        true,
        "ready",
        format!(
            "Видеопамяти {} достаточно для профиля Wan2.2 TI2V-5B с нативным offload ComfyUI. Генерация может быть медленной.",
            format_bytes_ru(vram)
        ),
    )
}

pub fn catalog_view(hardware: Option<&HardwareReport>) -> VideoModelCatalogView {
    let models = catalog()
        .iter()
        .map(|model| {
            let (compatible, resource_state, resource_note) = resource_assessment(model, hardware);
            VideoModelView {
                id: model.id.to_owned(),
                name: model.name.to_owned(),
                description: model.description.to_owned(),
                homepage: model.homepage.to_owned(),
                license: model.license.to_owned(),
                min_ram_bytes: model.min_ram_bytes,
                min_vram_bytes: model.min_vram_bytes,
                recommended_width: model.recommended_width,
                recommended_height: model.recommended_height,
                default_frames: model.default_frames,
                default_fps: model.default_fps,
                size_bytes: model.files.iter().map(|file| file.size_bytes).sum(),
                installed: false,
                integrity: "not_installed".to_owned(),
                compatible,
                resource_state: resource_state.to_owned(),
                resource_note,
                files: model
                    .files
                    .iter()
                    .map(|file| VideoModelFileView {
                        role: file.role.to_owned(),
                        label: file.label.to_owned(),
                        directory: file.directory.to_owned(),
                        file_name: file.file_name.to_owned(),
                        url: file.url.to_owned(),
                        sha256: file.sha256.to_owned(),
                        size_bytes: file.size_bytes,
                        installed: false,
                        integrity: "not_installed".to_owned(),
                    })
                    .collect(),
            }
        })
        .collect();
    VideoModelCatalogView {
        schema_version: "1.0".to_owned(),
        recommended_id: VIDEO_MODEL_ID.to_owned(),
        models,
    }
}

pub fn catalog_view_for_storage(
    storage_root: &Path,
    hardware: Option<&HardwareReport>,
) -> VideoModelCatalogView {
    let mut view = catalog_view(hardware);
    for entry in &mut view.models {
        let Ok(model) = find_model(&entry.id) else {
            continue;
        };
        let integrity = model_integrity(storage_root, model);
        entry.integrity = integrity.to_owned();
        entry.installed = integrity == "ok";
        for file_view in &mut entry.files {
            if let Some(file) = model.files.iter().find(|file| file.role == file_view.role) {
                file_view.integrity = file_integrity(storage_root, model, file).to_owned();
                file_view.installed = file_view.integrity == "ok";
            }
        }
    }
    view
}

fn sha256_file_cancellable(path: &Path, cancel: &AtomicBool) -> Result<String, String> {
    let mut file = File::open(path)
        .map_err(|error| format!("video-model-integrity: cannot open model: {error}"))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; MIB as usize];
    loop {
        if cancel.load(Ordering::SeqCst) {
            return Err("video-model-cancelled: operation was cancelled".to_owned());
        }
        let read = file
            .read(&mut buffer)
            .map_err(|error| format!("video-model-integrity: checksum failed: {error}"))?;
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

fn sha256_bytes(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn write_marker(
    storage_root: &Path,
    model: &VideoModelSpec,
    file: &VideoModelFileSpec,
) -> Result<(), String> {
    let marker = InstalledMarker {
        model_id: model.id.to_owned(),
        role: file.role.to_owned(),
        sha256: file.sha256.to_owned(),
        size_bytes: file.size_bytes,
        verified_at_unix_ms: now_ms(),
    };
    let path = marker_path(storage_root, file);
    let temporary = path.with_extension("json.tmp");
    fs::write(
        &temporary,
        serde_json::to_vec_pretty(&marker).map_err(|error| error.to_string())?,
    )
    .map_err(|error| format!("video-model-integrity: cannot save verification: {error}"))?;
    if path.exists() {
        fs::remove_file(&path).map_err(|error| {
            format!("video-model-integrity: cannot replace verification: {error}")
        })?;
    }
    fs::rename(&temporary, &path)
        .map_err(|error| format!("video-model-integrity: cannot finalize verification: {error}"))
}

/// Downloads all files of the pinned video profile, resuming each partial file,
/// verifying its exact size and SHA-256 before installation.
pub fn download_model<F>(
    storage_root: &Path,
    model_id: &str,
    cancel: &AtomicBool,
    mut on_progress: F,
) -> Result<VideoModelDownloadResult, String>
where
    F: FnMut(VideoModelDownloadProgress),
{
    let model = find_model(model_id)?;
    let total_bytes = model.files.iter().map(|file| file.size_bytes).sum::<u64>();
    let downloads = storage_root.join("downloads").join("models");
    fs::create_dir_all(&downloads)
        .map_err(|error| format!("video-model-destination: cannot create downloads: {error}"))?;
    let remaining = model
        .files
        .iter()
        .filter(|file| file_integrity(storage_root, model, file) != "ok")
        .map(|file| file.size_bytes)
        .sum::<u64>();
    if remaining > 0 {
        ensure_free_space(
            &downloads,
            remaining.saturating_add(MIB),
            "загрузки Wan2.2 TI2V-5B",
        )?;
    }
    let already_installed = remaining == 0;
    let mut completed_bytes = total_bytes.saturating_sub(remaining);
    let mut installed_files = Vec::new();
    for file in model.files {
        let final_path = file_path(storage_root, file);
        if file_integrity(storage_root, model, file) == "ok" {
            installed_files.push(final_path.to_string_lossy().to_string());
            continue;
        }
        if cancel.load(Ordering::SeqCst) {
            return Err("video-model-cancelled: operation was cancelled".to_owned());
        }
        let partial = downloads.join(format!("{}.part", file.file_name));
        let base = completed_bytes;
        on_progress(VideoModelDownloadProgress {
            model_id: model.id.to_owned(),
            role: file.role.to_owned(),
            phase: "download".to_owned(),
            downloaded_bytes: base
                .saturating_add(fs::metadata(&partial).map(|item| item.len()).unwrap_or(0)),
            total_bytes,
            message: format!("Загрузка: {}", file.label),
        });
        let mut last_report = 0u64;
        let downloaded = download_file_with_retries_cancellable(
            file.url,
            &partial,
            Some(file.size_bytes),
            cancel,
            |downloaded, total| {
                let total = total.unwrap_or(file.size_bytes);
                if downloaded == total || downloaded.saturating_sub(last_report) >= 4 * MIB {
                    last_report = downloaded;
                    on_progress(VideoModelDownloadProgress {
                        model_id: model.id.to_owned(),
                        role: file.role.to_owned(),
                        phase: "download".to_owned(),
                        downloaded_bytes: base.saturating_add(downloaded),
                        total_bytes,
                        message: format!("Загрузка: {}", file.label),
                    });
                }
            },
        )
        .map_err(|error| {
            if error == "download cancelled" {
                "video-model-cancelled: operation was cancelled".to_owned()
            } else {
                format!("video-model-download: {error}")
            }
        })?;
        if downloaded != file.size_bytes {
            return Err(format!(
                "video-model-integrity: downloaded {downloaded} bytes for {}, expected {}",
                file.file_name, file.size_bytes
            ));
        }
        on_progress(VideoModelDownloadProgress {
            model_id: model.id.to_owned(),
            role: file.role.to_owned(),
            phase: "verifying".to_owned(),
            downloaded_bytes: base.saturating_add(downloaded),
            total_bytes,
            message: format!("Проверка SHA-256: {}", file.label),
        });
        let actual = sha256_file_cancellable(&partial, cancel)?;
        if !actual.eq_ignore_ascii_case(file.sha256) {
            let _ = fs::remove_file(&partial);
            return Err(format!(
                "video-model-integrity: SHA-256 mismatch for {}: got {actual}",
                file.file_name
            ));
        }
        if let Some(parent) = final_path.parent() {
            fs::create_dir_all(parent).map_err(|error| {
                format!("video-model-destination: cannot create model directory: {error}")
            })?;
        }
        if final_path.exists() {
            fs::remove_file(&final_path).map_err(|error| {
                format!("video-model-destination: cannot replace damaged model: {error}")
            })?;
        }
        fs::rename(&partial, &final_path)
            .map_err(|error| format!("video-model-destination: cannot install model: {error}"))?;
        let _ = fs::remove_file(partial.with_extension("part.resume.json"));
        write_marker(storage_root, model, file)?;
        completed_bytes = completed_bytes.saturating_add(file.size_bytes);
        installed_files.push(final_path.to_string_lossy().to_string());
    }
    on_progress(VideoModelDownloadProgress {
        model_id: model.id.to_owned(),
        role: "all".to_owned(),
        phase: "done".to_owned(),
        downloaded_bytes: total_bytes,
        total_bytes,
        message: "Модели Wan2.2 готовы к генерации".to_owned(),
    });
    Ok(VideoModelDownloadResult {
        model_id: model.id.to_owned(),
        installed: true,
        already_installed,
        total_bytes,
        files: installed_files,
    })
}

pub fn remove_model(storage_root: &Path, model_id: &str) -> Result<(), String> {
    let model = find_model(model_id)?;
    for file in model.files {
        let path = file_path(storage_root, file);
        if path.exists() {
            fs::remove_file(&path).map_err(|error| {
                format!("video-model-destination: cannot remove model: {error}")
            })?;
        }
        let marker = marker_path(storage_root, file);
        if marker.exists() {
            fs::remove_file(&marker).map_err(|error| {
                format!("video-model-destination: cannot remove verification: {error}")
            })?;
        }
    }
    Ok(())
}

fn detect_image_extension(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("png")
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("jpg")
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("webp")
    } else {
        None
    }
}

fn safe_input_relative(value: &str) -> Result<PathBuf, String> {
    if value.contains('\0') {
        return Err("Путь исходного изображения содержит недопустимый символ.".to_owned());
    }
    let path = Path::new(value);
    if path.is_absolute()
        || !matches!(path.components().next(), Some(Component::Normal(_)))
        || path
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
    {
        return Err("Исходное изображение должно быть импортировано в хранилище UAW.".to_owned());
    }
    let text = value.replace('\\', "/");
    if !text.starts_with("media/video/inputs/") {
        return Err("Исходное изображение должно находиться в media/video/inputs.".to_owned());
    }
    Ok(path.to_path_buf())
}

fn normalize_request(input: VideoCreateInput) -> Result<VideoCreateInput, String> {
    let kind = input.kind.trim();
    if !matches!(kind, "text_to_video" | "image_to_video") {
        return Err("Поддерживаются режимы text_to_video и image_to_video.".to_owned());
    }
    let prompt = input.prompt.trim();
    if prompt.is_empty() {
        return Err("Опишите, что должно происходить в видео.".to_owned());
    }
    if prompt.chars().count() > 4000 {
        return Err("Описание видео длиннее 4000 символов.".to_owned());
    }
    if input.negative_prompt.chars().count() > 2000 {
        return Err("Негативный запрос длиннее 2000 символов.".to_owned());
    }
    if !(256..=1024).contains(&input.width)
        || !(256..=1024).contains(&input.height)
        || !input.width.is_multiple_of(32)
        || !input.height.is_multiple_of(32)
    {
        return Err("Ширина и высота должны быть от 256 до 1024 пикселей и кратны 32.".to_owned());
    }
    if input.width.saturating_mul(input.height) > 512 * 512 {
        return Err(
            "Для профиля 8 ГБ выберите не больше 262144 пикселей, например 512×512.".to_owned(),
        );
    }
    if !(8..=24).contains(&input.fps) {
        return Err("Частота кадров должна быть от 8 до 24 в секунду.".to_owned());
    }
    if !(9..=41).contains(&input.frames) || !(input.frames - 1).is_multiple_of(4) {
        return Err("Число кадров должно быть от 9 до 41 и иметь вид 4×k+1.".to_owned());
    }
    if !(1..=30).contains(&input.steps) {
        return Err("Число шагов должно быть от 1 до 30.".to_owned());
    }
    if !input.cfg_scale.is_finite() || !(0.0..=10.0).contains(&input.cfg_scale) {
        return Err("CFG должен быть числом от 0 до 10.".to_owned());
    }
    if input.seed > 9_007_199_254_740_991 {
        return Err("Seed должен быть не больше 9007199254740991.".to_owned());
    }
    let source_image = match kind {
        "text_to_video" => {
            if input
                .source_image
                .as_deref()
                .is_some_and(|value| !value.trim().is_empty())
            {
                return Err(
                    "В режиме text_to_video исходное изображение не используется.".to_owned(),
                );
            }
            None
        }
        "image_to_video" => Some(
            input
                .source_image
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| {
                    "Для image_to_video выберите импортированное изображение.".to_owned()
                })?
                .to_owned(),
        ),
        _ => unreachable!(),
    };
    Ok(VideoCreateInput {
        kind: kind.to_owned(),
        prompt: prompt.to_owned(),
        negative_prompt: input.negative_prompt.trim().to_owned(),
        width: input.width,
        height: input.height,
        fps: input.fps,
        frames: input.frames,
        steps: input.steps,
        cfg_scale: input.cfg_scale,
        seed: input.seed,
        source_image,
        model_id: input
            .model_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned),
    })
}

/// Builds the native ComfyUI API prompt for the official Wan2.2 TI2V-5B
/// workflow. `comfy_image` is a filename staged in ComfyUI's managed input
/// directory; absolute renderer paths never enter the workflow.
pub fn build_workflow(
    model: &VideoModelSpec,
    request: &VideoCreateInput,
    comfy_image: Option<&str>,
) -> Result<Value, String> {
    let session = normalize_request(request.clone())?;
    let diffusion = model
        .files
        .iter()
        .find(|file| file.role == "diffusion")
        .ok_or_else(|| "video model has no diffusion file".to_owned())?;
    let vae = model
        .files
        .iter()
        .find(|file| file.role == "vae")
        .ok_or_else(|| "video model has no VAE file".to_owned())?;
    let encoder = model
        .files
        .iter()
        .find(|file| file.role == "text_encoder")
        .ok_or_else(|| "video model has no text encoder".to_owned())?;
    let negative = if session.negative_prompt.is_empty() {
        "blurry, low quality, distorted motion, flicker, watermark, text"
    } else {
        session.negative_prompt.as_str()
    };
    let mut latent_inputs = json!({
        "vae": ["39", 0],
        "width": session.width,
        "height": session.height,
        "length": session.frames,
        "batch_size": 1
    });
    let mut workflow = json!({
        "37": {"class_type": "UNETLoader", "inputs": {"unet_name": diffusion.file_name, "weight_dtype": "default"}},
        "38": {"class_type": "CLIPLoader", "inputs": {"clip_name": encoder.file_name, "type": "wan", "device": "default"}},
        "39": {"class_type": "VAELoader", "inputs": {"vae_name": vae.file_name}},
        "48": {"class_type": "ModelSamplingSD3", "inputs": {"shift": 8.0, "model": ["37", 0]}},
        "6": {"class_type": "CLIPTextEncode", "inputs": {"text": session.prompt, "clip": ["38", 0]}},
        "7": {"class_type": "CLIPTextEncode", "inputs": {"text": negative, "clip": ["38", 0]}},
        "3": {"class_type": "KSampler", "inputs": {
            "seed": session.seed,
            "steps": session.steps,
            "cfg": session.cfg_scale,
            "sampler_name": "uni_pc",
            "scheduler": "simple",
            "denoise": 1.0,
            "model": ["48", 0],
            "positive": ["6", 0],
            "negative": ["7", 0],
            "latent_image": ["55", 0]
        }},
        "8": {"class_type": "VAEDecode", "inputs": {"samples": ["3", 0], "vae": ["39", 0]}},
        "47": {"class_type": "SaveWEBM", "inputs": {
            "images": ["8", 0],
            "filename_prefix": "UAW/video",
            "codec": "vp9",
            "fps": session.fps,
            "crf": 32.0
        }}
    });
    if session.kind == "image_to_video" {
        let image = comfy_image
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| "Для image_to_video не подготовлен вход ComfyUI.".to_owned())?;
        if Path::new(image).components().count() != 1
            || !matches!(
                Path::new(image).components().next(),
                Some(Component::Normal(_))
            )
        {
            return Err(
                "Имя входа ComfyUI должно быть одним безопасным компонентом пути.".to_owned(),
            );
        }
        latent_inputs["start_image"] = json!(["56", 0]);
        workflow["56"] = json!({"class_type": "LoadImage", "inputs": {"image": image}});
    }
    workflow["55"] = json!({"class_type": "Wan22ImageToVideoLatent", "inputs": latent_inputs});
    Ok(workflow)
}

pub struct VideoService {
    storage: StorageRoot,
    comfy: Arc<ComfyService>,
    ffmpeg: Arc<FfmpegService>,
    check_resources: bool,
}

impl VideoService {
    pub fn open(
        storage_root: &Path,
        comfy: Arc<ComfyService>,
        ffmpeg: Arc<FfmpegService>,
    ) -> Result<Self, String> {
        let storage = StorageRoot::create(storage_root).map_err(|error| error.to_string())?;
        Ok(Self {
            storage,
            comfy,
            ffmpeg,
            check_resources: true,
        })
    }

    pub fn overview(
        &self,
        limit: u32,
        hardware: Option<&HardwareReport>,
    ) -> Result<VideoOverview, String> {
        Ok(VideoOverview {
            profile: VIDEO_PROFILE.to_owned(),
            workflow: VIDEO_WORKFLOW_NAME.to_owned(),
            license: VIDEO_LICENSE.to_owned(),
            supported_kinds: vec!["text_to_video".to_owned(), "image_to_video".to_owned()],
            unsupported_kinds: vec!["video_extension".to_owned(), "audio_generation".to_owned()],
            model: catalog_view_for_storage(self.storage.canonical(), hardware),
            jobs: self.list_jobs(limit)?,
            limits: json!({
                "min_width": 256, "min_height": 256, "max_dimension": 1024,
                "max_pixels": 512 * 512, "min_frames": 9, "max_frames": 41,
                "min_fps": 8, "max_fps": 24, "min_steps": 1, "max_steps": 30,
                "min_vram_bytes": MIN_VRAM_BYTES, "min_ram_bytes": MIN_RAM_BYTES
            }),
        })
    }

    pub fn list_jobs(&self, limit: u32) -> Result<Vec<ComfyJobView>, String> {
        self.comfy.list_jobs_for_kind(Some("video"), limit)
    }

    pub fn get_job(&self, id: i64) -> Result<ComfyJobView, String> {
        let job = self.comfy.get_job(id)?;
        if job.kind != "video" {
            return Err("Задание не относится к видео.".to_owned());
        }
        Ok(job)
    }

    pub fn list_inputs(&self) -> Result<Vec<VideoImageInput>, String> {
        let mut inputs = Vec::new();
        let Ok(directory) = self.storage.resolve_for_read(Path::new(VIDEO_INPUTS_DIR)) else {
            return Ok(inputs);
        };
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
            let extension = Path::new(name)
                .extension()
                .and_then(|value| value.to_str())
                .unwrap_or_default();
            if !matches!(extension, "png" | "jpg" | "jpeg" | "webp") {
                continue;
            }
            let bytes = entry.metadata().map(|meta| meta.len()).unwrap_or(0);
            if bytes == 0 || bytes > MAX_SOURCE_BYTES {
                continue;
            }
            inputs.push(VideoImageInput {
                relative_path: format!("{VIDEO_INPUTS_DIR}/{name}"),
                name: name.to_owned(),
                bytes,
            });
        }
        inputs.sort_by(|left, right| left.name.cmp(&right.name));
        Ok(inputs)
    }

    pub fn import_image(&self, source_path: &str) -> Result<VideoImageInput, String> {
        let source = PathBuf::from(source_path.trim());
        if !source.is_absolute() {
            return Err("Выберите исходное изображение через системный диалог.".to_owned());
        }
        let metadata = fs::metadata(&source)
            .map_err(|error| format!("Не удалось открыть изображение: {error}"))?;
        if !metadata.is_file() || metadata.len() == 0 || metadata.len() > MAX_SOURCE_BYTES {
            return Err("Исходное изображение должно быть файлом размером до 25 МБ.".to_owned());
        }
        let extension = source
            .extension()
            .and_then(|value| value.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if !matches!(extension.as_str(), "png" | "jpg" | "jpeg" | "webp") {
            return Err("Поддерживаются PNG, JPEG и WebP.".to_owned());
        }
        let bytes = fs::read(&source)
            .map_err(|error| format!("Не удалось прочитать изображение: {error}"))?;
        let Some(detected) = detect_image_extension(&bytes) else {
            return Err("Файл не является корректным PNG, JPEG или WebP по сигнатуре.".to_owned());
        };
        let hash = sha256_bytes(&bytes);
        let name = format!("{}.{}", &hash[..16], detected);
        let relative = format!("{VIDEO_INPUTS_DIR}/{name}");
        let destination = self
            .storage
            .resolve_for_write(Path::new(&relative))
            .map_err(|error| format!("Не удалось сохранить исходное изображение: {error}"))?;
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        if !destination.is_file() {
            let mut file = self
                .storage
                .open_write_file(Path::new(&relative), false)
                .map_err(|error| format!("Не удалось сохранить исходное изображение: {error}"))?;
            file.write_all(&bytes)
                .and_then(|_| file.flush())
                .map_err(|error| error.to_string())?;
        }
        Ok(VideoImageInput {
            relative_path: relative,
            name,
            bytes: bytes.len() as u64,
        })
    }

    fn stage_comfy_image(&self, relative: &str) -> Result<(String, String, String), String> {
        let relative_path = safe_input_relative(relative)?;
        let source = self
            .storage
            .resolve_for_read(&relative_path)
            .map_err(|error| format!("Не удалось прочитать исходное изображение: {error}"))?;
        let bytes = fs::read(&source)
            .map_err(|error| format!("Не удалось прочитать исходное изображение: {error}"))?;
        if bytes.is_empty() || bytes.len() as u64 > MAX_SOURCE_BYTES {
            return Err("Исходное изображение должно быть не больше 25 МБ.".to_owned());
        }
        let extension = detect_image_extension(&bytes)
            .ok_or_else(|| "Исходное изображение не прошло проверку сигнатуры.".to_owned())?;
        let hash = sha256_bytes(&bytes);
        let name = format!("uaw-video-{}.{}", &hash[..24], extension);
        let comfy_relative = Path::new("engine-data/comfyui/input").join(&name);
        let destination = self
            .storage
            .resolve_for_write(&comfy_relative)
            .map_err(|error| format!("Не удалось подготовить вход ComfyUI: {error}"))?;
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        if !destination.is_file() {
            let mut file = self
                .storage
                .open_write_file(&comfy_relative, false)
                .map_err(|error| format!("Не удалось подготовить вход ComfyUI: {error}"))?;
            file.write_all(&bytes)
                .and_then(|_| file.flush())
                .map_err(|error| error.to_string())?;
        }
        Ok((name, relative.to_owned(), hash))
    }

    pub fn enqueue_job(&self, input: VideoCreateInput) -> Result<ComfyJobView, String> {
        let request = normalize_request(input)?;
        let model = find_model(VIDEO_MODEL_ID)?;
        let requested_model = request.model_id.as_deref().unwrap_or(VIDEO_MODEL_ID);
        let custom = match requested_model {
            VIDEO_MODEL_ID => {
                if model_integrity(self.storage.canonical(), model) != "ok" {
                    return Err(format!("Сначала загрузите и проверьте модель «{}». Без неё ComfyUI не сможет запустить видео.", model.name));
                }
                None
            }
            crate::local_models::VIDEO_CUSTOM_ID => Some(crate::local_models::ready_video_model(
                self.storage.canonical(),
                requested_model,
            )?),
            _ => {
                return Err(
                    "Выбранная видеомодель не поддерживается текущим профилем Wan2.2 TI2V-5B."
                        .to_owned(),
                )
            }
        };
        if self.check_resources {
            let hardware = crate::hardware::detect_hardware();
            let (compatible, _, note) = resource_assessment(model, Some(&hardware));
            if !compatible {
                return Err(note);
            }
            ensure_free_space(
                self.storage.canonical(),
                MIN_FREE_OUTPUT_BYTES,
                "генерации и экспорта видео",
            )?;
        }
        let staged = if request.kind == "image_to_video" {
            Some(self.stage_comfy_image(request.source_image.as_deref().unwrap_or(""))?)
        } else {
            None
        };
        let workflow =
            build_workflow(model, &request, staged.as_ref().map(|item| item.0.as_str()))?;
        let workflow_json = serde_json::to_vec(&workflow).map_err(|error| error.to_string())?;
        let workflow_sha256 = sha256_bytes(&workflow_json);
        let (model_id, model_name, models): (String, String, Vec<Value>) = match &custom {
            Some(record) => (
                record.id.clone(),
                record.name.clone(),
                record
                    .files
                    .iter()
                    .map(|file| {
                        json!({
                            "role": file.role,
                            "file_name": file.file_name,
                            "relative_path": file.relative_path,
                            "path": file.path,
                            "sha256": file.sha256,
                            "size_bytes": file.size_bytes,
                            "source": "local_file",
                            "license": "user-provided",
                            "custom": true
                        })
                    })
                    .collect(),
            ),
            None => (
                model.id.to_owned(),
                model.name.to_owned(),
                model
                    .files
                    .iter()
                    .map(|file| {
                        json!({
                            "role": file.role, "directory": file.directory, "file_name": file.file_name,
                            "sha256": file.sha256, "size_bytes": file.size_bytes, "source": file.url, "license": model.license
                        })
                    })
                    .collect(),
            ),
        };
        let custom_model = custom.as_ref().map(|record| {
            json!({
                "custom": true,
                "id": record.id,
                "name": record.name,
                "sha256": record.sha256,
                "verified_at_unix_ms": record.verified_at_unix_ms
            })
        });
        let provenance = json!({
            "model_id": model_id,
            "model_name": model_name,
            "custom_model": custom_model,
            "engine": {"name": "ComfyUI", "version": "0.49.0"},
            "workflow_name": VIDEO_WORKFLOW_NAME,
            "workflow_sha256": workflow_sha256,
            "workflow": workflow,
            "models": models,
            "license": model.license,
            "seed": request.seed,
            "local_only": true,
            "source_image": staged.as_ref().map(|item| json!({"relative_path": item.1, "sha256": item.2})),
        });
        let label = format!(
            "{} · {}×{} · {} кадр. · {} шаг.",
            model_name, request.width, request.height, request.frames, request.steps
        );
        let parameters = serde_json::to_value(&request).map_err(|error| error.to_string())?;
        self.comfy
            .enqueue_video_job(Some(&label), workflow, parameters, provenance)
    }

    pub fn cancel_job(&self, id: i64) -> Result<ComfyJobView, String> {
        self.get_job(id)?;
        self.comfy.cancel_job(id)
    }

    pub fn retry_job(&self, id: i64) -> Result<ComfyJobView, String> {
        let job = self.get_job(id)?;
        let model = find_model(VIDEO_MODEL_ID)?;
        let model_id = job
            .provenance
            .as_ref()
            .and_then(|value| value.get("model_id"))
            .and_then(Value::as_str)
            .unwrap_or(VIDEO_MODEL_ID);
        if model_id == crate::local_models::VIDEO_CUSTOM_ID {
            crate::local_models::ready_video_model(self.storage.canonical(), model_id).map_err(
                |error| {
                    format!("{error} Верните файлы на место и нажмите «Обновить» перед повтором.")
                },
            )?;
        } else if model_integrity(self.storage.canonical(), model) != "ok" {
            return Err(format!(
                "Модель «{}» удалена или не прошла проверку. Загрузите её перед повтором.",
                model.name
            ));
        }
        if job
            .provenance
            .as_ref()
            .and_then(|value| value.get("workflow"))
            .is_none()
        {
            return Err(
                "У задания нет сохранённого провенанса; повтор безопаснее создать заново."
                    .to_owned(),
            );
        }
        self.comfy.retry_job(id)
    }

    pub fn export_job(&self, id: i64) -> Result<ComfyJobView, String> {
        let job = self.get_job(id)?;
        if job.status != "completed" {
            return Err("Экспортировать можно только завершённое видео.".to_owned());
        }
        let outputs = job
            .outputs
            .clone()
            .ok_or_else(|| "У задания нет собранного видеовыхода.".to_owned())?;
        let mut source = None;
        for file in outputs
            .get("files")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let content_type = file
                .get("content_type")
                .and_then(Value::as_str)
                .unwrap_or("");
            if content_type.starts_with("video/") {
                if let Some(path) = file.get("relative_path").and_then(Value::as_str) {
                    source = Some(path.to_owned());
                    break;
                }
            }
        }
        let source = source
            .ok_or_else(|| "В результатах задания нет проверенного видеофайла.".to_owned())?;
        let source_media_relative = source
            .strip_prefix("media/")
            .ok_or_else(|| "Исходное видео находится вне медиахранилища UAW.".to_owned())?;
        let destination = format!("video/jobs/{id}/export.mp4");
        let export =
            self.ffmpeg
                .export_mp4(source_media_relative, &destination, Some(&job.label))?;
        let mut updated = outputs;
        if let Some(probe) = export.get("probe") {
            updated["probe"] = probe.clone();
        }
        updated["exports"] = json!([{
            "format": "mp4",
            "relative_path": format!("media/{destination}"),
            "bytes": export.get("bytes").cloned().unwrap_or(Value::Null),
            "decode_verified": true,
            "probe": export.get("probe").cloned().unwrap_or(Value::Null),
        }]);
        self.comfy.update_job_outputs(id, updated)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> VideoCreateInput {
        VideoCreateInput {
            kind: "text_to_video".to_owned(),
            prompt: "A red paper boat floats across a quiet rain puddle".to_owned(),
            negative_prompt: String::new(),
            width: 512,
            height: 512,
            fps: 24,
            frames: 25,
            steps: 20,
            cfg_scale: 5.0,
            seed: 42,
            source_image: None,
            model_id: None,
        }
    }

    #[test]
    fn text_workflow_uses_native_wan_nodes_and_bounded_values() {
        let model = find_model(VIDEO_MODEL_ID).unwrap();
        let workflow = build_workflow(model, &request(), None).unwrap();
        assert_eq!(workflow["37"]["class_type"], "UNETLoader");
        assert_eq!(workflow["38"]["class_type"], "CLIPLoader");
        assert_eq!(workflow["55"]["class_type"], "Wan22ImageToVideoLatent");
        assert_eq!(workflow["55"]["inputs"]["length"], 25);
        assert_eq!(workflow["3"]["inputs"]["seed"], 42);
        assert_eq!(workflow["47"]["class_type"], "SaveWEBM");
        assert!(workflow.get("56").is_none());
    }

    #[test]
    fn image_workflow_links_a_staged_input_file() {
        let model = find_model(VIDEO_MODEL_ID).unwrap();
        let mut input = request();
        input.kind = "image_to_video".to_owned();
        input.source_image = Some("media/video/inputs/example.png".to_owned());
        let workflow = build_workflow(model, &input, Some("uaw-video-test.png")).unwrap();
        assert_eq!(workflow["56"]["class_type"], "LoadImage");
        assert_eq!(workflow["56"]["inputs"]["image"], "uaw-video-test.png");
        assert_eq!(workflow["55"]["inputs"]["start_image"][0], "56");
        assert!(build_workflow(model, &input, Some("../escape.png")).is_err());
    }

    #[test]
    fn request_rejects_unsafe_or_oversized_video_settings() {
        assert!(normalize_request(VideoCreateInput {
            width: 500,
            ..request()
        })
        .is_err());
        assert!(normalize_request(VideoCreateInput {
            frames: 24,
            ..request()
        })
        .is_err());
        assert!(normalize_request(VideoCreateInput {
            frames: 45,
            ..request()
        })
        .is_err());
        assert!(normalize_request(VideoCreateInput {
            width: 1024,
            height: 512,
            ..request()
        })
        .is_err());
        assert!(normalize_request(VideoCreateInput {
            prompt: "   ".into(),
            ..request()
        })
        .is_err());
        assert!(normalize_request(VideoCreateInput {
            kind: "extend_clip".into(),
            ..request()
        })
        .is_err());
        assert!(normalize_request(VideoCreateInput {
            kind: "image_to_video".into(),
            ..request()
        })
        .is_err());
    }

    #[test]
    fn catalog_pins_three_apache_files_and_checks_eight_gib_profile() {
        let model = find_model(VIDEO_MODEL_ID).unwrap();
        assert_eq!(model.files.len(), 3);
        assert_eq!(model.license, "Apache-2.0");
        assert!(model.files.iter().all(|file| file.sha256.len() == 64));
        assert!(model
            .files
            .iter()
            .all(|file| file.url.contains("Comfy-Org/Wan_2.2_ComfyUI_Repackaged")));
        let mut report = crate::hardware::detect_hardware();
        report.ram_bytes = Some(24 * GIB);
        report.gpus = vec![crate::hardware::GpuInfo {
            name: Some("Test GPU".to_owned()),
            vendor_id: None,
            device_id: None,
            adapter_ram_bytes: Some(8 * GIB),
            shared_system_memory_bytes: None,
            memory_source: None,
            memory_status: DataStatus::Available,
            kind: GpuKind::Discrete,
            driver_version: None,
            source: "test".to_owned(),
        }];
        let (compatible, _, _) = resource_assessment(model, Some(&report));
        assert!(compatible);
        report.gpus[0].adapter_ram_bytes = Some(4 * GIB);
        let (compatible, _, _) = resource_assessment(model, Some(&report));
        assert!(!compatible);
        report.gpus[0].adapter_ram_bytes = Some(8 * GIB);
        report.ram_bytes = Some(8 * GIB);
        let (compatible, _, _) = resource_assessment(model, Some(&report));
        assert!(!compatible);
    }
}
