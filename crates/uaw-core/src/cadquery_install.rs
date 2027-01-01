//! Установка среды CadQuery/trimesh из интерфейса UAW.
//!
//! Среда создаётся в `<корень данных>/engines/cadquery/venv` и использует
//! встроенный Python 3.13 установщика UAW. Скачивается только закреплённый
//! wheel pip; сами пакеты ставит `pip install --only-binary=:all:` с
//! закреплёнными верхними версиями CadQuery 2.8.0 и trimesh 5.2.6.

use crate::cad::{CADQUERY_VERSION, TRIMESH_VERSION};
use crate::installer::{
    download_file_with_retries_cancellable, ensure_free_space, remove_download_files,
};
use crate::runtime_install::{
    cancelled_message, check_cancel, is_cancelled, now_unix_ms, run_command_cancellable,
    sha256_file_cancellable, write_json_atomic, CommandOutcome, RuntimeInstallProgress,
    RuntimeSetupPart, RuntimeSetupResult, RuntimeSetupStatus,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

pub const CADQUERY_KIND: &str = "cadquery";
pub const CADQUERY_RUNTIME_RELATIVE: &str = "engines/cadquery/venv";
pub const CADQUERY_MIN_FREE_BYTES: u64 = 3 * 1024 * 1024 * 1024;
pub const CADQUERY_LICENSE: &str = "Apache-2.0 · MIT";

pub const PIP_VERSION: &str = "26.3.1";
pub const PIP_WHEEL_FILE: &str = "pip-26.3.1-py3-none-any.whl";
pub const PIP_WHEEL_URL: &str = "https://files.pythonhosted.org/packages/81/58/267b69da183283de67d6f1567dca30b7725f556a5a96451a096e426097e4/pip-26.3.1-py3-none-any.whl";
pub const PIP_WHEEL_SIZE: u64 = 1_951_159;
pub const PIP_WHEEL_SHA256: &str =
    "5a08f47025d7d2502ca1434017098ba9ad26ab253cbfde8065aa4accc0d22afb";

const PIP_INSTALL_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const PROBE_TIMEOUT: Duration = Duration::from_secs(120);

const VERSION_PROBE: &str = r#"import importlib.metadata as metadata
import json
import sys

def version(name):
    try:
        return metadata.version(name)
    except Exception:
        return None

print(json.dumps({
    "cadquery": version("cadquery"),
    "cadquery_ocp": version("cadquery-ocp"),
    "trimesh": version("trimesh"),
    "numpy": version("numpy"),
    "python": ".".join(str(part) for part in sys.version_info[:3]),
}))
"#;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CadqueryMarker {
    schema: u32,
    cadquery: String,
    trimesh: String,
    #[serde(default)]
    cadquery_ocp: Option<String>,
    #[serde(default)]
    numpy: Option<String>,
    #[serde(default)]
    python: Option<String>,
    installed_at_unix_ms: u64,
}

#[derive(Debug, Clone)]
struct CadqueryVersions {
    cadquery: String,
    trimesh: String,
    cadquery_ocp: Option<String>,
    numpy: Option<String>,
    python: Option<String>,
}

pub fn runtime_dir(storage_root: &Path) -> PathBuf {
    storage_root.join(CADQUERY_RUNTIME_RELATIVE)
}

pub fn runtime_python(storage_root: &Path) -> PathBuf {
    runtime_dir(storage_root).join("Scripts").join("python.exe")
}

fn marker_path(storage_root: &Path) -> PathBuf {
    storage_root.join("component-state").join("cadquery.json")
}

