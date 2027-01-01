//! Каталог внешних компонентов (движков) и их установка:
//! загрузка с официального источника, проверка SHA-256 и безопасная распаковка.

use crate::catalog::active_components;
use crate::installer::{
    download_file_with_retries, ensure_free_space, remove_download_files, InstallProgress,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ComponentVariant {
    pub id: String,
    pub label: String,
    pub url: String,
    pub sha256: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ComponentSpec {
    pub id: String,
    pub name: String,
    pub description: String,
    pub version: String,
    pub homepage: String,
    pub note: String,
    pub variants: Vec<ComponentVariant>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ComponentInstallResult {
    pub id: String,
    pub version: String,
    pub path: String,
    pub executable: Option<String>,
    pub already_installed: bool,
    pub bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ComponentState {
    pub id: String,
    pub installed: bool,
    pub present: bool,
    pub version: Option<String>,
    pub variant: Option<String>,
    pub integrity: String,
    pub update_available: bool,
    pub repair_available: bool,
    pub rollback_available: bool,
    pub previous_version: Option<String>,
    pub executable: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct RollbackPruneReport {
    pub removed: Vec<String>,
    pub freed_bytes: u64,
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct ComponentRecordSummary {
    version: String,
    variant: Option<String>,
    sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredComponentRecord {
    id: String,
    version: String,
    variant: Option<String>,
    sha256: String,
    executable: Option<String>,
    installed_at_unix_ms: u64,
    previous: Option<ComponentRecordSummary>,
}

impl StoredComponentRecord {
    fn summary(&self) -> ComponentRecordSummary {
        ComponentRecordSummary {
            version: self.version.clone(),
            variant: self.variant.clone(),
            sha256: self.sha256.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ComponentJournal {
    id: String,
    action: String,
    phase: String,
    staging: Option<String>,
    version: Option<String>,
    variant: Option<String>,
    sha256: Option<String>,
    previous: Option<ComponentRecordSummary>,
}

fn variant(id: &str, label: &str, url: &str, sha256: &str, size_bytes: u64) -> ComponentVariant {
    ComponentVariant {
        id: id.to_owned(),
        label: label.to_owned(),
        url: url.to_owned(),
        sha256: sha256.to_owned(),
        size_bytes,
    }
}

/// Зафиксированный каталог компонентов. Версии, ссылки и SHA-256 взяты из
/// официальных источников и не меняются до обновления каталога.
pub fn components() -> Vec<ComponentSpec> {
    vec![
        ComponentSpec {
            id: "ffmpeg".into(),
            name: "FFmpeg 9.0.2".into(),
            description: "Аудио и видео: конвертация, извлечение кадров, работа с дорожками.".into(),
            version: "9.0.2".into(),
            homepage: "https://www.gyan.dev/ffmpeg/builds/".into(),
            note: "Сборка essentials с gyan.dev — её рекомендует ffmpeg.org для Windows.".into(),
            variants: vec![variant(
                "default",
                "Windows x64",
                "https://www.gyan.dev/ffmpeg/builds/packages/ffmpeg-9.0.2-essentials_build.zip",
                "60f467265b1e312373dbcd92200c2618a74850f98d3d078e94296bb3fa2047ba",
                114_768_076,
            )],
        },
        ComponentSpec {
            id: "blender".into(),
            name: "Blender 4.5 LTS".into(),
            description: "3D: конвертация моделей STL, OBJ, GLTF и GLB.".into(),
            version: "4.5.12".into(),
            homepage: "https://download.blender.org/release/Blender4.5/".into(),
            note: "Официальная portable-сборка Blender Foundation, без установщика и прав администратора.".into(),
            variants: vec![variant(
                "default",
                "Windows x64",
                "https://download.blender.org/release/Blender4.5/blender-4.5.12-windows-x64.zip",
                "317ef64e7a2c3cc79ec810c766ae9828aff865bea78039dc695b3f1118c34b4f",
                398_917_359,
            )],
        },
        ComponentSpec {
            id: "freecad".into(),
            name: "FreeCAD 26.3".into(),
            description: "CAD: экспорт FCStd → STEP через FreeCADCmd.".into(),
            version: "26.3".into(),
            homepage: "https://www.freecad.org/downloads.php".into(),
            note: "Официальный portable-архив FreeCAD с GitHub Releases.".into(),
            variants: vec![variant(
                "default",
                "Windows x64",
                "https://github.com/FreeCAD/FreeCAD/releases/download/26.3/FreeCAD_26.3-Windows-x86_64.7z",
                "097f7bb05e43770583599ed9f079ae3a70649be23a776fa7c426cb33c3413a5a",
                361_281_290,
            )],
        },
        ComponentSpec {
            id: "comfyui".into(),
            name: "ComfyUI 0.49.0".into(),
            description: "Генерация изображений: локальный ComfyUI с собственным Python.".into(),
            version: "0.49.0".into(),
            homepage: "https://github.com/Comfy-Org/ComfyUI/releases".into(),
            note: "Портативная сборка; вариант выбирается по видеокарте (NVIDIA, AMD или Intel).".into(),
            variants: vec![
                variant(
                    "nvidia",
                    "NVIDIA GPU",
                    "https://github.com/Comfy-Org/ComfyUI/releases/download/v0.49.0/ComfyUI_windows_portable_nvidia.7z",
                    "e9b0c0ca2cb171082f814489e106e377aaa20034aa3a9acb3ffd32667e95405d",
                    2_061_674_932,
                ),
                variant(
                    "amd",
                    "AMD GPU",
                    "https://github.com/Comfy-Org/ComfyUI/releases/download/v0.49.0/ComfyUI_windows_portable_amd.7z",
                    "3bc31e33469ad9872cda1b7bd1be7ee05f462135dc1014ca5217dcad5f8e4cef",
                    1_678_968_836,
                ),
                variant(
                    "intel",
                    "Intel GPU",
                    "https://github.com/Comfy-Org/ComfyUI/releases/download/v0.49.0/ComfyUI_windows_portable_intel.7z",
                    "93844b395fbb93b2c13473634c15ebcffcbc29302cc4fb217543922c355ff68c",
                    1_493_782_742,
                ),
            ],
        },
    ]
}

/// Имена исполняемых файлов, по которым проверяется установка компонента.
pub fn component_executables(component_id: &str) -> &'static [&'static str] {
    match component_id {
        "ffmpeg" => &["ffmpeg.exe"],
        "blender" => &["blender.exe"],
        "freecad" => &["FreeCADCmd.exe", "freecadcmd.exe"],
        "comfyui" => &["python.exe"],
        _ => &[],
    }
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file =
        File::open(path).map_err(|error| format!("cannot open downloaded file: {error}"))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| format!("checksum read failed: {error}"))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    let digest = hasher.finalize();
    Ok(digest.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn extract_zip(archive_path: &Path, destination: &Path) -> Result<(), String> {
    let file = File::open(archive_path).map_err(|error| format!("cannot open archive: {error}"))?;
    let mut archive =
        zip::ZipArchive::new(file).map_err(|error| format!("invalid zip archive: {error}"))?;
    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .map_err(|error| format!("zip entry error: {error}"))?;
        let Some(relative) = entry.enclosed_name() else {
            return Err("zip archive contains an unsafe path".to_owned());
        };
        let out_path = destination.join(&relative);
        if entry.is_dir() {
            fs::create_dir_all(&out_path).map_err(|error| error.to_string())?;
        } else {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent).map_err(|error| error.to_string())?;
            }
            let mut out = File::create(&out_path).map_err(|error| error.to_string())?;
            std::io::copy(&mut entry, &mut out).map_err(|error| error.to_string())?;
        }
    }
    Ok(())
}

fn extract_7z(archive_path: &Path, destination: &Path) -> Result<(), String> {
    // Windows 11 поставляется с bsdtar (tar.exe), который умеет читать 7z.
    let tar = std::env::var_os("SystemRoot")
        .map(|root| PathBuf::from(root).join("System32").join("tar.exe"))
        .filter(|path| path.is_file())
        .unwrap_or_else(|| PathBuf::from("tar.exe"));
    let mut command = Command::new(&tar);
    command
        .arg("-xf")
        .arg(archive_path)
        .arg("-C")
        .arg(destination);
    crate::process::hide_console_window(&mut command);
    let status = command
        .status()
        .map_err(|error| format!("cannot start tar.exe: {error}"))?;
    if !status.success() {
        return Err(format!(
            "tar.exe exited with code {:?} while extracting 7z",
            status.code()
        ));
    }
    Ok(())
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_millis().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0)
}

fn component_state_root(storage_root: &Path) -> PathBuf {
    storage_root.join("component-state")
}

fn component_record_path(storage_root: &Path, component_id: &str) -> PathBuf {
    component_state_root(storage_root).join(format!("{component_id}.json"))
}

fn component_journal_path(storage_root: &Path, component_id: &str) -> PathBuf {
    component_state_root(storage_root).join(format!("{component_id}.journal.json"))
}

fn component_rollback_path(storage_root: &Path, component_id: &str) -> PathBuf {
    storage_root.join("component-rollback").join(component_id)
}

fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("cannot create component state directory: {error}"))?;
    }
    let bytes = serde_json::to_vec_pretty(value).map_err(|error| error.to_string())?;
    let temporary = path.with_extension(format!("tmp-{}", std::process::id()));
    fs::write(&temporary, bytes)
        .map_err(|error| format!("cannot write component state: {error}"))?;
    if path.exists() {
        fs::remove_file(path)
            .map_err(|error| format!("cannot replace component state: {error}"))?;
    }
    fs::rename(&temporary, path)
        .map_err(|error| format!("cannot finalize component state: {error}"))
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>, String> {
    if !path.exists() {
        return Ok(None);
    }
    let bytes = fs::read(path).map_err(|error| format!("cannot read component state: {error}"))?;
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|error| format!("component state is damaged: {error}"))
}

fn read_record(
    storage_root: &Path,
    component_id: &str,
) -> Result<Option<StoredComponentRecord>, String> {
    read_json(&component_record_path(storage_root, component_id))
}

fn read_journal(
    storage_root: &Path,
    component_id: &str,
) -> Result<Option<ComponentJournal>, String> {
    read_json(&component_journal_path(storage_root, component_id))
}

fn write_journal(storage_root: &Path, journal: &ComponentJournal) -> Result<(), String> {
    write_json_atomic(&component_journal_path(storage_root, &journal.id), journal)
}

fn remove_journal(storage_root: &Path, component_id: &str) {
    let _ = fs::remove_file(component_journal_path(storage_root, component_id));
}

fn safe_staging_name(name: &str) -> Result<&str, String> {
    let mut components = Path::new(name).components();
    match (components.next(), components.next()) {
        (Some(std::path::Component::Normal(_)), None) => Ok(name),
        _ => Err("component journal contains an unsafe staging name".to_owned()),
    }
}

fn staging_path(
    storage_root: &Path,
    journal: &ComponentJournal,
) -> Result<Option<PathBuf>, String> {
    journal
        .staging
        .as_deref()
        .map(safe_staging_name)
        .transpose()
        .map(|name| name.map(|name| storage_root.join("engines").join(name)))
}

fn relative_executable(target: &Path, executable: &Path) -> Option<String> {
    executable
        .strip_prefix(target)
        .ok()
        .map(|path| path.to_string_lossy().replace('\\', "/"))
}

fn finalize_installed(
    storage_root: &Path,
    spec: &ComponentSpec,
    journal: &ComponentJournal,
    executable: &Path,
) -> Result<(), String> {
    let target = storage_root.join("engines").join(&spec.id);
    let version = journal
        .version
        .clone()
        .ok_or_else(|| "component journal has no version".to_owned())?;
    let sha256 = journal
        .sha256
        .clone()
        .ok_or_else(|| "component journal has no checksum".to_owned())?;
    write_json_atomic(
        &component_record_path(storage_root, &spec.id),
        &StoredComponentRecord {
            id: spec.id.clone(),
            version,
            variant: journal.variant.clone(),
            sha256,
            executable: relative_executable(&target, executable),
            installed_at_unix_ms: now_unix_ms(),
            previous: journal.previous.clone(),
        },
    )
}

fn finalize_rollback(
    storage_root: &Path,
    spec: &ComponentSpec,
    journal: &ComponentJournal,
    executable: &Path,
) -> Result<(), String> {
    let target = storage_root.join("engines").join(&spec.id);
    let version = journal
        .version
        .clone()
        .ok_or_else(|| "rollback journal has no version".to_owned())?;
    write_json_atomic(
        &component_record_path(storage_root, &spec.id),
        &StoredComponentRecord {
            id: spec.id.clone(),
            version,
            variant: journal.variant.clone(),
            sha256: journal.sha256.clone().unwrap_or_default(),
            executable: relative_executable(&target, executable),
            installed_at_unix_ms: now_unix_ms(),
            previous: None,
        },
    )
}

fn restore_rollback_directory(storage_root: &Path, component_id: &str) {
    let target = storage_root.join("engines").join(component_id);
    let rollback = component_rollback_path(storage_root, component_id);
    if !target.exists() && rollback.exists() {
        if let Some(parent) = target.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::rename(&rollback, &target);
    }
}

fn recover_component(
    storage_root: &Path,
    component_id: &str,
    executables: &[&str],
) -> Result<(), String> {
    let Some(journal) = read_journal(storage_root, component_id)? else {
        return Ok(());
    };
    if journal.id != component_id {
        return Err("component journal belongs to another component".to_owned());
    }
    let Some(spec) = active_components(storage_root)
        .into_iter()
        .find(|item| item.id == component_id)
    else {
        remove_journal(storage_root, component_id);
        return Ok(());
    };
    let target = storage_root.join("engines").join(component_id);
    let rollback = component_rollback_path(storage_root, component_id);
    let staging = staging_path(storage_root, &journal)?;
    let found = crate::hardware::find_managed_engine(storage_root, component_id, executables);

    match journal.action.as_str() {
        "install" | "update" | "repair" => match journal.phase.as_str() {
            "prepared" => {
                if let Some(staging) = staging {
                    let _ = fs::remove_dir_all(staging);
                }
            }
            "old_removed" | "installed" => {
                let staging_still_exists = staging.as_ref().is_some_and(|path| path.exists());
                let new_install_is_complete =
                    found.is_some() && (journal.phase == "installed" || !staging_still_exists);
                if new_install_is_complete {
                    finalize_installed(
                        storage_root,
                        &spec,
                        &journal,
                        found.as_deref().expect("checked above"),
                    )?;
                } else {
                    if journal.phase == "installed" && target.exists() {
                        fs::remove_dir_all(&target)
                            .map_err(|error| format!("cannot remove incomplete update: {error}"))?;
                    }
                    if let Some(staging) = staging {
                        let _ = fs::remove_dir_all(staging);
                    }
                    restore_rollback_directory(storage_root, component_id);
                }
            }
            other => return Err(format!("unknown component journal phase: {other}")),
        },
        "rollback" => {
            let current_backup = staging_path(storage_root, &journal)?;
            match journal.phase.as_str() {
                "prepared" => {}
                "old_removed" | "installed" => {
                    if rollback.exists() {
                        // Файлы отката ещё не перенесены на место текущей версии.
                        if current_backup.as_ref().is_some_and(|path| path.exists()) {
                            if target.exists() {
                                if let Some(backup) = current_backup {
                                    let _ = fs::remove_dir_all(backup);
                                }
                            } else if let Some(backup) = current_backup {
                                let _ = fs::rename(backup, &target);
                            }
                        }
                    } else if let Some(executable) = found.as_deref() {
                        finalize_rollback(storage_root, &spec, &journal, executable)?;
                        if let Some(backup) = current_backup {
                            let _ = fs::remove_dir_all(backup);
                        }
                    } else {
                        if target.exists() {
                            let _ = fs::remove_dir_all(&target);
                        }
                        if let Some(backup) = current_backup {
                            if backup.exists() && !target.exists() {
                                let _ = fs::rename(backup, &target);
                            }
                        }
                    }
                }
                other => return Err(format!("unknown rollback journal phase: {other}")),
            }
        }
        other => return Err(format!("unknown component journal action: {other}")),
    }
    remove_journal(storage_root, component_id);
    Ok(())
}

/// Завершает или отменяет незавершённые замены компонентов по журналу.
/// Вызывается при запуске приложения до открытия пользовательских сценариев.
pub fn recover_components(storage_root: &Path) -> Result<(), String> {
    for spec in active_components(storage_root) {
        recover_component(storage_root, &spec.id, component_executables(&spec.id))
            .map_err(|error| format!("cannot recover {}: {error}", spec.id))?;
    }
    Ok(())
}

/// Возвращает быстро проверяемое состояние компонентов: наличие исполняемого
/// файла, запись установки, доступность обновления и предыдущей версии.
pub fn component_states(storage_root: &Path) -> Vec<ComponentState> {
    let _ = recover_components(storage_root);
    active_components(storage_root)
        .into_iter()
        .map(|spec| {
            let executables = component_executables(&spec.id);
            let found = crate::hardware::find_managed_engine(storage_root, &spec.id, executables);
            let target = storage_root.join("engines").join(&spec.id);
            let record_result = read_record(storage_root, &spec.id);
            let record = record_result.as_ref().ok().and_then(|value| value.as_ref());
            let record_present = component_record_path(storage_root, &spec.id).exists();
            let present = target.exists() || record_present || found.is_some();
            let record_matches = record.is_some_and(|item| {
                item.id == spec.id
                    && found.as_ref().is_some_and(|executable| {
                        relative_executable(&target, executable) == item.executable
                    })
            });
            let integrity = if found.is_some() && record_matches {
                "ok"
            } else if found.is_some() && record.is_none() && record_result.is_ok() {
                "untracked"
            } else if present {
                "damaged"
            } else {
                "not_installed"
            }
            .to_owned();
            let rollback_present = component_rollback_path(storage_root, &spec.id).is_dir();
            let previous = record.and_then(|item| item.previous.clone());
            ComponentState {
                id: spec.id.clone(),
                installed: found.is_some(),
                present,
                version: record.map(|item| item.version.clone()),
                variant: record.and_then(|item| item.variant.clone()),
                integrity,
                update_available: record.is_some_and(|item| item.version != spec.version),
                repair_available: present,
                rollback_available: rollback_present && previous.is_some(),
                previous_version: previous.map(|item| item.version),
                executable: found.map(|path| path.to_string_lossy().to_string()),
            }
        })
        .collect()
}

/// Removes only verified previous versions whose replacement has stayed healthy
/// for at least `max_age_ms`. Damaged installations and interrupted updates are
/// never used as a reason to discard a rollback copy.
pub fn prune_component_rollbacks(storage_root: &Path, max_age_ms: u64) -> RollbackPruneReport {
    let mut report = RollbackPruneReport::default();
    let now = now_unix_ms();
    for state in component_states(storage_root) {
        if state.integrity != "ok" || !state.rollback_available {
            continue;
        }
        let Ok(Some(record)) = read_record(storage_root, &state.id) else {
            continue;
        };
        if record.previous.is_none() || now.saturating_sub(record.installed_at_unix_ms) < max_age_ms
        {
            continue;
        }
        let rollback = component_rollback_path(storage_root, &state.id);
        let bytes = tree_size(&rollback).unwrap_or(0);
        match fs::remove_dir_all(&rollback) {
            Ok(()) => {
                let mut updated = record;
                updated.previous = None;
                if let Err(error) =
                    write_json_atomic(&component_record_path(storage_root, &state.id), &updated)
                {
                    report.errors.push(format!(
                        "{}: cannot update component record: {error}",
                        state.id
                    ));
                    continue;
                }
                report.freed_bytes = report.freed_bytes.saturating_add(bytes);
                report.removed.push(state.id);
            }
            Err(error) => report
                .errors
                .push(format!("{}: cannot remove old rollback: {error}", state.id)),
        }
    }
    report
}

fn tree_size(path: &Path) -> Result<u64, String> {
    let mut total = 0u64;
    let mut pending = vec![path.to_path_buf()];
    while let Some(current) = pending.pop() {
        let metadata = fs::symlink_metadata(&current).map_err(|error| error.to_string())?;
        if metadata.file_type().is_symlink() {
            continue;
        }
        if metadata.is_dir() {
            for entry in fs::read_dir(&current).map_err(|error| error.to_string())? {
                pending.push(entry.map_err(|error| error.to_string())?.path());
            }
        } else {
            total = total.saturating_add(metadata.len());
        }
    }
    Ok(total)
}

/// Скачивает, проверяет SHA-256 и распаковывает компонент в
/// `<storage_root>/engines/<id>`. Если компонент уже установлен, возвращает
/// его без повторной загрузки.
pub fn install_component<F: FnMut(InstallProgress)>(
    storage_root: &Path,
    component_id: &str,
    variant_id: Option<&str>,
    on_progress: F,
) -> Result<ComponentInstallResult, String> {
    manage_component(
        storage_root,
        component_id,
        variant_id,
        "install",
        on_progress,
    )
}

/// Активирует уже распакованный и проверенный каталог компонента: установка,
/// восстановление и обновление получают один журнал, одну проверку
/// исполняемого файла и один откат.
pub(crate) fn activate_prepared_component(
    storage_root: &Path,
    spec: &ComponentSpec,
    version: &str,
    variant: &str,
    sha256: &str,
    staging_name: &str,
    action: &str,
) -> Result<PathBuf, String> {
    if !matches!(action, "install" | "repair" | "update") {
        return Err(format!("unknown installation action: {action}"));
    }
    safe_staging_name(staging_name)?;
    let executables = component_executables(&spec.id);
    recover_component(storage_root, &spec.id, executables)?;
    let install_root = storage_root.join("engines");
    let target_dir = install_root.join(&spec.id);
    let staging = install_root.join(staging_name);
    if !staging.is_dir() {
        return Err("prepared component directory does not exist".to_owned());
    }
    let found_before = crate::hardware::find_managed_engine(storage_root, &spec.id, executables);
    let record_result = read_record(storage_root, &spec.id);
    let record_before = record_result.as_ref().ok().and_then(|value| value.as_ref());
    let target_was_healthy = found_before.is_some();
    let rollback = component_rollback_path(storage_root, &spec.id);
    if !target_was_healthy && rollback.exists() {
        fs::remove_dir_all(&rollback)
            .map_err(|error| format!("cannot remove obsolete rollback version: {error}"))?;
    }
    let previous =
        if target_was_healthy {
            Some(record_before.map(StoredComponentRecord::summary).unwrap_or(
                ComponentRecordSummary {
                    version: "unknown".into(),
                    variant: None,
                    sha256: String::new(),
                },
            ))
        } else {
            None
        };
    let mut journal = ComponentJournal {
        id: spec.id.clone(),
        action: action.to_owned(),
        phase: "prepared".into(),
        staging: Some(staging_name.to_owned()),
        version: Some(version.to_owned()),
        variant: Some(variant.to_owned()),
        sha256: Some(sha256.to_owned()),
        previous,
    };
    write_journal(storage_root, &journal)?;

    let activation = (|| -> Result<PathBuf, String> {
        journal.phase = "old_removed".into();
        write_journal(storage_root, &journal)?;
        if target_was_healthy {
            if rollback.exists() {
                fs::remove_dir_all(&rollback)
                    .map_err(|error| format!("cannot replace rollback version: {error}"))?;
            }
            if let Some(parent) = rollback.parent() {
                fs::create_dir_all(parent)
                    .map_err(|error| format!("cannot create rollback directory: {error}"))?;
            }
            fs::rename(&target_dir, &rollback)
                .map_err(|error| format!("cannot preserve previous version: {error}"))?;
        } else if target_dir.exists() {
            fs::remove_dir_all(&target_dir)
                .map_err(|error| format!("cannot remove damaged install: {error}"))?;
        }
        fs::rename(&staging, &target_dir)
            .map_err(|error| format!("cannot move installed files into place: {error}"))?;
        journal.phase = "installed".into();
        write_journal(storage_root, &journal)?;
        let executable = crate::hardware::find_managed_engine(storage_root, &spec.id, executables)
            .ok_or_else(|| "installed component has no expected executable".to_owned())?;
        finalize_installed(storage_root, spec, &journal, &executable)?;
        remove_journal(storage_root, &spec.id);
        Ok(executable)
    })();
    match activation {
        Ok(executable) => Ok(executable),
        Err(error) => {
            let _ = recover_component(storage_root, &spec.id, executables);
            Err(error)
        }
    }
}

/// Управляет установкой компонента. Действия: install, repair, update и
/// rollback. Перед изменением файлов незавершённая операция восстанавливается
/// по журналу, поэтому сбой между переименованиями не теряет рабочую версию.
pub fn manage_component<F: FnMut(InstallProgress)>(
    storage_root: &Path,
    component_id: &str,
    variant_id: Option<&str>,
    action: &str,
    mut on_progress: F,
) -> Result<ComponentInstallResult, String> {
    let action = match action {
        "install" | "repair" | "update" | "rollback" => action,
        other => return Err(format!("unknown component action: {other}")),
    };
    let spec = active_components(storage_root)
        .into_iter()
        .find(|item| item.id == component_id)
        .ok_or_else(|| format!("unknown component: {component_id}"))?;
    let executables = component_executables(&spec.id);
    recover_component(storage_root, &spec.id, executables)?;
    let install_root = storage_root.join("engines");
    let target_dir = install_root.join(&spec.id);

    if action == "rollback" {
        let record = read_record(storage_root, &spec.id)?
            .ok_or_else(|| "установленная версия не найдена в журнале".to_owned())?;
        let previous = record
            .previous
            .ok_or_else(|| "предыдущая версия недоступна".to_owned())?;
        let rollback = component_rollback_path(storage_root, &spec.id);
        if !rollback.is_dir() {
            return Err("файлы предыдущей версии не найдены".to_owned());
        }
        on_progress(InstallProgress {
            component: spec.id.clone(),
            phase: "rollback".into(),
            downloaded: 0,
            total: None,
            message: "Возврат предыдущей версии".into(),
        });
        let current_backup_name = format!(
            ".rollback-current-{}-{}-{}",
            spec.id,
            std::process::id(),
            now_unix_ms()
        );
        let current_backup = install_root.join(&current_backup_name);
        let mut journal = ComponentJournal {
            id: spec.id.clone(),
            action: "rollback".into(),
            phase: "prepared".into(),
            staging: Some(current_backup_name),
            version: Some(previous.version.clone()),
            variant: previous.variant.clone(),
            sha256: Some(previous.sha256.clone()),
            previous: None,
        };
        write_journal(storage_root, &journal)?;
        journal.phase = "old_removed".into();
        write_journal(storage_root, &journal)?;
        if target_dir.exists() {
            if let Err(error) = fs::rename(&target_dir, &current_backup) {
                remove_journal(storage_root, &spec.id);
                return Err(format!("cannot preserve current version: {error}"));
            }
        }
        if let Err(error) = fs::rename(&rollback, &target_dir) {
            if current_backup.exists() && !target_dir.exists() {
                let _ = fs::rename(&current_backup, &target_dir);
            }
            remove_journal(storage_root, &spec.id);
            return Err(format!("cannot restore previous version: {error}"));
        }
        journal.phase = "installed".into();
        write_journal(storage_root, &journal)?;
        let found = crate::hardware::find_managed_engine(storage_root, &spec.id, executables);
        let Some(found) = found else {
            let _ = recover_component(storage_root, &spec.id, executables);
            return Err("previous component version failed its startup check".to_owned());
        };
        if let Err(error) = finalize_rollback(storage_root, &spec, &journal, &found) {
            let _ = recover_component(storage_root, &spec.id, executables);
            return Err(error);
        }
        if current_backup.exists() {
            let _ = fs::remove_dir_all(&current_backup);
        }
        remove_journal(storage_root, &spec.id);
        on_progress(InstallProgress {
            component: spec.id.clone(),
            phase: "done".into(),
            downloaded: 0,
            total: None,
            message: format!("{} восстановлен", spec.name),
        });
        return Ok(ComponentInstallResult {
            id: spec.id,
            version: previous.version,
            path: target_dir.to_string_lossy().to_string(),
            executable: Some(found.to_string_lossy().to_string()),
            already_installed: false,
            bytes: 0,
        });
    }

    let chosen = match variant_id {
        Some(id) => spec
            .variants
            .iter()
            .find(|item| item.id == id)
            .cloned()
            .ok_or_else(|| format!("unknown variant {id} for {component_id}"))?,
        None => spec.variants[0].clone(),
    };
    let found_before = crate::hardware::find_managed_engine(storage_root, &spec.id, executables);
    let record_result = read_record(storage_root, &spec.id);
    let record_before = record_result.as_ref().ok().and_then(|value| value.as_ref());
    if let Some(found) = &found_before {
        let same_version = record_before.is_some_and(|item| {
            item.version == spec.version && item.variant.as_deref() == Some(chosen.id.as_str())
        });
        let legacy_untracked =
            action == "install" && record_result.is_ok() && record_before.is_none();
        if same_version || legacy_untracked {
            return Ok(ComponentInstallResult {
                id: spec.id.clone(),
                version: record_before
                    .map(|item| item.version.clone())
                    .unwrap_or_else(|| spec.version.clone()),
                path: target_dir.to_string_lossy().to_string(),
                executable: Some(found.to_string_lossy().to_string()),
                already_installed: true,
                bytes: 0,
            });
        }
    }

    fs::create_dir_all(&install_root)
        .map_err(|error| format!("cannot create engines dir: {error}"))?;
    let downloads = storage_root.join("downloads");
    fs::create_dir_all(&downloads)
        .map_err(|error| format!("cannot create downloads dir: {error}"))?;
    let file_name = chosen
        .url
        .rsplit('/')
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or("component.bin")
        .to_owned();
    let archive = downloads.join(&file_name);
    let mut progress = |phase: &str, downloaded: u64, total: Option<u64>, message: &str| {
        on_progress(InstallProgress {
            component: spec.id.clone(),
            phase: phase.to_owned(),
            downloaded,
            total,
            message: message.to_owned(),
        });
    };
    let partial = fs::metadata(&archive)
        .map(|value| value.len())
        .unwrap_or(0)
        .min(chosen.size_bytes);
    let remaining_download = chosen.size_bytes.saturating_sub(partial);
    let extraction_headroom = chosen.size_bytes.saturating_mul(2);
    ensure_free_space(
        &downloads,
        remaining_download
            .saturating_add(extraction_headroom)
            .saturating_add(512 * 1024 * 1024),
        &format!("установки {}", spec.name),
    )?;
    let download_message = if partial > 0 {
        format!("Продолжение загрузки {}", spec.name)
    } else {
        format!("Скачивание {}", spec.name)
    };
    progress(
        "download",
        partial,
        Some(chosen.size_bytes),
        &download_message,
    );
    let mut last_reported = partial;
    let size_hint = Some(chosen.size_bytes);
    let bytes = download_file_with_retries(
        &chosen.url,
        &archive,
        Some(chosen.size_bytes),
        |downloaded, total| {
            let finished = Some(downloaded) == total;
            if finished || downloaded.saturating_sub(last_reported) >= 2 * 1024 * 1024 {
                last_reported = downloaded;
                progress(
                    "download",
                    downloaded,
                    total.or(size_hint),
                    "Скачивание архива",
                );
            }
        },
    )?;
    progress("verify", bytes, size_hint, "Проверка SHA-256");
    let actual = match sha256_file(&archive) {
        Ok(actual) => actual,
        Err(error) => {
            remove_download_files(&archive);
            return Err(error);
        }
    };
    if !actual.eq_ignore_ascii_case(&chosen.sha256) {
        remove_download_files(&archive);
        return Err(format!(
            "SHA-256 не совпал: ожидалось {}, получено {}. Файл удалён.",
            chosen.sha256, actual
        ));
    }
    let staging_name = format!(
        ".staging-{}-{}-{}",
        spec.id,
        std::process::id(),
        now_unix_ms()
    );
    let staging = install_root.join(&staging_name);
    fs::create_dir_all(&staging).map_err(|error| format!("cannot create staging dir: {error}"))?;
    progress("extract", bytes, size_hint, "Распаковка архива");
    let lower = file_name.to_ascii_lowercase();
    let extracted = if lower.ends_with(".zip") {
        extract_zip(&archive, &staging)
    } else if lower.ends_with(".7z") {
        extract_7z(&archive, &staging)
    } else {
        Err("unsupported archive format".to_owned())
    };
    if let Err(error) = extracted {
        let _ = fs::remove_dir_all(&staging);
        return Err(error);
    }

    let activation_action = if found_before.is_some() {
        if action == "repair" {
            "repair"
        } else {
            "update"
        }
    } else {
        "install"
    };
    let executable = activate_prepared_component(
        storage_root,
        &spec,
        &spec.version,
        &chosen.id,
        &chosen.sha256,
        &staging_name,
        activation_action,
    )?;
    remove_download_files(&archive);
    progress(
        "done",
        bytes,
        size_hint,
        &format!("{} установлен", spec.name),
    );
    Ok(ComponentInstallResult {
        id: spec.id.clone(),
        version: spec.version.clone(),
        path: target_dir.to_string_lossy().to_string(),
        executable: Some(executable.to_string_lossy().to_string()),
        already_installed: false,
        bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_install(
        storage_root: &Path,
        version: &str,
        executable_contents: &[u8],
    ) -> StoredComponentRecord {
        let target = storage_root.join("engines").join("ffmpeg").join("bin");
        fs::create_dir_all(&target).expect("create fake install");
        fs::write(target.join("ffmpeg.exe"), executable_contents).expect("write executable");
        let record = StoredComponentRecord {
            id: "ffmpeg".into(),
            version: version.into(),
            variant: Some("default".into()),
            sha256: "0".repeat(64),
            executable: Some("bin/ffmpeg.exe".into()),
            installed_at_unix_ms: 1,
            previous: None,
        };
        write_json_atomic(&component_record_path(storage_root, "ffmpeg"), &record)
            .expect("write record");
        record
    }

    #[test]
    fn catalog_entries_have_valid_sha256_and_https_urls() {
        let specs = components();
        assert_eq!(specs.len(), 4);
        for spec in &specs {
            assert!(!spec.variants.is_empty(), "{} has no variants", spec.id);
            for variant in &spec.variants {
                assert_eq!(variant.sha256.len(), 64, "{} {}", spec.id, variant.id);
                assert!(variant.sha256.chars().all(|c| c.is_ascii_hexdigit()));
                assert!(variant.url.starts_with("https://"));
                assert!(variant.size_bytes > 1_000_000);
            }
        }
        let comfy = specs.iter().find(|item| item.id == "comfyui").unwrap();
        let ids: Vec<&str> = comfy.variants.iter().map(|item| item.id.as_str()).collect();
        assert!(ids.contains(&"nvidia") && ids.contains(&"amd") && ids.contains(&"intel"));
    }

    #[test]
    fn component_state_tracks_record_and_reports_missing_executable() {
        let directory = tempfile::tempdir().expect("tempdir");
        fake_install(directory.path(), "9.0.2", b"fake");
        let state = component_states(directory.path())
            .into_iter()
            .find(|item| item.id == "ffmpeg")
            .expect("ffmpeg state");
        assert!(state.installed);
        assert_eq!(state.integrity, "ok");
        assert_eq!(state.version.as_deref(), Some("9.0.2"));
        assert!(!state.update_available);

        fs::remove_file(
            directory
                .path()
                .join("engines")
                .join("ffmpeg")
                .join("bin")
                .join("ffmpeg.exe"),
        )
        .expect("remove executable");
        let damaged = component_states(directory.path())
            .into_iter()
            .find(|item| item.id == "ffmpeg")
            .expect("damaged ffmpeg state");
        assert!(!damaged.installed);
        assert!(damaged.present);
        assert_eq!(damaged.integrity, "damaged");
        assert!(damaged.repair_available);
    }

    #[test]
    fn interrupted_activation_restores_previous_installation() {
        let directory = tempfile::tempdir().expect("tempdir");
        let record = fake_install(directory.path(), "9.0.2", b"working");
        let target = directory.path().join("engines").join("ffmpeg");
        let rollback = component_rollback_path(directory.path(), "ffmpeg");
        fs::create_dir_all(rollback.parent().expect("rollback parent")).expect("rollback parent");
        fs::rename(&target, &rollback).expect("move old version");
        let staging_name = ".staging-ffmpeg-test";
        let staging = directory.path().join("engines").join(staging_name);
        fs::create_dir_all(staging.join("broken")).expect("create incomplete staging");
        write_journal(
            directory.path(),
            &ComponentJournal {
                id: "ffmpeg".into(),
                action: "update".into(),
                phase: "old_removed".into(),
                staging: Some(staging_name.into()),
                version: Some("9.0.3".into()),
                variant: Some("default".into()),
                sha256: Some("1".repeat(64)),
                previous: Some(record.summary()),
            },
        )
        .expect("write interrupted journal");

        recover_component(directory.path(), "ffmpeg", component_executables("ffmpeg"))
            .expect("recover interrupted activation");
        assert_eq!(
            fs::read(target.join("bin").join("ffmpeg.exe")).expect("old executable restored"),
            b"working"
        );
        assert!(!staging.exists());
        assert!(!component_journal_path(directory.path(), "ffmpeg").is_file());
        let state = component_states(directory.path())
            .into_iter()
            .find(|item| item.id == "ffmpeg")
            .expect("ffmpeg state");
        assert!(state.installed);
        assert_eq!(state.version.as_deref(), Some("9.0.2"));
    }

    #[test]
    fn installed_journal_finishes_update_and_keeps_rollback() {
        let directory = tempfile::tempdir().expect("tempdir");
        let old_record = fake_install(directory.path(), "9.0.2", b"old");
        let target = directory.path().join("engines").join("ffmpeg");
        let rollback = component_rollback_path(directory.path(), "ffmpeg");
        fs::create_dir_all(rollback.parent().expect("rollback parent")).expect("rollback parent");
        fs::rename(&target, &rollback).expect("move old version");
        fs::create_dir_all(target.join("bin")).expect("create new install");
        fs::write(target.join("bin").join("ffmpeg.exe"), b"new").expect("write new executable");
        write_journal(
            directory.path(),
            &ComponentJournal {
                id: "ffmpeg".into(),
                action: "update".into(),
                phase: "installed".into(),
                staging: Some(".staging-ffmpeg-test".into()),
                version: Some("9.0.3".into()),
                variant: Some("default".into()),
                sha256: Some("2".repeat(64)),
                previous: Some(old_record.summary()),
            },
        )
        .expect("write installed journal");

        recover_component(directory.path(), "ffmpeg", component_executables("ffmpeg"))
            .expect("finalize installed update");
        let state = component_states(directory.path())
            .into_iter()
            .find(|item| item.id == "ffmpeg")
            .expect("ffmpeg state");
        assert_eq!(state.version.as_deref(), Some("9.0.3"));
        assert!(state.rollback_available);
        assert_eq!(state.previous_version.as_deref(), Some("9.0.2"));
        assert!(rollback.is_dir());

        let result = manage_component(directory.path(), "ffmpeg", None, "rollback", |_| {})
            .expect("rollback update");
        assert_eq!(result.version, "9.0.2");
        assert_eq!(
            fs::read(target.join("bin").join("ffmpeg.exe")).expect("rolled back executable"),
            b"old"
        );
        let restored = component_states(directory.path())
            .into_iter()
            .find(|item| item.id == "ffmpeg")
            .expect("restored state");
        assert_eq!(restored.version.as_deref(), Some("9.0.2"));
        assert!(!restored.rollback_available);
    }

    #[test]
    fn rollback_cleanup_requires_a_healthy_current_installation() {
        let directory = tempfile::tempdir().expect("tempdir");
        let mut record = fake_install(directory.path(), "9.0.3", b"healthy");
        record.previous = Some(ComponentRecordSummary {
            version: "9.0.2".into(),
            variant: Some("default".into()),
            sha256: "1".repeat(64),
        });
        write_json_atomic(&component_record_path(directory.path(), "ffmpeg"), &record).unwrap();
        let rollback = component_rollback_path(directory.path(), "ffmpeg");
        fs::create_dir_all(rollback.join("bin")).unwrap();
        fs::write(rollback.join("bin/ffmpeg.exe"), b"old").unwrap();

        fs::remove_file(directory.path().join("engines/ffmpeg/bin/ffmpeg.exe")).unwrap();
        let damaged = prune_component_rollbacks(directory.path(), 0);
        assert!(damaged.removed.is_empty());
        assert!(rollback.is_dir());
    }

    #[test]
    fn expired_rollback_is_removed_and_record_is_cleared() {
        let directory = tempfile::tempdir().expect("tempdir");
        let mut record = fake_install(directory.path(), "9.0.3", b"healthy");
        record.previous = Some(ComponentRecordSummary {
            version: "9.0.2".into(),
            variant: None,
            sha256: "1".repeat(64),
        });
        write_json_atomic(&component_record_path(directory.path(), "ffmpeg"), &record).unwrap();
        let rollback = component_rollback_path(directory.path(), "ffmpeg");
        fs::create_dir_all(rollback.join("bin")).unwrap();
        fs::write(rollback.join("bin/ffmpeg.exe"), b"old-version").unwrap();

        let report = prune_component_rollbacks(directory.path(), 1);
        assert_eq!(report.removed, vec!["ffmpeg"]);
        assert!(!rollback.exists());
        let state = component_states(directory.path())
            .into_iter()
            .find(|item| item.id == "ffmpeg")
            .unwrap();
        assert!(!state.rollback_available);
        assert!(state.installed);
    }

    #[test]
    #[ignore = "requires network: downloads FFmpeg ~110 MB"]
    fn real_ffmpeg_install_smoke() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut phases = Vec::new();
        let result = install_component(dir.path(), "ffmpeg", None, |progress| {
            if phases.last() != Some(&progress.phase) {
                eprintln!(
                    "[ffmpeg] {} {} {}/{:?}",
                    progress.phase, progress.message, progress.downloaded, progress.total
                );
                phases.push(progress.phase.clone());
            }
        })
        .expect("install ffmpeg");
        assert!(!result.already_installed);
        assert_eq!(phases.first().map(String::as_str), Some("download"));
        assert!(phases.iter().any(|phase| phase == "verify"), "{phases:?}");
        assert!(phases.iter().any(|phase| phase == "extract"), "{phases:?}");
        assert_eq!(phases.last().map(String::as_str), Some("done"));
        assert!(
            !result.executable.is_none(),
            "ffmpeg.exe must be found after extraction"
        );
        let executable = result.executable.expect("executable");
        assert!(Path::new(&executable).is_file());
        assert!(
            crate::hardware::find_managed_engine(dir.path(), "ffmpeg", &["ffmpeg.exe"]).is_some()
        );
        let again = install_component(dir.path(), "ffmpeg", None, |_| {}).expect("second call");
        assert!(again.already_installed);

        let version = Command::new(&executable)
            .arg("-version")
            .output()
            .expect("run ffmpeg -version");
        assert!(version.status.success(), "{version:?}");
        assert!(
            String::from_utf8_lossy(&version.stdout).contains("ffmpeg version"),
            "{}",
            String::from_utf8_lossy(&version.stdout)
        );

        let wav = dir.path().join("tone.wav");
        let flac = dir.path().join("tone.flac");
        let create = Command::new(&executable)
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=0.5",
                "-c:a",
                "pcm_s16le",
            ])
            .arg(&wav)
            .output()
            .expect("generate test audio");
        assert!(
            create.status.success(),
            "{}",
            String::from_utf8_lossy(&create.stderr)
        );
        assert!(fs::metadata(&wav).expect("wav metadata").len() > 8_000);

        let convert = Command::new(&executable)
            .args(["-hide_banner", "-loglevel", "error", "-y", "-i"])
            .arg(&wav)
            .args(["-c:a", "flac"])
            .arg(&flac)
            .output()
            .expect("convert wav to flac");
        assert!(
            convert.status.success(),
            "{}",
            String::from_utf8_lossy(&convert.stderr)
        );
        let flac_bytes = fs::read(&flac).expect("read flac");
        assert!(flac_bytes.len() > 1_000, "flac output is too small");
        assert_eq!(&flac_bytes[..4], b"fLaC");
        eprintln!(
            "[ffmpeg] converted {} bytes wav -> {} bytes flac",
            fs::metadata(&wav).unwrap().len(),
            flac_bytes.len()
        );
    }

    fn find_named_file(root: &Path, name: &str) -> Option<PathBuf> {
        let mut pending = vec![root.to_path_buf()];
        while let Some(directory) = pending.pop() {
            let Ok(entries) = fs::read_dir(&directory) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    pending.push(path);
                } else if path
                    .file_name()
                    .is_some_and(|value| value.eq_ignore_ascii_case(name))
                {
                    return Some(path);
                }
            }
        }
        None
    }

    #[test]
    #[ignore = "requires network and NVIDIA GPU: downloads ComfyUI ~2 GB and starts the server"]
    fn real_comfyui_install_and_start_smoke() {
        use crate::comfy::ComfyService;
        use crate::engine_supervisor::{EngineLifecycle, EngineSupervisor};
        use std::sync::Arc;
        use std::time::{Duration, Instant};

        // Постоянный каталог позволяет продолжить прерванную загрузку после
        // повторного запуска теста. Переопределяется через UAW_REAL_COMFYUI_ROOT.
        let dir = std::env::var_os("UAW_REAL_COMFYUI_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join("uaw-real-comfyui-stage4"));
        fs::create_dir_all(&dir).expect("create ComfyUI smoke directory");
        let mut last_reported = 0_u64;
        let mut phases = Vec::new();
        let result = install_component(&dir, "comfyui", Some("nvidia"), |progress| {
            if phases.last() != Some(&progress.phase) {
                eprintln!(
                    "[comfyui] {} {} {}/{:?}",
                    progress.phase, progress.message, progress.downloaded, progress.total
                );
                phases.push(progress.phase.clone());
            } else if progress.phase == "download"
                && progress.downloaded.saturating_sub(last_reported) >= 200 * 1024 * 1024
            {
                eprintln!(
                    "[comfyui] download {}/{:?}",
                    progress.downloaded, progress.total
                );
                last_reported = progress.downloaded;
            }
        })
        .expect("install comfyui");
        eprintln!("[comfyui] already_installed={}", result.already_installed);
        let executable = result.executable.expect("python executable");
        assert!(Path::new(&executable).is_file(), "{executable}");
        let version = Command::new(&executable)
            .arg("--version")
            .output()
            .expect("run embedded python");
        assert!(version.status.success(), "{version:?}");
        let version_text = format!(
            "{}{}",
            String::from_utf8_lossy(&version.stdout),
            String::from_utf8_lossy(&version.stderr)
        );
        assert!(version_text.contains("Python 3."), "{version_text}");
        eprintln!("[comfyui] embedded {}", version_text.trim());
        let main_script = find_named_file(&dir.join("engines").join("comfyui"), "main.py")
            .expect("ComfyUI/main.py after extraction");
        assert!(main_script.is_file(), "{}", main_script.display());

        let comfy =
            Arc::new(ComfyService::with_storage(None, &dir).expect("Comfy service for storage"));
        let supervisor =
            Arc::new(EngineSupervisor::open(&dir, Arc::clone(&comfy)).expect("engine supervisor"));
        let started = supervisor.start_comfyui().expect("start managed ComfyUI");
        eprintln!("[comfyui] started {:?}", started.lifecycle);
        let deadline = Instant::now() + Duration::from_secs(200);
        let mut status = started;
        loop {
            if status.lifecycle == EngineLifecycle::Running {
                break;
            }
            if status.lifecycle == EngineLifecycle::Error || Instant::now() >= deadline {
                for line in &status.log_tail {
                    eprintln!("[comfyui-log] {line}");
                }
                let _ = supervisor.stop_comfyui();
                panic!("ComfyUI did not become ready: {status:?}");
            }
            std::thread::sleep(Duration::from_secs(2));
            status = supervisor.refresh_comfy_status();
        }
        eprintln!(
            "[comfyui] running at {:?} pid {:?}",
            status.endpoint, status.pid
        );
        let probe = supervisor.check_comfyui().expect("check managed ComfyUI");
        assert_eq!(probe.lifecycle, EngineLifecycle::Running);
        let stats = comfy.system_stats().expect("ComfyUI system_stats");
        assert!(stats.is_object(), "{stats}");
        eprintln!(
            "[comfyui] system_stats keys: {:?}",
            stats
                .as_object()
                .map(|value| value.keys().cloned().collect::<Vec<_>>())
        );
        let stopped = supervisor.stop_comfyui().expect("stop managed ComfyUI");
        assert_eq!(stopped.lifecycle, EngineLifecycle::Stopped);
    }
}
