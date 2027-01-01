//! Установка ACE-Step 1.5 из интерфейса UAW.
//!
//! Ставит официальный портативный движок (архив 7z с закреплённым SHA-256) и
//! 25 файлов MIT-весов turbo-модели, эмбеддингов, VAE и LM 0.6B с
//! Hugging Face (ревизии закреплены). Каждый файл проверяется по размеру и
//! SHA-256, загрузка продолжается после отмены, а рядом с проверенным файлом
//! пишется маркер `<файл>.uaw.json`.

use crate::hardware::detect_hardware;
use crate::installer::{
    download_file_with_retries_cancellable, ensure_free_space, remove_download_files,
};
use crate::music_engine::{
    locate_acestep_home, ACE_STEP_LICENSE, ACE_STEP_LM_REPO, ACE_STEP_LM_REVISION,
    ACE_STEP_MODEL_REPO, ACE_STEP_MODEL_REVISION,
};
use crate::runtime_install::{
    cancelled_message, check_cancel, is_cancelled, now_unix_ms, run_command_cancellable,
    sha256_file_cancellable, write_json_atomic, RuntimeInstallProgress, RuntimeSetupPart,
    RuntimeSetupResult, RuntimeSetupStatus,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

pub const ACESTEP_KIND: &str = "acestep";
pub const ACESTEP_HOME_RELATIVE: &str = "engines/acestep/ace-portable";
pub const ACESTEP_ARCHIVE_FILE: &str = "ACE-Step-1.5.7z";
pub const ACESTEP_ARCHIVE_URL: &str = "https://files.acemusic.ai/acemusic/win/ACE-Step-1.5.7z";
pub const ACESTEP_ARCHIVE_SIZE: u64 = 2_403_883_448;
pub const ACESTEP_ARCHIVE_SHA256: &str =
    "25402adb2a852a8792d0b562af7e9c7c5f84f35503542e0586fb6c033193e486";
pub const ACESTEP_WEIGHTS_TOTAL_BYTES: u64 = 7_709_375_886;
pub const ACESTEP_MIN_RAM_BYTES: u64 = 16 * 1024 * 1024 * 1024;
pub const ACESTEP_MIN_VRAM_BYTES: u64 = 6 * 1024 * 1024 * 1024;
pub const ACESTEP_VERSION: &str = "ACE-Step 1.5 · turbo + LM 0.6B";

const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * MIB;
const EXTRACT_TIMEOUT: Duration = Duration::from_secs(60 * 60);

/// Один файл весов. Для turbo-модели, эмбеддингов и VAE `remote_path`
/// включает папку внутри репозитория, для LM — совпадает с именем файла.
pub struct WeightFile {
    pub directory: &'static str,
    pub file_name: &'static str,
    pub repo: &'static str,
    pub revision: &'static str,
    pub remote_path: &'static str,
    pub size: u64,
    pub sha256: &'static str,
    /// Файл переписывается самим ACE-Step при старте (кэш torch.compile),
    /// поэтому после первого запуска его SHA-256 отличается от исходного.
    pub volatile: bool,
}

const TURBO: (&str, &str) = (ACE_STEP_MODEL_REPO, ACE_STEP_MODEL_REVISION);
const LM: (&str, &str) = (ACE_STEP_LM_REPO, ACE_STEP_LM_REVISION);

macro_rules! weight {
    ($dir:expr, $name:expr, $repo:expr, $remote:expr, $size:expr, $sha:expr) => {
        WeightFile {
            directory: $dir,
            file_name: $name,
            repo: $repo.0,
            revision: $repo.1,
            remote_path: $remote,
            size: $size,
            sha256: $sha,
            volatile: false,
        }
    };
    ($dir:expr, $name:expr, $repo:expr, $remote:expr, $size:expr, $sha:expr, volatile) => {
        WeightFile {
            directory: $dir,
            file_name: $name,
            repo: $repo.0,
            revision: $repo.1,
            remote_path: $remote,
            size: $size,
            sha256: $sha,
            volatile: true,
        }
    };
}

pub const WEIGHTS: &[WeightFile] = &[
    // Qwen3-Embedding-0.6B (текстовый энкодер turbo-профиля)
    weight!(
        "Qwen3-Embedding-0.6B",
        "added_tokens.json",
        TURBO,
        "Qwen3-Embedding-0.6B/added_tokens.json",
        707,
        "c0284b582e14987fbd3d5a2cb2bd139084371ed9acbae488829a1c900833c680"
    ),
    weight!(
        "Qwen3-Embedding-0.6B",
        "chat_template.jinja",
        TURBO,
        "Qwen3-Embedding-0.6B/chat_template.jinja",
        4_116,
        "87a2728cb8dc9fe424d624542f6060ec05a1d285ebbec578bb078900e33396b5"
    ),
    weight!(
        "Qwen3-Embedding-0.6B",
        "config.json",
        TURBO,
        "Qwen3-Embedding-0.6B/config.json",
        1_359,
        "bb23c1607cfe059a58d8f0196cf1cebb52082b1056b8e358a579da80a5759420"
    ),
    weight!(
        "Qwen3-Embedding-0.6B",
        "merges.txt",
        TURBO,
        "Qwen3-Embedding-0.6B/merges.txt",
        1_671_853,
        "8831e4f1a044471340f7c0a83d7bd71306a5b867e95fd870f74d0c5308a904d5"
    ),
    weight!(
        "Qwen3-Embedding-0.6B",
        "model.safetensors",
        TURBO,
        "Qwen3-Embedding-0.6B/model.safetensors",
        1_191_586_416,
        "0437e45c94563b09e13cb7a64478fc406947a93cb34a7e05870fc8dcd48e23fd"
    ),
    weight!(
        "Qwen3-Embedding-0.6B",
        "special_tokens_map.json",
        TURBO,
        "Qwen3-Embedding-0.6B/special_tokens_map.json",
        613,
        "76862e765266b85aa9459767e33cbaf13970f327a0e88d1c65846c2ddd3a1ecd"
    ),
    weight!(
        "Qwen3-Embedding-0.6B",
        "tokenizer.json",
        TURBO,
        "Qwen3-Embedding-0.6B/tokenizer.json",
        11_423_705,
        "def76fb086971c7867b829c23a26261e38d9d74e02139253b38aeb9df8b4b50a"
    ),
    weight!(
        "Qwen3-Embedding-0.6B",
        "tokenizer_config.json",
        TURBO,
        "Qwen3-Embedding-0.6B/tokenizer_config.json",
        5_404,
        "443bfa629eb16387a12edbf92a76f6a6f10b2af3b53d87ba1550adfcf45f7fa0"
    ),
    weight!(
        "Qwen3-Embedding-0.6B",
        "vocab.json",
        TURBO,
        "Qwen3-Embedding-0.6B/vocab.json",
        2_776_833,
        "ca10d7e9fb3ed18575dd1e277a2579c16d108e32f27439684afa0e10b1440910"
    ),
    // acestep-v15-turbo
    weight!(
        "acestep-v15-turbo",
        "config.json",
        TURBO,
        "acestep-v15-turbo/config.json",
        1_968,
        "74745ff704ea49164c3d2d1c99fc0670f3fc635a869f0aec2d1311e6a52d400a"
    ),
    weight!(
        "acestep-v15-turbo",
        "configuration_acestep_v15.py",
        TURBO,
        "acestep-v15-turbo/configuration_acestep_v15.py",
        13_130,
        "b89870c5c7a7ce060eb0bcdbb5ffc86b0b1a324ca325a26be552ea1b42496dc5",
        volatile
    ),
    weight!(
        "acestep-v15-turbo",
        "model.safetensors",
        TURBO,
        "acestep-v15-turbo/model.safetensors",
        4_787_825_604,
        "3f6e0797fad420a39bd33979eb6e840e30989e34a3794e843d23b60ec6e422d7"
    ),
    weight!(
        "acestep-v15-turbo",
        "modeling_acestep_v15_turbo.py",
        TURBO,
        "acestep-v15-turbo/modeling_acestep_v15_turbo.py",
        96_036,
        "c1ab0dd547124fee7ada449b2b86eae8201dc7d15889932643bbb67e3c982444",
        volatile
    ),
    weight!(
        "acestep-v15-turbo",
        "silence_latent.pt",
        TURBO,
        "acestep-v15-turbo/silence_latent.pt",
        3_841_215,
        "a778e9dd942f5e8b2c09c55370782d318834432b03dabbcdf70e6ed49ad6358b"
    ),
    // VAE
    weight!(
        "vae",
        "config.json",
        TURBO,
        "vae/config.json",
        425,
        "14e019904df567f26df750317a70e2bd08f9f8f3c40ff4a24c97d1cd3f20ccd2"
    ),
    weight!(
        "vae",
        "diffusion_pytorch_model.safetensors",
        TURBO,
        "vae/diffusion_pytorch_model.safetensors",
        337_431_388,
        "da17edb604c40deaf09e9b24974e590d1ca83a374070e5d0884cfa4bed9a99b0"
    ),
    // LM 0.6B
    weight!(
        "acestep-5Hz-lm-0.6B",
        "added_tokens.json",
        LM,
        "added_tokens.json",
        2_217_787,
        "db08b66a515fb5d6acca0b3492d25bb44e0deda6241fc1113ac0679d40558c48"
    ),
    weight!(
        "acestep-5Hz-lm-0.6B",
        "chat_template.jinja",
        LM,
        "chat_template.jinja",
        4_168,
        "a55ee1b1660128b7098723e0abcd92caa0788061051c62d51cbe87d9cf1974d8"
    ),
    weight!(
        "acestep-5Hz-lm-0.6B",
        "config.json",
        LM,
        "config.json",
        1_386,
        "873ca63808b74e1e008ab950114765553b898b489b9e077e80db83348a118384"
    ),
    weight!(
        "acestep-5Hz-lm-0.6B",
        "merges.txt",
        LM,
        "merges.txt",
        1_671_853,
        "8831e4f1a044471340f7c0a83d7bd71306a5b867e95fd870f74d0c5308a904d5"
    ),
    weight!(
        "acestep-5Hz-lm-0.6B",
        "model.safetensors",
        LM,
        "model.safetensors",
        1_325_804_024,
        "5d92a60806e2e88c04de58ddc6dde93f2bc8f1336162b3ad5853886c9bcc6b82"
    ),
    weight!(
        "acestep-5Hz-lm-0.6B",
        "special_tokens_map.json",
        LM,
        "special_tokens_map.json",
        1_824_199,
        "76e233bfc357b0b03d7b6e6ba8e799244f358552575a7cdadb78d3d19106b298"
    ),
    weight!(
        "acestep-5Hz-lm-0.6B",
        "tokenizer.json",
        LM,
        "tokenizer.json",
        24_321_939,
        "35af56c3f5cb3ea2cc578aa28a8937770981d504f183ac5c8c38baf4bbd4af4d"
    ),
    weight!(
        "acestep-5Hz-lm-0.6B",
        "tokenizer_config.json",
        LM,
        "tokenizer_config.json",
        14_072_925,
        "6cd70cdd89425971794f5235562edcc608b0629a6c4686ae51a8b8c8b8ba5e95"
    ),
    weight!(
        "acestep-5Hz-lm-0.6B",
        "vocab.json",
        LM,
        "vocab.json",
        2_776_833,
        "ca10d7e9fb3ed18575dd1e277a2579c16d108e32f27439684afa0e10b1440910"
    ),
];

#[derive(Debug, Clone, Serialize, Deserialize)]
struct WeightMarker {
    schema: u32,
    directory: String,
    file_name: String,
    sha256: String,
    size_bytes: u64,
    verified_at_unix_ms: u64,
    #[serde(default)]
    volatile: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct EngineMarker {
    schema: u32,
    archive_url: String,
    archive_sha256: String,
    archive_size_bytes: u64,
    installed_at_unix_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WeightState {
    Verified,
    Untracked,
    Missing,
    Damaged,
}

pub fn weight_url(weight: &WeightFile) -> String {
    format!(
        "https://huggingface.co/{}/resolve/{}/{}",
        weight.repo, weight.revision, weight.remote_path
    )
}

fn weight_path(home: &Path, weight: &WeightFile) -> PathBuf {
    home.join("checkpoints")
        .join(weight.directory)
        .join(weight.file_name)
}

fn weight_marker_path(file: &Path) -> PathBuf {
    let mut name: OsString = file.as_os_str().to_owned();
    name.push(".uaw.json");
    PathBuf::from(name)
}

fn read_weight_marker(file: &Path) -> Option<WeightMarker> {
    let bytes = fs::read(weight_marker_path(file)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn engine_marker_path(storage_root: &Path) -> PathBuf {
    storage_root
        .join("component-state")
        .join("acestep-engine.json")
}

fn read_engine_marker(storage_root: &Path) -> Option<EngineMarker> {
    let bytes = fs::read(engine_marker_path(storage_root)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn write_engine_marker(storage_root: &Path) -> Result<(), String> {
    write_json_atomic(
        &engine_marker_path(storage_root),
        &EngineMarker {
            schema: 1,
            archive_url: ACESTEP_ARCHIVE_URL.to_owned(),
            archive_sha256: ACESTEP_ARCHIVE_SHA256.to_owned(),
            archive_size_bytes: ACESTEP_ARCHIVE_SIZE,
            installed_at_unix_ms: now_unix_ms(),
        },
    )
}

fn write_weight_marker(
    file: &Path,
    weight: &WeightFile,
    sha256: &str,
    size_bytes: u64,
    volatile: bool,
) -> Result<(), String> {
    write_json_atomic(
        &weight_marker_path(file),
        &WeightMarker {
            schema: 1,
            directory: weight.directory.to_owned(),
            file_name: weight.file_name.to_owned(),
            sha256: sha256.to_owned(),
            size_bytes,
            verified_at_unix_ms: now_unix_ms(),
            volatile,
        },
    )
}

fn inspect_weight(home: &Path, weight: &WeightFile) -> WeightState {
    let path = weight_path(home, weight);
    let Ok(metadata) = fs::metadata(&path) else {
        return WeightState::Missing;
    };
    if !metadata.is_file() {
        return WeightState::Damaged;
    }
    let len = metadata.len();
    if let Some(marker) = read_weight_marker(&path) {
        let matches = marker.schema == 1
            && marker.directory == weight.directory
            && marker.file_name == weight.file_name
            && marker.size_bytes == len
            && if weight.volatile {
                marker.volatile
            } else {
                !marker.volatile
                    && marker.size_bytes == weight.size
                    && marker.sha256.eq_ignore_ascii_case(weight.sha256)
            };
        return if matches {
            WeightState::Verified
        } else {
            WeightState::Damaged
        };
    }
    if weight.volatile {
        if len > 0 {
            WeightState::Untracked
        } else {
            WeightState::Damaged
        }
    } else if len == weight.size {
        WeightState::Untracked
    } else {
        WeightState::Damaged
    }
}

fn engine_home(storage_root: &Path) -> (PathBuf, bool) {
    match locate_acestep_home(storage_root) {
        Some(home) => (home, true),
        None => (storage_root.join(ACESTEP_HOME_RELATIVE), false),
    }
}

pub fn status(storage_root: &Path) -> RuntimeSetupStatus {
    let (home, engine_installed) = engine_home(storage_root);
    let mut verified = 0_u32;
    let mut present = 0_u32;
    let mut damaged = 0_u32;
    let mut missing_bytes = 0_u64;
    for weight in WEIGHTS {
        match inspect_weight(&home, weight) {
            WeightState::Verified => {
                verified += 1;
                present += 1;
            }
            WeightState::Untracked => present += 1,
            WeightState::Missing => missing_bytes += weight.size,
            WeightState::Damaged => {
                damaged += 1;
                missing_bytes += weight.size;
            }
        }
    }
    let total_files = WEIGHTS.len() as u32;
    let weights_ready = present == total_files;
    let engine_verified = read_engine_marker(storage_root).is_some_and(|marker| {
        marker.schema == 1
            && marker.archive_sha256 == ACESTEP_ARCHIVE_SHA256
            && marker.archive_size_bytes == ACESTEP_ARCHIVE_SIZE
    });
    let installed = engine_installed && weights_ready && damaged == 0;
    let integrity = if installed && verified == total_files && engine_verified {
        "ok"
    } else if installed {
        "untracked"
    } else if damaged > 0 {
        "damaged"
    } else if engine_installed || present > 0 {
        "partial"
    } else {
        "not_installed"
    };
    let state = if installed {
        "ready"
    } else if integrity == "damaged" {
        "damaged"
    } else if engine_installed || present > 0 {
        "partial"
    } else {
        "not_installed"
    };
    let download_remaining_bytes = missing_bytes
        + if engine_installed {
            0
        } else {
            ACESTEP_ARCHIVE_SIZE
        };
    let min_free_bytes = if engine_installed {
        if missing_bytes == 0 {
            0
        } else {
            missing_bytes + 512 * MIB
        }
    } else {
        ACESTEP_ARCHIVE_SIZE * 4 + missing_bytes + GIB
    };
    let detail = match (state, integrity) {
        ("ready", "ok") => format!(
            "ACE-Step 1.5 готов: движок и {total_files} файлов весов проверены по SHA-256."
        ),
        ("ready", _) => format!(
            "ACE-Step 1.5 найден, файлы весов на месте ({present} из {total_files}). Нажмите «Установить», чтобы сверить SHA-256 и закрепить установку."
        ),
        ("damaged", _) => "Файлы ACE-Step повреждены или не совпадают по размеру. Нажмите «Восстановить»: UAW заново скачает повреждённые части.".to_owned(),
        ("partial", _) if engine_installed => format!(
            "Движок ACE-Step установлен, но веса загружены не полностью: готово {present} из {total_files} файлов. Нажмите «Продолжить установку»."
        ),
        ("partial", _) => format!(
            "Файлы весов ACE-Step найдены ({present} из {total_files}), но движок не установлен. Нажмите «Установить»."
        ),
        _ => "ACE-Step 1.5 не установлен. Нажмите «Установить»: UAW скачает портативный движок и MIT-веса turbo + LM 0.6B.".to_owned(),
    };
    let removable = home.starts_with(storage_root.join("engines")) && home.exists();
    RuntimeSetupStatus {
        kind: ACESTEP_KIND.to_owned(),
        state: state.to_owned(),
        installed,
        integrity: integrity.to_owned(),
        removable,
        detail,
        license: ACE_STEP_LICENSE.to_owned(),
        version: ACESTEP_VERSION.to_owned(),
        path: Some(home.to_string_lossy().to_string()),
        total_files,
        ready_files: present,
        download_total_bytes: ACESTEP_ARCHIVE_SIZE + ACESTEP_WEIGHTS_TOTAL_BYTES,
        download_remaining_bytes,
        min_free_bytes,
        min_ram_bytes: ACESTEP_MIN_RAM_BYTES,
        min_vram_bytes: ACESTEP_MIN_VRAM_BYTES,
        parts: vec![
            RuntimeSetupPart {
                id: "acestep-engine".to_owned(),
                label: "Движок ACE-Step 1.5".to_owned(),
                installed: engine_installed,
                integrity: if engine_installed && engine_verified {
                    "ok".to_owned()
                } else if engine_installed {
                    "untracked".to_owned()
                } else {
                    "not_installed".to_owned()
                },
                bytes: ACESTEP_ARCHIVE_SIZE,
            },
            RuntimeSetupPart {
                id: "acestep-weights".to_owned(),
                label: "Веса turbo + LM 0.6B".to_owned(),
                installed: weights_ready && damaged == 0,
                integrity: if weights_ready && damaged == 0 && verified == total_files {
                    "ok".to_owned()
                } else if weights_ready && damaged == 0 {
                    "untracked".to_owned()
                } else if damaged > 0 {
                    "damaged".to_owned()
                } else if present > 0 {
                    "partial".to_owned()
                } else {
                    "not_installed".to_owned()
                },
                bytes: ACESTEP_WEIGHTS_TOTAL_BYTES,
            },
        ],
    }
}

struct ThrottledProgress<'a, F: FnMut(RuntimeInstallProgress)> {
    inner: &'a mut F,
    last_ms: u64,
    last_phase: String,
    last_message: String,
    last_downloaded: u64,
}

impl<'a, F: FnMut(RuntimeInstallProgress)> ThrottledProgress<'a, F> {
    fn new(inner: &'a mut F) -> Self {
        Self {
            inner,
            last_ms: 0,
            last_phase: String::new(),
            last_message: String::new(),
            last_downloaded: 0,
        }
    }

    fn emit(&mut self, phase: &str, downloaded: u64, total: Option<u64>, message: &str) {
        let now = now_unix_ms();
        let immediate = matches!(phase, "prepare" | "verify" | "engine-extract" | "done");
        let changed = phase != self.last_phase || message != self.last_message;
        let step = downloaded.saturating_sub(self.last_downloaded) >= 4 * MIB;
        if immediate || changed || (step && now.saturating_sub(self.last_ms) >= 200) {
            self.last_phase = phase.to_owned();
            self.last_message = message.to_owned();
            self.last_ms = now;
            self.last_downloaded = downloaded;
            (self.inner)(RuntimeInstallProgress {
                kind: ACESTEP_KIND.to_owned(),
                phase: phase.to_owned(),
                downloaded,
                total,
                message: message.to_owned(),
            });
        }
    }
}

fn tail_text(text: &str, limit: usize) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return "процесс завершился без сообщения".to_owned();
    }
    let characters: Vec<char> = trimmed.chars().collect();
    if characters.len() <= limit {
        return trimmed.to_owned();
    }
    characters[characters.len() - limit..]
        .iter()
        .collect::<String>()
        .trim_start()
        .to_owned()
}

fn find_engine_root(staging: &Path) -> Option<PathBuf> {
    let contains = |path: &Path| {
        path.join("python_embeded").join("python.exe").is_file()
            && path.join("acestep").join("api_server.py").is_file()
    };
    if contains(staging) {
        return Some(staging.to_path_buf());
    }
    let children: Vec<PathBuf> = fs::read_dir(staging)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    if let Some(found) = children.iter().find(|path| contains(path)) {
        return Some(found.clone());
    }
    for child in &children {
        if let Ok(entries) = fs::read_dir(child) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() && contains(&path) {
                    return Some(path);
                }
            }
        }
    }
    None
}

fn system_tar() -> PathBuf {
    std::env::var_os("SystemRoot")
        .map(|root| PathBuf::from(root).join("System32").join("tar.exe"))
        .filter(|path| path.is_file())
        .unwrap_or_else(|| PathBuf::from("tar.exe"))
}

fn extract_engine_archive(
    archive: &Path,
    staging: &Path,
    cancel: &AtomicBool,
) -> Result<PathBuf, String> {
    let tar = system_tar();
    let args = vec![
        "-xf".to_owned(),
        archive.to_string_lossy().into_owned(),
        "-C".to_owned(),
        staging.to_string_lossy().into_owned(),
    ];
    let outcome = run_command_cancellable(
        &tar,
        &args,
        &BTreeMap::new(),
        Some(staging),
        cancel,
        EXTRACT_TIMEOUT,
    )?;
    if outcome.cancelled {
        return Err(cancelled_message());
    }
    if outcome.timed_out {
        return Err(
            "Распаковка архива ACE-Step 1.5 превысила лимит времени. Повторите установку."
                .to_owned(),
        );
    }
    if !outcome.success {
        return Err(format!(
            "Не удалось распаковать архив ACE-Step 1.5 (код {:?}): {}",
            outcome.code,
            tail_text(&outcome.stderr, 500)
        ));
    }
    find_engine_root(staging).ok_or_else(|| {
        "В архиве ACE-Step 1.5 не найден портативный движок (python_embeded/python.exe и acestep/api_server.py).".to_owned()
    })
}

fn cleanup_engine_leftovers(managed_root: &Path) {
    let Ok(entries) = fs::read_dir(managed_root) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if name.starts_with(".staging-") {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

fn check_resources(storage_root: &Path, current: &RuntimeSetupStatus) -> Result<(), String> {
    let report = detect_hardware();
    let vram = report
        .gpus
        .iter()
        .filter_map(|gpu| gpu.adapter_ram_bytes)
        .max()
        .unwrap_or(0);
    if vram < ACESTEP_MIN_VRAM_BYTES {
        return Err(format!(
            "Недостаточно видеопамяти для ACE-Step 1.5 (turbo + LM 0.6B): нужно не меньше 6 ГБ, обнаружено {:.1} ГБ. Установка не начата.",
            vram as f64 / 1_073_741_824.0
        ));
    }
    if let Some(ram) = report.ram_bytes {
        if ram < ACESTEP_MIN_RAM_BYTES {
            return Err(format!(
                "Недостаточно оперативной памяти для ACE-Step 1.5: нужно не меньше 16 ГБ, обнаружено {:.1} ГБ. Установка не начата.",
                ram as f64 / 1_073_741_824.0
            ));
        }
    }
    let required = current.min_free_bytes.max(1);
    ensure_free_space(storage_root, required, "установки ACE-Step 1.5")
}

pub fn install<F>(
    storage_root: &Path,
    cancel: &AtomicBool,
    mut on_progress: F,
) -> Result<RuntimeSetupResult, String>
where
    F: FnMut(RuntimeInstallProgress),
{
    let mut progress = ThrottledProgress::new(&mut on_progress);
    let current = status(storage_root);
    if current.installed && current.integrity == "ok" {
        return Ok(RuntimeSetupResult {
            kind: ACESTEP_KIND.to_owned(),
            installed: true,
            already_installed: true,
            path: current.path.unwrap_or_default(),
            bytes_downloaded: 0,
        });
    }
    check_cancel(cancel)?;
    check_resources(storage_root, &current)?;
    let total = Some(ACESTEP_ARCHIVE_SIZE + ACESTEP_WEIGHTS_TOTAL_BYTES);
    let (home, engine_present) = engine_home(storage_root);
    let mut completed: u64 = if engine_present {
        ACESTEP_ARCHIVE_SIZE
    } else {
        0
    };
    for weight in WEIGHTS {
        if matches!(
            inspect_weight(&home, weight),
            WeightState::Verified | WeightState::Untracked
        ) {
            completed += weight.size;
        }
    }
    let mut bytes_downloaded = 0_u64;

    if !engine_present {
        let managed_root = storage_root.join("engines").join("acestep");
        fs::create_dir_all(&managed_root)
            .map_err(|error| format!("cannot create ACE-Step directory: {error}"))?;
        cleanup_engine_leftovers(&managed_root);
        let downloads = storage_root.join("downloads");
        fs::create_dir_all(&downloads)
            .map_err(|error| format!("cannot create downloads directory: {error}"))?;
        let archive = downloads.join(ACESTEP_ARCHIVE_FILE);
        let baseline = completed;
        progress.emit(
            "engine-download",
            baseline,
            total,
            "Скачивание портативного ACE-Step 1.5…",
        );
        let downloaded = download_file_with_retries_cancellable(
            ACESTEP_ARCHIVE_URL,
            &archive,
            Some(ACESTEP_ARCHIVE_SIZE),
            cancel,
            |current, _total| {
                progress.emit(
                    "engine-download",
                    baseline + current.min(ACESTEP_ARCHIVE_SIZE),
                    total,
                    "Скачивание портативного ACE-Step 1.5…",
                );
            },
        )
        .map_err(|error| {
            if is_cancelled(&error) {
                cancelled_message()
            } else {
                format!("Не удалось скачать архив ACE-Step 1.5: {error}")
            }
        })?;
        if downloaded != ACESTEP_ARCHIVE_SIZE {
            return Err(format!(
                "Архив ACE-Step 1.5 загружен не полностью: {downloaded} из {ACESTEP_ARCHIVE_SIZE} байт."
            ));
        }
        progress.emit(
            "verify",
            baseline + ACESTEP_ARCHIVE_SIZE,
            total,
            "Проверка SHA-256 архива ACE-Step 1.5…",
        );
        let actual = sha256_file_cancellable(&archive, cancel)?;
        if !actual.eq_ignore_ascii_case(ACESTEP_ARCHIVE_SHA256) {
            remove_download_files(&archive);
            return Err(format!(
                "SHA-256 архива ACE-Step 1.5 не совпал: ожидалось {ACESTEP_ARCHIVE_SHA256}, получено {actual}. Повторите установку."
            ));
        }
        let staging = managed_root.join(format!(
            ".staging-engine-{}-{}",
            std::process::id(),
            now_unix_ms()
        ));
        fs::create_dir_all(&staging)
            .map_err(|error| format!("cannot create ACE-Step staging directory: {error}"))?;
        progress.emit(
            "engine-extract",
            baseline + ACESTEP_ARCHIVE_SIZE,
            total,
            "Распаковка ACE-Step 1.5…",
        );
        let engine_root = match extract_engine_archive(&archive, &staging, cancel) {
            Ok(root) => root,
            Err(error) => {
                let _ = fs::remove_dir_all(&staging);
                return Err(error);
            }
        };
        if home.exists() {
            if let Err(error) = fs::remove_dir_all(&home) {
                let _ = fs::remove_dir_all(&staging);
                return Err(format!(
                    "cannot replace incomplete ACE-Step engine: {error}"
                ));
            }
        }
        if let Some(parent) = home.parent() {
            fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        if let Err(error) = fs::rename(&engine_root, &home) {
            let _ = fs::remove_dir_all(&staging);
            return Err(format!("cannot move ACE-Step engine into place: {error}"));
        }
        let _ = fs::remove_dir_all(&staging);
        write_engine_marker(storage_root)?;
        remove_download_files(&archive);
        completed = baseline + ACESTEP_ARCHIVE_SIZE;
        bytes_downloaded += ACESTEP_ARCHIVE_SIZE;
    }

    let downloads = storage_root.join("downloads").join("acestep");
    for (index, weight) in WEIGHTS.iter().enumerate() {
        check_cancel(cancel)?;
        let final_path = weight_path(&home, weight);
        let label = format!("{}/{}", weight.directory, weight.file_name);
        match inspect_weight(&home, weight) {
            WeightState::Verified => continue,
            WeightState::Untracked if weight.volatile => {
                let metadata = fs::metadata(&final_path).map_err(|error| error.to_string())?;
                progress.emit("verify", completed, total, &format!("Проверка {label}…"));
                let sha = sha256_file_cancellable(&final_path, cancel)?;
                write_weight_marker(&final_path, weight, &sha, metadata.len(), true)?;
                continue;
            }
            WeightState::Untracked => {
                progress.emit(
                    "verify",
                    completed,
                    total,
                    &format!("Проверка SHA-256 {label}…"),
                );
                let sha = sha256_file_cancellable(&final_path, cancel)?;
                if sha.eq_ignore_ascii_case(weight.sha256) {
                    write_weight_marker(&final_path, weight, &sha, weight.size, false)?;
                    continue;
                }
            }
            WeightState::Missing | WeightState::Damaged => {}
        }
        let part = downloads
            .join(weight.directory)
            .join(format!("{}.part", weight.file_name));
        if let Some(parent) = part.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| format!("cannot create weights download directory: {error}"))?;
        }
        let baseline = completed;
        let message = format!(
            "Скачивание весов {label} ({}/{})…",
            index + 1,
            WEIGHTS.len()
        );
        progress.emit("weights-download", baseline, total, &message);
        let url = weight_url(weight);
        let downloaded = download_file_with_retries_cancellable(
            &url,
            &part,
            Some(weight.size),
            cancel,
            |current, _total| {
                progress.emit(
                    "weights-download",
                    baseline + current.min(weight.size),
                    total,
                    &format!("Скачивание весов {label}…"),
                );
            },
        )
        .map_err(|error| {
            if is_cancelled(&error) {
                cancelled_message()
            } else {
                format!("Не удалось скачать веса {label}: {error}")
            }
        })?;
        if downloaded != weight.size {
            return Err(format!(
                "Файл весов {label} загружен не полностью: {downloaded} из {} байт.",
                weight.size
            ));
        }
        progress.emit(
            "verify",
            baseline + weight.size,
            total,
            &format!("Проверка SHA-256 {label}…"),
        );
        let actual = sha256_file_cancellable(&part, cancel)?;
        if !actual.eq_ignore_ascii_case(weight.sha256) {
            remove_download_files(&part);
            return Err(format!(
                "SHA-256 файла весов {label} не совпал: ожидалось {}, получено {actual}. Повторите установку.",
                weight.sha256
            ));
        }
        if let Some(parent) = final_path.parent() {
            fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        if final_path.exists() {
            fs::remove_file(&final_path)
                .map_err(|error| format!("cannot replace {label}: {error}"))?;
        }
        fs::rename(&part, &final_path)
            .map_err(|error| format!("cannot finalize {label}: {error}"))?;
        remove_download_files(&part);
        write_weight_marker(&final_path, weight, weight.sha256, weight.size, false)?;
        completed = baseline + weight.size;
        bytes_downloaded += weight.size;
        progress.emit("weights-download", completed, total, &message);
    }
    check_cancel(cancel)?;
    write_engine_marker(storage_root)?;
    progress.emit(
        "done",
        ACESTEP_ARCHIVE_SIZE + ACESTEP_WEIGHTS_TOTAL_BYTES,
        total,
        "ACE-Step 1.5 готов",
    );
    Ok(RuntimeSetupResult {
        kind: ACESTEP_KIND.to_owned(),
        installed: true,
        already_installed: false,
        path: home.to_string_lossy().to_string(),
        bytes_downloaded,
    })
}

pub fn remove(storage_root: &Path) -> Result<RuntimeSetupStatus, String> {
    let located = locate_acestep_home(storage_root);
    let engines = storage_root.join("engines");
    if let Some(home) = &located {
        if !home.starts_with(&engines) {
            return Err(format!(
                "ACE-Step установлен вне папки данных UAW ({}). Уберите переменную UAW_ACESTEP_HOME или удалите папку вручную.",
                home.display()
            ));
        }
    }
    let mut managed_dirs: Vec<PathBuf> = vec![storage_root.join("engines").join("acestep")];
    if let Some(home) = &located {
        if let Ok(relative) = home.strip_prefix(&engines) {
            if let Some(first) = relative.components().next() {
                managed_dirs.push(engines.join(first.as_os_str()));
            }
        }
    }
    managed_dirs.sort();
    managed_dirs.dedup();
    for directory in managed_dirs {
        if directory.exists() {
            fs::remove_dir_all(&directory).map_err(|error| {
                format!(
                    "cannot remove ACE-Step from {}: {error}. Остановите ACE-Step и повторите.",
                    directory.display()
                )
            })?;
        }
    }
    let downloads = storage_root.join("downloads");
    let weights_downloads = downloads.join("acestep");
    if weights_downloads.exists() {
        let _ = fs::remove_dir_all(&weights_downloads);
    }
    remove_download_files(&downloads.join(ACESTEP_ARCHIVE_FILE));
    let marker = engine_marker_path(storage_root);
    if marker.exists() {
        let _ = fs::remove_file(marker);
    }
    Ok(status(storage_root))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(name: &str) -> PathBuf {
        let directory = std::env::temp_dir().join(format!(
            "uaw-acestep-{name}-{}-{}",
            std::process::id(),
            now_unix_ms()
        ));
        fs::create_dir_all(&directory).expect("temp root");
        directory
    }

    #[test]
    fn weights_table_is_complete_and_unique() {
        assert_eq!(WEIGHTS.len(), 25);
        let sum: u64 = WEIGHTS.iter().map(|weight| weight.size).sum();
        assert_eq!(sum, ACESTEP_WEIGHTS_TOTAL_BYTES);
        let mut keys = std::collections::BTreeSet::new();
        for weight in WEIGHTS {
            assert!(keys.insert(format!("{}/{}", weight.directory, weight.file_name)));
            assert_eq!(weight.sha256.len(), 64);
            assert!(weight
                .sha256
                .chars()
                .all(|symbol| symbol.is_ascii_hexdigit()));
            assert!(weight_url(weight).starts_with("https://huggingface.co/"));
            assert!(weight_url(weight).contains(weight.revision));
        }
        assert_eq!(WEIGHTS.iter().filter(|weight| weight.volatile).count(), 2);
    }

    #[test]
    fn status_is_not_installed_on_empty_root() {
        let root = temp_root("empty");
        let state = status(&root);
        assert_eq!(state.kind, ACESTEP_KIND);
        assert_eq!(state.state, "not_installed");
        assert!(!state.installed);
        assert_eq!(state.total_files, 25);
        assert_eq!(state.ready_files, 0);
        assert_eq!(
            state.download_remaining_bytes,
            ACESTEP_ARCHIVE_SIZE + ACESTEP_WEIGHTS_TOTAL_BYTES
        );
        assert!(!state.removable);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn volatile_weight_accepts_runtime_rewrite() {
        let root = temp_root("volatile");
        let home = root.join("home");
        let weight = WEIGHTS
            .iter()
            .find(|weight| weight.volatile)
            .expect("volatile weight");
        let file = weight_path(&home, weight);
        fs::create_dir_all(file.parent().expect("parent")).expect("weights dir");
        assert_eq!(inspect_weight(&home, weight), WeightState::Missing);
        fs::write(&file, b"# rewritten by runtime\n").expect("write");
        assert_eq!(inspect_weight(&home, weight), WeightState::Untracked);
        let changed = b"# rewritten twice by runtime\n";
        write_weight_marker(&file, weight, &"0".repeat(64), changed.len() as u64, true)
            .expect("marker");
        fs::write(&file, changed).expect("rewrite");
        assert_eq!(inspect_weight(&home, weight), WeightState::Verified);
        fs::remove_file(&file).expect("remove");
        assert_eq!(inspect_weight(&home, weight), WeightState::Missing);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn regular_weight_requires_matching_size_and_marker() {
        let root = temp_root("regular");
        let home = root.join("home");
        let weight = WEIGHTS
            .iter()
            .find(|weight| !weight.volatile && weight.size == 613)
            .expect("small weight");
        let file = weight_path(&home, weight);
        fs::create_dir_all(file.parent().expect("parent")).expect("weights dir");
        fs::write(&file, vec![0u8; weight.size as usize]).expect("write");
        assert_eq!(inspect_weight(&home, weight), WeightState::Untracked);
        write_weight_marker(&file, weight, weight.sha256, weight.size, false).expect("marker");
        assert_eq!(inspect_weight(&home, weight), WeightState::Verified);
        fs::write(&file, b"short").expect("truncate");
        assert_eq!(inspect_weight(&home, weight), WeightState::Damaged);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn remove_deletes_managed_engine_and_downloads() {
        let root = temp_root("remove");
        let home = root.join(ACESTEP_HOME_RELATIVE);
        fs::create_dir_all(home.join("python_embeded")).expect("python dir");
        fs::create_dir_all(home.join("acestep")).expect("acestep dir");
        fs::write(home.join("python_embeded").join("python.exe"), b"fake").expect("python");
        fs::write(home.join("acestep").join("api_server.py"), b"fake").expect("api");
        fs::create_dir_all(root.join("downloads").join("acestep")).expect("downloads");
        fs::write(
            root.join("downloads").join(ACESTEP_ARCHIVE_FILE),
            b"archive",
        )
        .expect("archive");
        write_engine_marker(&root).expect("marker");
        let before = status(&root);
        assert!(before.removable);
        let state = remove(&root).expect("remove");
        assert!(!home.exists());
        assert!(!root.join("engines").join("acestep").exists());
        assert!(!root.join("downloads").join("acestep").exists());
        assert_eq!(state.state, "not_installed");
        let _ = fs::remove_dir_all(&root);
    }
}