pub fn status(storage_root: &Path) -> RuntimeSetupStatus {
    let directory = runtime_dir(storage_root);
    let python = runtime_python(storage_root);
    let required = format!("CadQuery {CADQUERY_VERSION} · trimesh {TRIMESH_VERSION}");
    let base = RuntimeSetupStatus {
        kind: CADQUERY_KIND.to_owned(),
        state: "not_installed".to_owned(),
        installed: false,
        integrity: "not_installed".to_owned(),
        removable: directory.exists(),
        detail: String::new(),
        license: CADQUERY_LICENSE.to_owned(),
        version: required.clone(),
        path: Some(directory.to_string_lossy().to_string()),
        total_files: 1,
        ready_files: 0,
        download_total_bytes: 0,
        download_remaining_bytes: 0,
        min_free_bytes: CADQUERY_MIN_FREE_BYTES,
        min_ram_bytes: 0,
        min_vram_bytes: 0,
        parts: Vec::new(),
    };
    if !python.is_file() {
        let present = directory.exists();
        return RuntimeSetupStatus {
            state: if present {
                "damaged".to_owned()
            } else {
                "not_installed".to_owned()
            },
            integrity: if present {
                "damaged".to_owned()
            } else {
                "not_installed".to_owned()
            },
            detail: if present {
                "Среда CadQuery повреждена: не найден venv/Scripts/python.exe. Нажмите «Восстановить»."
                    .to_owned()
            } else {
                "Среда CadQuery не установлена. Нажмите «Установить»: UAW создаст окружение и поставит CadQuery 2.8.0 и trimesh 5.2.6."
                    .to_owned()
            },
            parts: vec![RuntimeSetupPart {
                id: "cadquery-runtime".to_owned(),
                label: required,
                installed: false,
                integrity: if present {
                    "damaged".to_owned()
                } else {
                    "not_installed".to_owned()
                },
                bytes: 0,
            }],
            ..base
        };
    }
    let marker = read_marker(storage_root);
    let marker_ok = marker.as_ref().is_some_and(|marker| {
        marker.schema == 1
            && marker.cadquery == CADQUERY_VERSION
            && marker.trimesh == TRIMESH_VERSION
    });
    if marker_ok {
        return ready_status(base, marker);
    }
    match probe_versions(&python, &AtomicBool::new(false)) {
        Ok(versions) if versions.cadquery == CADQUERY_VERSION && versions.trimesh == TRIMESH_VERSION => {
            let marker = marker_from_versions(&versions);
            let _ = write_json_atomic(&marker_path(storage_root), &marker);
            ready_status(base, Some(marker))
        }
        Ok(versions) => RuntimeSetupStatus {
            state: "damaged".to_owned(),
            integrity: "damaged".to_owned(),
            detail: format!(
                "Найдены другие версии: CadQuery {}, trimesh {}. Нужны CadQuery {CADQUERY_VERSION} и trimesh {TRIMESH_VERSION}. Нажмите «Восстановить».",
                versions.cadquery, versions.trimesh
            ),
            parts: vec![RuntimeSetupPart {
                id: "cadquery-runtime".to_owned(),
                label: required,
                installed: false,
                integrity: "damaged".to_owned(),
                bytes: 0,
            }],
            ..base
        },
        Err(error) => RuntimeSetupStatus {
            state: "damaged".to_owned(),
            integrity: "damaged".to_owned(),
            detail: format!(
                "Среда CadQuery найдена, но проверка версий не удалась: {error}. Нажмите «Восстановить»."
            ),
            parts: vec![RuntimeSetupPart {
                id: "cadquery-runtime".to_owned(),
                label: required,
                installed: false,
                integrity: "damaged".to_owned(),
                bytes: 0,
            }],
            ..base
        },
    }
}

fn ready_status(base: RuntimeSetupStatus, marker: Option<CadqueryMarker>) -> RuntimeSetupStatus {
    let actual = marker
        .as_ref()
        .map(|marker| {
            format!(
                "CadQuery {} · OCP {} · trimesh {} · NumPy {}",
                marker.cadquery,
                marker.cadquery_ocp.as_deref().unwrap_or("?"),
                marker.trimesh,
                marker.numpy.as_deref().unwrap_or("?"),
            )
        })
        .unwrap_or_else(|| base.version.clone());
    RuntimeSetupStatus {
        state: "ready".to_owned(),
        installed: true,
        integrity: "ok".to_owned(),
        detail: format!("{actual}. Среда CadQuery готова к построению деталей."),
        ready_files: 1,
        parts: vec![RuntimeSetupPart {
            id: "cadquery-runtime".to_owned(),
            label: base.version.clone(),
            installed: true,
            integrity: "ok".to_owned(),
            bytes: 0,
        }],
        ..base
    }
}

fn read_marker(storage_root: &Path) -> Option<CadqueryMarker> {
    let bytes = fs::read(marker_path(storage_root)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn marker_from_versions(versions: &CadqueryVersions) -> CadqueryMarker {
    CadqueryMarker {
        schema: 1,
        cadquery: versions.cadquery.clone(),
        trimesh: versions.trimesh.clone(),
        cadquery_ocp: versions.cadquery_ocp.clone(),
        numpy: versions.numpy.clone(),
        python: versions.python.clone(),
        installed_at_unix_ms: now_unix_ms(),
    }
}

fn probe_versions(python: &Path, cancel: &AtomicBool) -> Result<CadqueryVersions, String> {
    let args = vec![
        "-I".to_owned(),
        "-B".to_owned(),
        "-c".to_owned(),
        VERSION_PROBE.to_owned(),
    ];
    let outcome = run_command_cancellable(
        python,
        &args,
        &BTreeMap::new(),
        python.parent(),
        cancel,
        PROBE_TIMEOUT,
    )?;
    if outcome.cancelled {
        return Err(cancelled_message());
    }
    if outcome.timed_out {
        return Err("Python не ответил за 120 секунд".to_owned());
    }
    if !outcome.success {
        return Err(tail_text(&outcome.stderr, 500));
    }
    parse_versions(&outcome.stdout)
}

fn parse_versions(stdout: &str) -> Result<CadqueryVersions, String> {
    let line = stdout
        .lines()
        .rev()
        .find(|line| line.trim_start().starts_with('{'))
        .ok_or_else(|| "нет JSON с версиями".to_owned())?;
    let value: serde_json::Value =
        serde_json::from_str(line.trim()).map_err(|error| error.to_string())?;
    let cadquery = value
        .get("cadquery")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| "cadquery не установлен".to_owned())?
        .to_owned();
    let trimesh = value
        .get("trimesh")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| "trimesh не установлен".to_owned())?
        .to_owned();
    Ok(CadqueryVersions {
        cadquery,
        trimesh,
        cadquery_ocp: value
            .get("cadquery_ocp")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned),
        numpy: value
            .get("numpy")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned),
        python: value
            .get("python")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned),
    })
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

pub fn install<F>(
    storage_root: &Path,
    cancel: &AtomicBool,
    mut on_progress: F,
) -> Result<RuntimeSetupResult, String>
where
    F: FnMut(RuntimeInstallProgress),
{
    let mut progress = |phase: &str, downloaded: u64, total: Option<u64>, message: &str| {
        on_progress(RuntimeInstallProgress {
            kind: CADQUERY_KIND.to_owned(),
            phase: phase.to_owned(),
            downloaded,
            total,
            message: message.to_owned(),
        });
    };
    let current = status(storage_root);
    if current.installed && current.integrity == "ok" {
        return Ok(RuntimeSetupResult {
            kind: CADQUERY_KIND.to_owned(),
            installed: true,
            already_installed: true,
            path: current.path.unwrap_or_default(),
            bytes_downloaded: 0,
        });
    }
    check_cancel(cancel)?;
    ensure_free_space(
        storage_root,
        CADQUERY_MIN_FREE_BYTES,
        "установки среды CadQuery",
    )?;
    let base_python = find_base_python_dir()?;
    let cad_root = storage_root.join("engines").join("cadquery");
    fs::create_dir_all(&cad_root)
        .map_err(|error| format!("cannot create CadQuery directory: {error}"))?;
    cleanup_leftovers(&cad_root);
    let staging = cad_root.join(format!(
        ".staging-cadquery-{}-{}",
        std::process::id(),
        now_unix_ms()
    ));
    let result = install_into(storage_root, &base_python, &staging, cancel, &mut progress);
    if result.is_err() {
        let _ = fs::remove_dir_all(&staging);
    }
    result
}

fn install_into<F>(
    storage_root: &Path,
    base_python: &Path,
    staging: &Path,
    cancel: &AtomicBool,
    progress: &mut F,
) -> Result<RuntimeSetupResult, String>
where
    F: FnMut(&str, u64, Option<u64>, &str),
{
    let scripts = staging.join("Scripts");
    let site_packages = staging.join("Lib").join("site-packages");
    progress(
        "prepare",
        0,
        None,
        "Подготовка окружения Python для CadQuery…",
    );
    copy_runtime(base_python, &scripts)?;
    fs::create_dir_all(&site_packages)
        .map_err(|error| format!("cannot create CadQuery site-packages: {error}"))?;
    let python = scripts.join("python.exe");
    if !python.is_file() {
        return Err("во встроенном Python UAW не найден python.exe".to_owned());
    }
    configure_pth(&scripts)?;
    check_cancel(cancel)?;
    let downloads = storage_root.join("downloads");
    fs::create_dir_all(&downloads)
        .map_err(|error| format!("cannot create downloads directory: {error}"))?;
    let wheel = downloads.join(PIP_WHEEL_FILE);
    progress(
        "download",
        0,
        Some(PIP_WHEEL_SIZE),
        "Скачивание pip для установки пакетов…",
    );
    let downloaded = download_file_with_retries_cancellable(
        PIP_WHEEL_URL,
        &wheel,
        Some(PIP_WHEEL_SIZE),
        cancel,
        |current, total| {
            progress(
                "download",
                current,
                total.or(Some(PIP_WHEEL_SIZE)),
                "Скачивание pip для установки пакетов…",
            );
        },
    )
    .map_err(|error| {
        if is_cancelled(&error) {
            cancelled_message()
        } else {
            format!("не удалось скачать pip: {error}")
        }
    })?;
    if downloaded != PIP_WHEEL_SIZE {
        remove_download_files(&wheel);
        return Err(format!(
            "pip загружен не полностью: {downloaded} из {PIP_WHEEL_SIZE} байт"
        ));
    }
    progress(
        "verify",
        downloaded,
        Some(PIP_WHEEL_SIZE),
        "Проверка SHA-256 pip…",
    );
    let actual = sha256_file_cancellable(&wheel, cancel)?;
    if !actual.eq_ignore_ascii_case(PIP_WHEEL_SHA256) {
        remove_download_files(&wheel);
        return Err(format!(
            "SHA-256 pip не совпал: ожидалось {PIP_WHEEL_SHA256}, получено {actual}"
        ));
    }
    extract_zip_archive(&wheel, &site_packages)?;
    let pip_cache = storage_root.join("downloads").join("pip-cache");
    let pip_temp = storage_root.join("downloads").join("pip-tmp");
    fs::create_dir_all(&pip_cache).map_err(|error| error.to_string())?;
    fs::create_dir_all(&pip_temp).map_err(|error| error.to_string())?;
    let mut env = BTreeMap::new();
    env.insert(
        "PIP_CACHE_DIR".to_owned(),
        pip_cache.to_string_lossy().into_owned(),
    );
    env.insert("TEMP".to_owned(), pip_temp.to_string_lossy().into_owned());
    env.insert("TMP".to_owned(), pip_temp.to_string_lossy().into_owned());
    env.insert("PYTHONNOUSERSITE".to_owned(), "1".to_owned());
    env.insert("PYTHONUTF8".to_owned(), "1".to_owned());
    env.insert("PYTHONIOENCODING".to_owned(), "utf-8".to_owned());
    env.insert("PIP_DISABLE_PIP_VERSION_CHECK".to_owned(), "1".to_owned());
    env.insert("PIP_NO_INPUT".to_owned(), "1".to_owned());
    env.insert("PIP_PROGRESS_BAR".to_owned(), "off".to_owned());
    progress(
        "install",
        0,
        None,
        "Установка пакетов CadQuery 2.8.0 и trimesh 5.2.6…",
    );
    let args = vec![
        "-m".to_owned(),
        "pip".to_owned(),
        "install".to_owned(),
        "--disable-pip-version-check".to_owned(),
        "--no-input".to_owned(),
        "--only-binary=:all:".to_owned(),
        "--no-compile".to_owned(),
        "--no-warn-script-location".to_owned(),
        "--progress-bar".to_owned(),
        "off".to_owned(),
        "--target".to_owned(),
        site_packages.to_string_lossy().into_owned(),
        format!("cadquery=={CADQUERY_VERSION}"),
        format!("trimesh=={TRIMESH_VERSION}"),
    ];
    let outcome = run_command_cancellable(
        &python,
        &args,
        &env,
        Some(&scripts),
        cancel,
        PIP_INSTALL_TIMEOUT,
    )?;
    classify_pip_outcome(&outcome)?;
    check_cancel(cancel)?;
    progress("verify", 0, None, "Проверка установленных версий…");
    let versions = probe_versions(&python, cancel)?;
    if versions.cadquery != CADQUERY_VERSION || versions.trimesh != TRIMESH_VERSION {
        return Err(format!(
            "Проверка после установки не пройдена: нужны CadQuery {CADQUERY_VERSION} и trimesh {TRIMESH_VERSION}, найдены {} и {}.",
            versions.cadquery, versions.trimesh
        ));
    }
    let marker = marker_from_versions(&versions);
    progress("verify", 0, None, "Активация среды CadQuery…");
    activate_environment(storage_root, staging)?;
    write_json_atomic(&marker_path(storage_root), &marker)?;
    remove_download_files(&wheel);
    progress(
        "done",
        PIP_WHEEL_SIZE,
        Some(PIP_WHEEL_SIZE),
        "Среда CadQuery готова",
    );
    Ok(RuntimeSetupResult {
        kind: CADQUERY_KIND.to_owned(),
        installed: true,
        already_installed: false,
        path: runtime_dir(storage_root).to_string_lossy().to_string(),
        bytes_downloaded: PIP_WHEEL_SIZE,
    })
}

fn classify_pip_outcome(outcome: &CommandOutcome) -> Result<(), String> {
    if outcome.cancelled {
        return Err(cancelled_message());
    }
    if outcome.timed_out {
        return Err("Установка пакетов CadQuery превысила лимит времени. Проверьте подключение к интернету и повторите.".to_owned());
    }
    if !outcome.success {
        return Err(format!(
            "pip завершился с кодом {:?}: {}",
            outcome.code,
            tail_text(&outcome.stderr, 700)
        ));
    }
    Ok(())
}

fn activate_environment(storage_root: &Path, staging: &Path) -> Result<(), String> {
    let target = runtime_dir(storage_root);
    let old = target.with_file_name(format!(
        ".old-cadquery-{}-{}",
        std::process::id(),
        now_unix_ms()
    ));
    let moved_old = if target.exists() {
        fs::rename(&target, &old)
            .map_err(|error| format!("cannot preserve old CadQuery runtime: {error}"))?;
        true
    } else {
        false
    };
    if let Err(error) = fs::rename(staging, &target) {
        if moved_old {
            let _ = fs::rename(&old, &target);
        }
        return Err(format!("cannot activate CadQuery runtime: {error}"));
    }
    if moved_old {
        let _ = fs::remove_dir_all(&old);
    }
    Ok(())
}

fn cleanup_leftovers(cad_root: &Path) {
    let Ok(entries) = fs::read_dir(cad_root) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if name.starts_with(".staging-") || name.starts_with(".old-") {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

fn copy_runtime(base_python: &Path, scripts: &Path) -> Result<(), String> {
    fs::create_dir_all(scripts)
        .map_err(|error| format!("cannot create CadQuery Scripts directory: {error}"))?;
    let entries = fs::read_dir(base_python)
        .map_err(|error| format!("cannot read bundled Python directory: {error}"))?;
    for entry in entries {
        let entry = entry.map_err(|error| error.to_string())?;
        let name = entry.file_name();
        if name.to_string_lossy().eq_ignore_ascii_case("Lib") {
            continue;
        }
        let from = entry.path();
        let to = scripts.join(&name);
        let file_type = entry.file_type().map_err(|error| error.to_string())?;
        if file_type.is_dir() {
            copy_tree(&from, &to)?;
        } else if file_type.is_file() {
            fs::copy(&from, &to).map_err(|error| {
                format!(
                    "cannot copy bundled Python file {}: {error}",
                    from.display()
                )
            })?;
        }
    }
    Ok(())
}

fn copy_tree(from: &Path, to: &Path) -> Result<(), String> {
    fs::create_dir_all(to).map_err(|error| error.to_string())?;
    for entry in fs::read_dir(from).map_err(|error| error.to_string())? {
        let entry = entry.map_err(|error| error.to_string())?;
        let target = to.join(entry.file_name());
        let ty = entry.file_type().map_err(|error| error.to_string())?;
        if ty.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else if ty.is_file() {
            fs::copy(entry.path(), &target).map_err(|error| error.to_string())?;
        }
    }
    Ok(())
}

fn configure_pth(scripts: &Path) -> Result<(), String> {
    let entries = fs::read_dir(scripts).map_err(|error| error.to_string())?;
    let pth = entries
        .flatten()
        .map(|entry| entry.path())
        .find(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.ends_with("._pth"))
        })
        .ok_or_else(|| "во встроенном Python не найден файл ._pth".to_owned())?;
    let content = fs::read_to_string(&pth).unwrap_or_default();
    let mut lines: Vec<String> = content
        .lines()
        .map(str::trim)
        .filter(|line| {
            !line.is_empty()
                && !line.eq_ignore_ascii_case("import site")
                && !line.to_ascii_lowercase().contains("site-packages")
                && !line.to_ascii_lowercase().contains("orchestrator")
        })
        .map(str::to_owned)
        .collect();
    if !lines
        .iter()
        .any(|line| line.to_ascii_lowercase().ends_with(".zip"))
    {
        return Err("в файле ._pth отсутствует архив стандартной библиотеки".to_owned());
    }
    lines.push("..\\Lib\\site-packages".to_owned());
    lines.push("import site".to_owned());
    fs::write(&pth, lines.join("\r\n") + "\r\n")
        .map_err(|error| format!("cannot configure CadQuery Python path: {error}"))
}

fn find_base_python_dir() -> Result<PathBuf, String> {
    if let Some(candidate) = std::env::var_os("UAW_PYTHON_EXECUTABLE").map(PathBuf::from) {
        if candidate.is_file() {
            if let Some(parent) = candidate.parent() {
                if is_embedded_python(parent) {
                    return Ok(parent.to_path_buf());
                }
            }
        }
    }
    if let Ok(executable) = std::env::current_exe() {
        for ancestor in executable.ancestors().skip(1).take(5) {
            for relative in [
                "python",
                "runtime-bundle/python",
                "target/runtime-bundle/python",
            ] {
                let candidate = ancestor.join(relative);
                if is_embedded_python(&candidate) {
                    return Ok(candidate);
                }
            }
        }
    }
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    if let Some(workspace) = manifest.parent().and_then(Path::parent) {
        for relative in [
            "target/runtime-bundle/python",
            "target/debug/runtime-bundle/python",
        ] {
            let candidate = workspace.join(relative);
            if is_embedded_python(&candidate) {
                return Ok(candidate);
            }
        }
    }
    Err("Встроенный Python 3.13 UAW не найден. Перезапустите UAW или переустановите приложение, затем повторите установку CadQuery.".to_owned())
}

fn is_embedded_python(directory: &Path) -> bool {
    if !directory.join("python.exe").is_file() {
        return false;
    }
    let has_pth = fs::read_dir(directory).ok().is_some_and(|entries| {
        entries.flatten().any(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .to_ascii_lowercase()
                .ends_with("._pth")
        })
    });
    let has_zip = fs::read_dir(directory).ok().is_some_and(|entries| {
        entries.flatten().any(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .to_ascii_lowercase()
                .ends_with(".zip")
        })
    });
    has_pth && has_zip
}

fn extract_zip_archive(archive_path: &Path, destination: &Path) -> Result<(), String> {
    let file =
        File::open(archive_path).map_err(|error| format!("cannot open pip wheel: {error}"))?;
    let mut archive =
        zip::ZipArchive::new(file).map_err(|error| format!("invalid pip wheel: {error}"))?;
    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .map_err(|error| format!("pip wheel entry error: {error}"))?;
        let Some(relative) = entry.enclosed_name() else {
            return Err("pip wheel contains an unsafe path".to_owned());
        };
        let out_path = destination.join(&relative);
        if entry.is_dir() {
            fs::create_dir_all(&out_path).map_err(|error| error.to_string())?;
        } else {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent).map_err(|error| error.to_string())?;
            }
            let mut out = File::create(&out_path).map_err(|error| error.to_string())?;
            let mut buffer = Vec::new();
            entry
                .read_to_end(&mut buffer)
                .map_err(|error| error.to_string())?;
            std::io::Write::write_all(&mut out, &buffer).map_err(|error| error.to_string())?;
        }
    }
    Ok(())
}

pub fn remove(storage_root: &Path) -> Result<RuntimeSetupStatus, String> {
    let directory = runtime_dir(storage_root);
    if directory.exists() {
        fs::remove_dir_all(&directory).map_err(|error| {
            format!("cannot remove CadQuery runtime: {error}. Закройте задания 3D/CAD и повторите.")
        })?;
    }
    let marker = marker_path(storage_root);
    if marker.exists() {
        let _ = fs::remove_file(marker);
    }
    let cad_root = storage_root.join("engines").join("cadquery");
    cleanup_leftovers(&cad_root);
    if cad_root.is_dir()
        && fs::read_dir(&cad_root).is_ok_and(|mut entries| entries.next().is_none())
    {
        let _ = fs::remove_dir(&cad_root);
    }
    Ok(status(storage_root))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(name: &str) -> PathBuf {
        let directory = std::env::temp_dir().join(format!(
            "uaw-cadquery-{name}-{}-{}",
            std::process::id(),
            now_unix_ms()
        ));
        fs::create_dir_all(&directory).expect("temp root");
        directory
    }

    #[test]
    fn status_is_not_installed_on_empty_root() {
        let root = temp_root("empty");
        let state = status(&root);
        assert_eq!(state.kind, CADQUERY_KIND);
        assert_eq!(state.state, "not_installed");
        assert!(!state.installed);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn pth_configuration_points_to_local_site_packages() {
        let root = temp_root("pth");
        let scripts = root.join("Scripts");
        fs::create_dir_all(&scripts).expect("scripts");
        fs::write(
            scripts.join("python313._pth"),
            "python313.zip\r\n.\r\n..\\orchestrator\r\nLib\\site-packages\r\nimport site\r\n",
        )
        .expect("pth");
        configure_pth(&scripts).expect("configure");
        let content = fs::read_to_string(scripts.join("python313._pth")).expect("read");
        assert!(content.contains("python313.zip"));
        assert!(content.contains("..\\Lib\\site-packages"));
        assert!(content.contains("import site"));
        assert!(!content.contains("orchestrator"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn version_output_parses_json_line() {
        let parsed = parse_versions(
            "warning\n{\"cadquery\":\"2.8.0\",\"trimesh\":\"5.2.6\",\"cadquery_ocp\":\"7.9.3.1.1\"}\n",
        )
        .expect("parse");
        assert_eq!(parsed.cadquery, "2.8.0");
        assert_eq!(parsed.trimesh, "5.2.6");
        assert_eq!(parsed.cadquery_ocp.as_deref(), Some("7.9.3.1.1"));
    }

    #[test]
    fn remove_deletes_managed_runtime() {
        let root = temp_root("remove");
        let runtime = runtime_dir(&root);
        fs::create_dir_all(runtime.join("Scripts")).expect("runtime");
        fs::write(runtime.join("Scripts").join("python.exe"), b"fake").expect("fake python");
        assert!(runtime.exists());
        let state = remove(&root).expect("remove");
        assert!(!runtime.exists());
        assert_eq!(state.state, "not_installed");
        let _ = fs::remove_dir_all(&root);
    }
}
