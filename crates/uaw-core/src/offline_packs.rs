//! Перенос установленных внешних компонентов между компьютерами без сети.
//!
//! Пакет `.uawpack` — ZIP с манифестом `uawpack.json` и каталогами движков.
//! Импорт заранее распаковывает пакет во временные каталоги, проверяет размер
//! и SHA-256 каждого файла и только после этого активирует компоненты общим
//! механизмом установки.

use crate::catalog::active_components;
use crate::components::{
    activate_prepared_component, component_executables, component_states, recover_components,
    ComponentSpec,
};
use crate::image_models::{
    find_model as find_image_model, install_verified_model_file, model_integrity,
    model_path as image_model_path, stored_model_summary, ImageModelSpec,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

const MANIFEST_NAME: &str = "uawpack.json";
const PACK_KIND: &str = "uaw-offline-package";
const PACK_KIND_V1: &str = "uaw-custom-offline-package";
const FORMAT_VERSION: u32 = 2;
const FORMAT_VERSION_V1: u32 = 1;
const MAX_MANIFEST_BYTES: u64 = 64 * 1024 * 1024;
const MAX_ENTRIES: usize = 100_000;
const MAX_UNPACKED_BYTES: u64 = 32 * 1024 * 1024 * 1024;
const MAX_PATH_BYTES: usize = 1024;
const BUFFER_BYTES: usize = 1024 * 1024;
const CANCELLED_PREFIX: &str = "offline-pack-cancelled:";
const WINDOWS_REPARSE_POINT: u32 = 0x400;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct OfflinePackManifest {
    format_version: u32,
    kind: String,
    created_at_unix_ms: u64,
    app_version: String,
    components: Vec<OfflinePackManifestComponent>,
    #[serde(default)]
    models: Vec<OfflinePackManifestModel>,
    #[serde(default)]
    skipped: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct OfflinePackManifestModel {
    id: String,
    file_name: String,
    size_bytes: u64,
    sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct OfflinePackManifestComponent {
    id: String,
    version: String,
    variant: String,
    content_sha256: String,
    files: Vec<OfflinePackManifestEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct OfflinePackManifestEntry {
    path: String,
    kind: String,
    size_bytes: u64,
    #[serde(default)]
    sha256: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct OfflinePackComponentSummary {
    pub id: String,
    pub name: String,
    pub version: String,
    pub variant: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct OfflinePackCandidate {
    pub id: String,
    pub name: String,
    pub version: String,
    pub variant: String,
    pub size_bytes: u64,
    pub skipped_count: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct OfflinePackProgress {
    pub operation_id: String,
    pub stage: String,
    pub completed_bytes: u64,
    pub total_bytes: u64,
    pub component_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct OfflinePackExportResult {
    pub path: String,
    pub file_name: String,
    pub size_bytes: u64,
    pub sha256: String,
    pub components: Vec<OfflinePackComponentSummary>,
    pub models: Vec<OfflinePackModelSummary>,
    pub skipped_count: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct OfflinePackModelSummary {
    pub id: String,
    pub name: String,
    pub file_name: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct OfflinePackPreviewComponent {
    pub id: String,
    pub name: String,
    pub version: String,
    pub variant: String,
    pub size_bytes: u64,
    pub installed: bool,
    pub installed_version: Option<String>,
    pub installed_integrity: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct OfflinePackPreview {
    pub size_bytes: u64,
    pub unpacked_size_bytes: u64,
    pub created_at_unix_ms: u64,
    pub app_version: String,
    pub components: Vec<OfflinePackPreviewComponent>,
    pub models: Vec<OfflinePackPreviewModel>,
    pub skipped_count: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct OfflinePackPreviewModel {
    pub id: String,
    pub name: String,
    pub file_name: String,
    pub size_bytes: u64,
    pub installed: bool,
    pub integrity: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct OfflinePackInstalledComponent {
    pub id: String,
    pub name: String,
    pub version: String,
    pub variant: String,
    pub size_bytes: u64,
    pub path: String,
    pub executable: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct OfflinePackInstallResult {
    pub components: Vec<OfflinePackInstalledComponent>,
    pub models: Vec<OfflinePackInstalledModel>,
    pub unpacked_size_bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct OfflinePackInstalledModel {
    pub id: String,
    pub name: String,
    pub file_name: String,
    pub size_bytes: u64,
    pub path: String,
}

#[derive(Debug, Clone)]
struct ArchiveEntryInfo {
    index: usize,
    relative: String,
    kind: &'static str,
    size_bytes: u64,
}

#[derive(Debug)]
struct SourceEntry {
    manifest: OfflinePackManifestEntry,
    source: PathBuf,
}

#[derive(Debug)]
struct PreparedComponent {
    spec: ComponentSpec,
    manifest: OfflinePackManifestComponent,
    size_bytes: u64,
}

#[derive(Debug)]
struct ValidatedPack {
    manifest: OfflinePackManifest,
    entries: Vec<ArchiveEntryInfo>,
    unpacked_size_bytes: u64,
}

struct ExtractionState<'a, F> {
    zip_entries: &'a HashMap<String, ArchiveEntryInfo>,
    operation_id: &'a str,
    completed_bytes: u64,
    total_bytes: u64,
    cancel: &'a AtomicBool,
    on_progress: &'a mut F,
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_millis().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0)
}

fn cancelled() -> String {
    format!("{CANCELLED_PREFIX} operation was cancelled")
}

fn check_cancel(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::SeqCst) {
        Err(cancelled())
    } else {
        Ok(())
    }
}

fn emit_progress<F: FnMut(OfflinePackProgress)>(
    progress: &mut F,
    operation_id: &str,
    stage: &str,
    completed_bytes: u64,
    total_bytes: u64,
    component_id: Option<&str>,
) {
    progress(OfflinePackProgress {
        operation_id: operation_id.to_owned(),
        stage: stage.to_owned(),
        completed_bytes,
        total_bytes,
        component_id: component_id.map(str::to_owned),
    });
}

fn sha256_file(path: &Path, cancel: &AtomicBool) -> Result<String, String> {
    let mut file = File::open(path)
        .map_err(|error| format!("offline-pack-file-read: cannot open package: {error}"))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; BUFFER_BYTES];
    loop {
        check_cancel(cancel)?;
        let read = file
            .read(&mut buffer)
            .map_err(|error| format!("offline-pack-file-read: checksum failed: {error}"))?;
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

fn valid_sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn is_reparse_or_symlink(metadata: &fs::Metadata) -> bool {
    if metadata.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & WINDOWS_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

fn windows_reserved(segment: &str) -> bool {
    let stem = segment
        .split('.')
        .next()
        .unwrap_or(segment)
        .to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ((stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.len() == 4
            && stem.as_bytes()[3].is_ascii_digit()
            && stem.as_bytes()[3] != b'0')
}

fn validate_relative_path(value: &str) -> Result<(), String> {
    if value.is_empty() || value.len() > MAX_PATH_BYTES {
        return Err("offline-pack-invalid: file path is empty or too long".to_owned());
    }
    if value.starts_with('/') || value.ends_with('/') || value.contains('\\') {
        return Err(format!(
            "offline-pack-invalid: unsafe file path in package: {value}"
        ));
    }
    for segment in value.split('/') {
        if segment.is_empty()
            || segment == "."
            || segment == ".."
            || segment.ends_with(['.', ' '])
            || segment
                .chars()
                .any(|character| character.is_control() || "<>:\"|?*".contains(character))
            || windows_reserved(segment)
        {
            return Err(format!(
                "offline-pack-invalid: unsafe file path in package: {value}"
            ));
        }
    }
    Ok(())
}

fn source_relative_path(path: &Path) -> Result<String, String> {
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            std::path::Component::Normal(value) => {
                let value = value.to_str().ok_or_else(|| {
                    "offline-pack-invalid: component contains a non-Unicode file name".to_owned()
                })?;
                parts.push(value);
            }
            _ => {
                return Err(
                    "offline-pack-invalid: component contains an unsafe relative path".to_owned(),
                )
            }
        }
    }
    let value = parts.join("/");
    validate_relative_path(&value)?;
    Ok(value)
}

fn file_extension_is(name: &str, extensions: &[&str]) -> bool {
    Path::new(name)
        .extension()
        .and_then(OsStr::to_str)
        .is_some_and(|extension| {
            extensions
                .iter()
                .any(|candidate| extension.eq_ignore_ascii_case(candidate))
        })
}

fn excluded_source_path(component_id: &str, relative: &str, directory: bool) -> bool {
    const COMMON_DIRECTORIES: &[&str] = &[
        "__pycache__",
        ".pytest_cache",
        ".mypy_cache",
        ".ruff_cache",
        ".cache",
        "logs",
        "log",
        "temp",
        "tmp",
        "output",
        "outputs",
        "input",
        "user",
    ];
    let lower = relative.to_ascii_lowercase();
    let segments: Vec<&str> = lower.split('/').collect();
    if directory
        && segments.last().is_some_and(|segment| {
            COMMON_DIRECTORIES.contains(segment)
                || (component_id == "comfyui" && matches!(*segment, "models" | "custom_nodes"))
        })
    {
        return true;
    }
    !directory && file_extension_is(&lower, &["log", "tmp", "pyc"])
}

fn walk_component(
    component_id: &str,
    root: &Path,
    directory: &Path,
    entries: &mut Vec<SourceEntry>,
    skipped: &mut Vec<String>,
    total_bytes: &mut u64,
) -> Result<(), String> {
    let metadata = fs::symlink_metadata(directory).map_err(|error| {
        format!("offline-pack-file-read: cannot inspect component directory: {error}")
    })?;
    if is_reparse_or_symlink(&metadata) {
        return Err(format!(
            "offline-pack-invalid: links and reparse points are not allowed: {}",
            directory.display()
        ));
    }
    let mut children = fs::read_dir(directory)
        .map_err(|error| format!("offline-pack-file-read: cannot read component: {error}"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| format!("offline-pack-file-read: cannot list component: {error}"))?;
    children.sort_by_key(|entry| entry.file_name());
    for child in children {
        let source = child.path();
        let relative =
            source_relative_path(source.strip_prefix(root).map_err(|_| {
                "offline-pack-invalid: component path escaped its root".to_owned()
            })?)?;
        let metadata = fs::symlink_metadata(&source).map_err(|error| {
            format!("offline-pack-file-read: cannot inspect component file: {error}")
        })?;
        if is_reparse_or_symlink(&metadata) {
            return Err(format!(
                "offline-pack-invalid: links and reparse points are not allowed: {}",
                source.display()
            ));
        }
        if metadata.is_dir() {
            if excluded_source_path(component_id, &relative, true) {
                if skipped.len() >= MAX_ENTRIES {
                    return Err(
                        "offline-pack-invalid: too many skipped component entries".to_owned()
                    );
                }
                skipped.push(relative);
                continue;
            }
            if entries.len() >= MAX_ENTRIES - 2 {
                return Err("offline-pack-invalid: component has too many files".to_owned());
            }
            entries.push(SourceEntry {
                manifest: OfflinePackManifestEntry {
                    path: relative,
                    kind: "directory".to_owned(),
                    size_bytes: 0,
                    sha256: None,
                },
                source: source.clone(),
            });
            walk_component(component_id, root, &source, entries, skipped, total_bytes)?;
        } else if metadata.is_file() {
            if excluded_source_path(component_id, &relative, false) {
                if skipped.len() >= MAX_ENTRIES {
                    return Err(
                        "offline-pack-invalid: too many skipped component entries".to_owned()
                    );
                }
                skipped.push(relative);
                continue;
            }
            if entries.len() >= MAX_ENTRIES - 2 {
                return Err("offline-pack-invalid: component has too many files".to_owned());
            }
            let size_bytes = metadata.len();
            *total_bytes = total_bytes
                .checked_add(size_bytes)
                .ok_or_else(|| "offline-pack-invalid: component size overflow".to_owned())?;
            if *total_bytes > MAX_UNPACKED_BYTES {
                return Err(
                    "offline-pack-invalid: selected components exceed the 32 GiB limit".to_owned(),
                );
            }
            entries.push(SourceEntry {
                manifest: OfflinePackManifestEntry {
                    path: relative,
                    kind: "file".to_owned(),
                    size_bytes,
                    sha256: None,
                },
                source,
            });
        } else {
            return Err(format!(
                "offline-pack-invalid: unsupported filesystem entry: {}",
                source.display()
            ));
        }
    }
    Ok(())
}

fn component_content_sha256(
    component_id: &str,
    version: &str,
    variant: &str,
    files: &[OfflinePackManifestEntry],
    digests: &HashMap<String, String>,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"uaw-component-content-v1\0");
    for value in [component_id, version, variant] {
        hasher.update((value.len() as u64).to_be_bytes());
        hasher.update(value.as_bytes());
    }
    for entry in files {
        hasher.update((entry.path.len() as u64).to_be_bytes());
        hasher.update(entry.path.as_bytes());
        hasher.update([if entry.kind == "directory" { 0u8 } else { 1u8 }]);
        hasher.update(entry.size_bytes.to_be_bytes());
        if entry.kind == "file" {
            hasher.update(
                digests
                    .get(&entry.path)
                    .map(String::as_bytes)
                    .unwrap_or_default(),
            );
        }
    }
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn normalize_destination(destination: &Path) -> Result<PathBuf, String> {
    let file_name = destination
        .file_name()
        .and_then(OsStr::to_str)
        .ok_or_else(|| "offline-pack-destination-error: file name is invalid".to_owned())?;
    if destination.extension().is_some_and(|value| {
        value
            .to_str()
            .is_some_and(|value| value.eq_ignore_ascii_case("uawpack"))
    }) {
        return Ok(destination.to_path_buf());
    }
    Ok(destination.with_file_name(format!("{file_name}.uawpack")))
}

fn destination_is_inside_storage(storage_root: &Path, destination: &Path) -> Result<bool, String> {
    let parent = destination.parent().ok_or_else(|| {
        "offline-pack-destination-error: destination directory is missing".to_owned()
    })?;
    let parent = parent.canonicalize().map_err(|error| {
        format!("offline-pack-destination-error: cannot access destination directory: {error}")
    })?;
    let storage = storage_root.canonicalize().map_err(|error| {
        format!("offline-pack-destination-error: cannot access data directory: {error}")
    })?;
    for child in ["engines", "downloads"] {
        let forbidden = storage.join(child);
        let forbidden = forbidden.canonicalize().unwrap_or(forbidden);
        if parent.starts_with(&forbidden) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Возвращает исправные установленные компоненты и их фактические размеры
/// без пользовательских и временных файлов.
pub fn offline_pack_candidates(storage_root: &Path) -> Result<Vec<OfflinePackCandidate>, String> {
    let states = component_states(storage_root);
    let mut candidates = Vec::new();
    for spec in active_components(storage_root) {
        let Some(state) = states.iter().find(|state| state.id == spec.id) else {
            continue;
        };
        if state.integrity != "ok" {
            continue;
        }
        let Some(version) = state.version.clone() else {
            continue;
        };
        let Some(variant) = state.variant.clone() else {
            continue;
        };
        if !spec.variants.iter().any(|item| item.id == variant) {
            continue;
        }
        let root = storage_root.join("engines").join(&spec.id);
        let metadata = fs::symlink_metadata(&root).map_err(|error| {
            format!(
                "offline-pack-invalid: cannot inspect component {}: {error}",
                spec.id
            )
        })?;
        if !metadata.is_dir() || is_reparse_or_symlink(&metadata) {
            return Err(format!(
                "offline-pack-invalid: component directory is not a regular directory: {}",
                root.display()
            ));
        }
        let mut entries = Vec::new();
        let mut skipped = Vec::new();
        let mut size_bytes = 0u64;
        walk_component(
            &spec.id,
            &root,
            &root,
            &mut entries,
            &mut skipped,
            &mut size_bytes,
        )?;
        if entries.iter().any(|entry| entry.manifest.kind == "file") {
            candidates.push(OfflinePackCandidate {
                id: spec.id,
                name: spec.name,
                version,
                variant,
                size_bytes,
                skipped_count: skipped.len(),
            });
        }
    }
    Ok(candidates)
}

fn create_temporary(destination: &Path) -> Result<(PathBuf, File), String> {
    let parent = destination.parent().ok_or_else(|| {
        "offline-pack-destination-error: destination directory is missing".to_owned()
    })?;
    let name = destination
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or("components.uawpack");
    let stamp = now_unix_ms();
    for attempt in 0..1000u32 {
        let temporary = parent.join(format!(
            ".{name}.part-{}-{stamp}-{attempt}",
            std::process::id()
        ));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
        {
            Ok(file) => return Ok((temporary, file)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(format!(
                    "offline-pack-destination-error: cannot create package: {error}"
                ))
            }
        }
    }
    Err("offline-pack-destination-error: cannot allocate a temporary package file".to_owned())
}

fn replace_destination(temporary: &Path, destination: &Path) -> Result<(), String> {
    match fs::rename(temporary, destination) {
        Ok(()) => Ok(()),
        Err(first) if destination.is_file() => {
            fs::remove_file(destination).map_err(|error| {
                format!("offline-pack-destination-error: cannot replace package: {error}")
            })?;
            fs::rename(temporary, destination).map_err(|error| {
                format!("offline-pack-destination-error: cannot save package: {error} ({first})")
            })
        }
        Err(error) => Err(format!(
            "offline-pack-destination-error: cannot save package: {error}"
        )),
    }
}

/// Создаёт переносимый пакет из выбранных исправных компонентов.
pub fn export_offline_pack<F: FnMut(OfflinePackProgress)>(
    storage_root: &Path,
    component_ids: &[String],
    destination: &Path,
    operation_id: &str,
    cancel: &AtomicBool,
    mut on_progress: F,
) -> Result<OfflinePackExportResult, String> {
    check_cancel(cancel)?;
    let destination = normalize_destination(destination)?;
    if destination_is_inside_storage(storage_root, &destination)? {
        return Err(
            "offline-pack-destination-error: save the package outside the data and download directories"
                .to_owned(),
        );
    }
    let states = component_states(storage_root);
    let catalog = active_components(storage_root);
    let mut selected = Vec::new();
    let mut seen = HashSet::new();
    for id in component_ids {
        if !seen.insert(id.to_ascii_lowercase()) {
            continue;
        }
        let spec = catalog
            .iter()
            .find(|item| item.id == *id)
            .ok_or_else(|| format!("offline-pack-invalid: unknown component: {id}"))?;
        let state = states
            .iter()
            .find(|item| item.id == *id)
            .ok_or_else(|| format!("offline-pack-invalid: unknown component state: {id}"))?;
        if state.integrity == "untracked" {
            return Err(format!(
                "offline-pack-component-untracked: {id} must be reinstalled before export"
            ));
        }
        if state.integrity != "ok" {
            return Err(format!(
                "offline-pack-invalid: component is not ready for export: {id}"
            ));
        }
        let version = state.version.clone().ok_or_else(|| {
            format!("offline-pack-invalid: component has no tracked version: {id}")
        })?;
        let variant = state.variant.clone().ok_or_else(|| {
            format!("offline-pack-invalid: component has no tracked variant: {id}")
        })?;
        if !spec.variants.iter().any(|item| item.id == variant) {
            return Err(format!(
                "offline-pack-invalid: installed component variant is unknown: {id}"
            ));
        }
        selected.push((spec.clone(), version, variant));
    }

    emit_progress(&mut on_progress, operation_id, "scanning", 0, 0, None);
    let mut prepared = Vec::new();
    let mut all_skipped = Vec::new();
    let mut total_bytes = 0u64;
    for (spec, version, variant) in selected {
        check_cancel(cancel)?;
        let root = storage_root.join("engines").join(&spec.id);
        let metadata = fs::symlink_metadata(&root).map_err(|error| {
            format!(
                "offline-pack-component-untracked: cannot inspect {}: {error}",
                spec.id
            )
        })?;
        if !metadata.is_dir() || is_reparse_or_symlink(&metadata) {
            return Err(format!(
                "offline-pack-invalid: component directory is not a regular directory: {}",
                root.display()
            ));
        }
        let mut entries = Vec::new();
        let mut skipped = Vec::new();
        let mut component_bytes = 0u64;
        walk_component(
            &spec.id,
            &root,
            &root,
            &mut entries,
            &mut skipped,
            &mut component_bytes,
        )?;
        entries.sort_by(|left, right| left.manifest.path.cmp(&right.manifest.path));
        if entries.iter().any(|entry| entry.manifest.kind == "file") {
            total_bytes = total_bytes
                .checked_add(component_bytes)
                .ok_or_else(|| "offline-pack-invalid: package size overflow".to_owned())?;
            if total_bytes > MAX_UNPACKED_BYTES {
                return Err(
                    "offline-pack-invalid: selected components exceed the 32 GiB limit".to_owned(),
                );
            }
            all_skipped.extend(
                skipped
                    .into_iter()
                    .map(|path| format!("{}/{}", spec.id, path)),
            );
            prepared.push((spec, version, variant, entries, component_bytes));
        } else {
            return Err(format!(
                "offline-pack-invalid: component has no files to export: {}",
                spec.id
            ));
        }
    }

    let mut prepared_models = Vec::new();
    for (id, file_name, size_bytes) in stored_model_summary(storage_root) {
        check_cancel(cancel)?;
        let spec = find_image_model(&id)?;
        let path = image_model_path(storage_root, spec);
        let metadata = fs::symlink_metadata(&path).map_err(|error| {
            format!("offline-pack-component-untracked: cannot inspect model {id}: {error}")
        })?;
        if !metadata.is_file() || is_reparse_or_symlink(&metadata) || metadata.len() != size_bytes {
            return Err(format!(
                "offline-pack-invalid: image model changed before export: {id}"
            ));
        }
        if file_name != spec.file_name {
            return Err(format!(
                "offline-pack-invalid: image model name changed: {id}"
            ));
        }
        total_bytes = total_bytes
            .checked_add(size_bytes)
            .ok_or_else(|| "offline-pack-invalid: package size overflow".to_owned())?;
        if total_bytes > MAX_UNPACKED_BYTES {
            return Err("offline-pack-invalid: package exceeds the 32 GiB limit".to_owned());
        }
        prepared_models.push((spec, path, size_bytes));
    }
    if prepared.is_empty() && prepared_models.is_empty() {
        return Err(
            "offline-pack-invalid: select at least one component or install an image model"
                .to_owned(),
        );
    }

    let (temporary, file) = create_temporary(&destination)?;
    let result = (|| -> Result<(OfflinePackExportResult, usize), String> {
        let mut writer = ZipWriter::new(file);
        let mut manifest_components = Vec::new();
        let mut manifest_models = Vec::new();
        let mut summaries = Vec::new();
        let mut model_summaries = Vec::new();
        let mut completed_bytes = 0u64;
        let mut buffer = vec![0u8; BUFFER_BYTES];
        for (spec, version, variant, mut entries, size_bytes) in prepared {
            check_cancel(cancel)?;
            let mut digests = HashMap::new();
            for entry in &mut entries {
                check_cancel(cancel)?;
                let zip_name = format!("components/{}/{}", spec.id, entry.manifest.path);
                let options = SimpleFileOptions::default()
                    .compression_method(CompressionMethod::Stored)
                    .large_file(entry.manifest.size_bytes >= u64::from(u32::MAX));
                if entry.manifest.kind == "directory" {
                    writer
                        .add_directory(format!("{zip_name}/"), options)
                        .map_err(|error| {
                            format!("offline-pack-destination-error: cannot add directory: {error}")
                        })?;
                    continue;
                }
                writer.start_file(&zip_name, options).map_err(|error| {
                    format!("offline-pack-destination-error: cannot add file: {error}")
                })?;
                let mut source = File::open(&entry.source).map_err(|error| {
                    format!(
                        "offline-pack-component-changed: cannot read {}: {error}",
                        entry.source.display()
                    )
                })?;
                let mut hasher = Sha256::new();
                let mut written = 0u64;
                loop {
                    check_cancel(cancel)?;
                    let read = source.read(&mut buffer).map_err(|error| {
                        format!("offline-pack-component-changed: read failed: {error}")
                    })?;
                    if read == 0 {
                        break;
                    }
                    written = written.checked_add(read as u64).ok_or_else(|| {
                        "offline-pack-component-changed: file size overflow".to_owned()
                    })?;
                    if written > entry.manifest.size_bytes {
                        return Err(format!(
                            "offline-pack-component-changed: file grew during export: {}",
                            entry.manifest.path
                        ));
                    }
                    hasher.update(&buffer[..read]);
                    writer.write_all(&buffer[..read]).map_err(|error| {
                        format!("offline-pack-destination-error: write failed: {error}")
                    })?;
                    completed_bytes = completed_bytes.saturating_add(read as u64);
                    emit_progress(
                        &mut on_progress,
                        operation_id,
                        "packing",
                        completed_bytes,
                        total_bytes,
                        Some(&spec.id),
                    );
                }
                if written != entry.manifest.size_bytes {
                    return Err(format!(
                        "offline-pack-component-changed: file changed during export: {}",
                        entry.manifest.path
                    ));
                }
                let digest: String = hasher
                    .finalize()
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect();
                entry.manifest.sha256 = Some(digest.clone());
                digests.insert(entry.manifest.path.clone(), digest);
            }
            let files: Vec<OfflinePackManifestEntry> =
                entries.into_iter().map(|entry| entry.manifest).collect();
            let content_sha256 =
                component_content_sha256(&spec.id, &version, &variant, &files, &digests);
            manifest_components.push(OfflinePackManifestComponent {
                id: spec.id.clone(),
                version,
                variant,
                content_sha256,
                files,
            });
            summaries.push(OfflinePackComponentSummary {
                id: spec.id.clone(),
                name: spec.name.clone(),
                version: manifest_components
                    .last()
                    .map(|item| item.version.clone())
                    .unwrap_or_default(),
                variant: manifest_components
                    .last()
                    .map(|item| item.variant.clone())
                    .unwrap_or_default(),
                size_bytes,
            });
        }
        for (spec, path, size_bytes) in prepared_models {
            check_cancel(cancel)?;
            let zip_name = format!("models/{}", spec.file_name);
            let options = SimpleFileOptions::default()
                .compression_method(CompressionMethod::Stored)
                .large_file(size_bytes >= u64::from(u32::MAX));
            writer.start_file(&zip_name, options).map_err(|error| {
                format!("offline-pack-destination-error: cannot add model: {error}")
            })?;
            let mut source = File::open(&path).map_err(|error| {
                format!("offline-pack-component-changed: cannot read model: {error}")
            })?;
            let mut hasher = Sha256::new();
            let mut written = 0u64;
            loop {
                check_cancel(cancel)?;
                let read = source.read(&mut buffer).map_err(|error| {
                    format!("offline-pack-component-changed: model read failed: {error}")
                })?;
                if read == 0 {
                    break;
                }
                written = written
                    .checked_add(read as u64)
                    .ok_or_else(|| "offline-pack-invalid: model size overflow".to_owned())?;
                if written > size_bytes {
                    return Err(format!(
                        "offline-pack-component-changed: model grew during export: {}",
                        spec.file_name
                    ));
                }
                hasher.update(&buffer[..read]);
                writer.write_all(&buffer[..read]).map_err(|error| {
                    format!("offline-pack-destination-error: model write failed: {error}")
                })?;
                completed_bytes = completed_bytes.saturating_add(read as u64);
                emit_progress(
                    &mut on_progress,
                    operation_id,
                    "packing",
                    completed_bytes,
                    total_bytes,
                    Some(spec.id),
                );
            }
            let digest: String = hasher
                .finalize()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect();
            if written != size_bytes || !digest.eq_ignore_ascii_case(spec.sha256) {
                return Err(format!(
                    "offline-pack-component-changed: image model changed during export: {}",
                    spec.id
                ));
            }
            manifest_models.push(OfflinePackManifestModel {
                id: spec.id.to_owned(),
                file_name: spec.file_name.to_owned(),
                size_bytes,
                sha256: spec.sha256.to_owned(),
            });
            model_summaries.push(OfflinePackModelSummary {
                id: spec.id.to_owned(),
                name: spec.name.to_owned(),
                file_name: spec.file_name.to_owned(),
                size_bytes,
            });
        }
        check_cancel(cancel)?;
        emit_progress(
            &mut on_progress,
            operation_id,
            "finishing",
            total_bytes,
            total_bytes,
            None,
        );
        let manifest = OfflinePackManifest {
            format_version: FORMAT_VERSION,
            kind: PACK_KIND.to_owned(),
            created_at_unix_ms: now_unix_ms(),
            app_version: env!("CARGO_PKG_VERSION").to_owned(),
            components: manifest_components,
            models: manifest_models,
            skipped: all_skipped,
        };
        let bytes = serde_json::to_vec_pretty(&manifest)
            .map_err(|error| format!("offline-pack-invalid: cannot encode manifest: {error}"))?;
        writer
            .start_file(
                MANIFEST_NAME,
                SimpleFileOptions::default().compression_method(CompressionMethod::Deflated),
            )
            .map_err(|error| {
                format!("offline-pack-destination-error: cannot add manifest: {error}")
            })?;
        writer.write_all(&bytes).map_err(|error| {
            format!("offline-pack-destination-error: cannot write manifest: {error}")
        })?;
        let file = writer.finish().map_err(|error| {
            format!("offline-pack-destination-error: cannot finish package: {error}")
        })?;
        file.sync_all().map_err(|error| {
            format!("offline-pack-destination-error: cannot flush package: {error}")
        })?;
        drop(file);
        let size_bytes = fs::metadata(&temporary)
            .map_err(|error| {
                format!("offline-pack-destination-error: cannot inspect package: {error}")
            })?
            .len();
        let sha256 = sha256_file(&temporary, cancel)?;
        replace_destination(&temporary, &destination)?;
        let file_name = destination
            .file_name()
            .and_then(OsStr::to_str)
            .unwrap_or("components.uawpack")
            .to_owned();
        Ok((
            OfflinePackExportResult {
                path: destination.to_string_lossy().to_string(),
                file_name,
                size_bytes,
                sha256,
                components: summaries,
                models: model_summaries,
                skipped_count: manifest.skipped.len(),
            },
            manifest.skipped.len(),
        ))
    })();
    match result {
        Ok((export, _)) => Ok(export),
        Err(error) => {
            let _ = fs::remove_file(&temporary);
            Err(error)
        }
    }
}

fn zip_entry_relative(name: &str) -> Result<(String, &'static str), String> {
    if name == MANIFEST_NAME {
        return Ok((String::new(), "manifest"));
    }
    let (core, kind) = if let Some(value) = name.strip_suffix('/') {
        (value, "directory")
    } else {
        (name, "file")
    };
    validate_relative_path(core)?;
    if let Some(model_file) = core.strip_prefix("models/") {
        validate_relative_path(model_file)?;
        if model_file.contains('/') {
            return Err(format!(
                "offline-pack-invalid: image model must be a single file: {name}"
            ));
        }
        return Ok((core.to_owned(), kind));
    }
    let rest = core
        .strip_prefix("components/")
        .ok_or_else(|| format!("offline-pack-invalid: unexpected archive entry: {name}"))?;
    let (component_id, relative) = rest
        .split_once('/')
        .ok_or_else(|| format!("offline-pack-invalid: malformed component entry: {name}"))?;
    if component_id.is_empty() {
        return Err(format!(
            "offline-pack-invalid: malformed component entry: {name}"
        ));
    }
    if relative.is_empty() {
        return Err(format!(
            "offline-pack-invalid: empty component entry: {name}"
        ));
    }
    validate_relative_path(relative)?;
    Ok((core.to_owned(), kind))
}

fn read_manifest(
    archive: &mut ZipArchive<File>,
    entries: &[ArchiveEntryInfo],
) -> Result<OfflinePackManifest, String> {
    let manifest_entry = entries
        .iter()
        .find(|entry| entry.kind == "manifest")
        .ok_or_else(|| "offline-pack-invalid: package has no manifest".to_owned())?;
    if manifest_entry.size_bytes > MAX_MANIFEST_BYTES {
        return Err("offline-pack-invalid: package manifest is too large".to_owned());
    }
    let mut file = archive
        .by_index(manifest_entry.index)
        .map_err(|error| format!("offline-pack-invalid: cannot open package manifest: {error}"))?;
    if file.size() != manifest_entry.size_bytes {
        return Err("offline-pack-invalid: package manifest size changed".to_owned());
    }
    let mut bytes = Vec::with_capacity(manifest_entry.size_bytes as usize);
    (&mut file)
        .take(MAX_MANIFEST_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("offline-pack-invalid: cannot read package manifest: {error}"))?;
    if bytes.len() as u64 != manifest_entry.size_bytes {
        return Err("offline-pack-invalid: package manifest is truncated".to_owned());
    }
    drop(file);
    let manifest: OfflinePackManifest = serde_json::from_slice(&bytes)
        .map_err(|error| format!("offline-pack-invalid: damaged package manifest: {error}"))?;
    let legacy = manifest.format_version == FORMAT_VERSION_V1 && manifest.kind == PACK_KIND_V1;
    let current = manifest.format_version == FORMAT_VERSION && manifest.kind == PACK_KIND;
    if !legacy && !current {
        return Err("offline-pack-unsupported: package format is not supported".to_owned());
    }
    if legacy && !manifest.models.is_empty() {
        return Err("offline-pack-invalid: file is not a UAW component package".to_owned());
    }
    if manifest.components.is_empty() && manifest.models.is_empty() {
        return Err("offline-pack-invalid: package contains no installable files".to_owned());
    }
    if manifest.app_version.is_empty()
        || manifest.app_version.len() > 128
        || manifest.app_version.chars().any(char::is_control)
        || manifest.skipped.len() > MAX_ENTRIES
    {
        return Err("offline-pack-invalid: package manifest limits were exceeded".to_owned());
    }
    for skipped in &manifest.skipped {
        let trimmed = skipped.trim_end_matches('/');
        validate_relative_path(trimmed)?;
    }
    Ok(manifest)
}

fn validate_pack(path: &Path, catalog: &[ComponentSpec]) -> Result<ValidatedPack, String> {
    let file = File::open(path)
        .map_err(|error| format!("offline-pack-invalid: cannot open package: {error}"))?;
    let mut archive = ZipArchive::new(file)
        .map_err(|error| format!("offline-pack-invalid: damaged ZIP archive: {error}"))?;
    if archive.len() > MAX_ENTRIES + 1 {
        return Err("offline-pack-invalid: package has too many entries".to_owned());
    }
    let mut entries = Vec::with_capacity(archive.len());
    let mut keys = HashSet::new();
    let mut total_entry_bytes = 0u64;
    for index in 0..archive.len() {
        let file = archive.by_index(index).map_err(|error| {
            format!("offline-pack-invalid: cannot inspect archive entry: {error}")
        })?;
        let name = file.name().to_owned();
        let (relative, kind) = zip_entry_relative(&name)?;
        if kind == "manifest" && relative.is_empty() {
            // The empty relative name marks the single root manifest.
        }
        if file.is_dir() && kind != "directory" || !file.is_dir() && kind == "directory" {
            return Err(format!(
                "offline-pack-invalid: archive entry type is inconsistent: {name}"
            ));
        }
        #[cfg(unix)]
        if let Some(mode) = file.unix_mode() {
            let file_type = mode & 0o170000;
            if file_type != 0 && file_type != 0o100000 && file_type != 0o040000 {
                return Err(format!(
                    "offline-pack-invalid: links and special files are not allowed: {name}"
                ));
            }
            if file_type == 0o040000 && kind != "directory"
                || file_type == 0o100000 && kind != "file"
            {
                return Err(format!(
                    "offline-pack-invalid: archive entry type is inconsistent: {name}"
                ));
            }
        }
        let key = relative.to_lowercase();
        if !keys.insert(key) {
            return Err(format!(
                "offline-pack-invalid: duplicate archive entry: {name}"
            ));
        }
        let size_bytes = file.size();
        total_entry_bytes = total_entry_bytes
            .checked_add(size_bytes)
            .ok_or_else(|| "offline-pack-invalid: package size overflow".to_owned())?;
        if total_entry_bytes > MAX_UNPACKED_BYTES + MAX_MANIFEST_BYTES {
            return Err(
                "offline-pack-invalid: package exceeds the 32 GiB unpacked size limit".to_owned(),
            );
        }
        drop(file);
        entries.push(ArchiveEntryInfo {
            index,
            relative,
            kind,
            size_bytes,
        });
    }
    let manifest_count = entries
        .iter()
        .filter(|entry| entry.kind == "manifest")
        .count();
    if manifest_count != 1 {
        return Err("offline-pack-invalid: package must contain one manifest".to_owned());
    }
    let manifest = read_manifest(&mut archive, &entries)?;
    let archive_by_key: HashMap<String, &ArchiveEntryInfo> = entries
        .iter()
        .filter(|entry| entry.kind != "manifest")
        .map(|entry| (entry.relative.to_lowercase(), entry))
        .collect();
    let mut component_ids = HashSet::new();
    let mut expected_entries = HashSet::new();
    let mut unpacked_size_bytes = 0u64;
    for component in &manifest.components {
        if !component_ids.insert(component.id.clone())
            || !catalog.iter().any(|spec| spec.id == component.id)
        {
            return Err(format!(
                "offline-pack-invalid: unknown or duplicate component: {}",
                component.id
            ));
        }
        let spec = catalog
            .iter()
            .find(|spec| spec.id == component.id)
            .expect("component id checked above");
        if component.version.is_empty()
            || component.version.len() > 128
            || component.version.chars().any(char::is_control)
        {
            return Err(format!(
                "offline-pack-invalid: invalid component version: {}",
                component.id
            ));
        }
        if !spec
            .variants
            .iter()
            .any(|item| item.id == component.variant)
        {
            return Err(format!(
                "offline-pack-invalid: incompatible component variant: {}",
                component.id
            ));
        }
        if !valid_sha256(&component.content_sha256) {
            return Err(format!(
                "offline-pack-invalid: invalid content checksum: {}",
                component.id
            ));
        }
        if component.files.is_empty() {
            return Err(format!(
                "offline-pack-invalid: component has no files: {}",
                component.id
            ));
        }
        let mut component_paths = HashSet::new();
        let mut has_file = false;
        for entry in &component.files {
            validate_relative_path(&entry.path)?;
            if !component_paths.insert(entry.path.to_lowercase()) {
                return Err(format!(
                    "offline-pack-invalid: duplicate component path: {}",
                    entry.path
                ));
            }
            match entry.kind.as_str() {
                "file" => {
                    if entry.size_bytes == 0 {
                        // Empty files are valid, but an executable must exist.
                    }
                    has_file = true;
                    if !entry.sha256.as_deref().is_some_and(valid_sha256) {
                        return Err(format!(
                            "offline-pack-invalid: invalid file checksum: {}",
                            entry.path
                        ));
                    }
                    unpacked_size_bytes = unpacked_size_bytes
                        .checked_add(entry.size_bytes)
                        .ok_or_else(|| "offline-pack-invalid: size overflow".to_owned())?;
                    if unpacked_size_bytes > MAX_UNPACKED_BYTES {
                        return Err(
                            "offline-pack-invalid: package exceeds the 32 GiB limit".to_owned()
                        );
                    }
                }
                "directory" => {
                    if entry.size_bytes != 0 || entry.sha256.is_some() {
                        return Err(format!(
                            "offline-pack-invalid: invalid directory entry: {}",
                            entry.path
                        ));
                    }
                }
                _ => {
                    return Err(format!(
                        "offline-pack-invalid: unsupported component entry: {}",
                        entry.path
                    ))
                }
            }
            let relative = format!("components/{}/{}", component.id, entry.path);
            let key = relative.to_lowercase();
            if !expected_entries.insert(key.clone()) {
                return Err("offline-pack-invalid: duplicate component entry".to_owned());
            }
            let archive_entry = archive_by_key.get(&key).ok_or_else(|| {
                format!("offline-pack-invalid: manifest entry is missing from archive: {relative}")
            })?;
            if archive_entry.kind != entry.kind || archive_entry.size_bytes != entry.size_bytes {
                return Err(format!(
                    "offline-pack-invalid: manifest and archive disagree about {relative}"
                ));
            }
        }
        if !has_file {
            return Err(format!(
                "offline-pack-invalid: component has no regular files: {}",
                component.id
            ));
        }
        let expected_executables = component_executables(&component.id);
        let has_expected_executable = component.files.iter().any(|entry| {
            entry.kind == "file"
                && Path::new(&entry.path)
                    .file_name()
                    .and_then(OsStr::to_str)
                    .is_some_and(|name| expected_executables.contains(&name))
        });
        if !has_expected_executable {
            return Err(format!(
                "offline-pack-invalid: component package has no expected executable: {}",
                component.id
            ));
        }
    }
    let mut model_ids = HashSet::new();
    for model in &manifest.models {
        let spec = find_image_model(&model.id)
            .map_err(|_| format!("offline-pack-invalid: unknown image model: {}", model.id))?;
        if !model_ids.insert(model.id.clone()) {
            return Err(format!(
                "offline-pack-invalid: duplicate image model: {}",
                model.id
            ));
        }
        if model.file_name != spec.file_name
            || model.size_bytes != spec.size_bytes
            || !model.sha256.eq_ignore_ascii_case(spec.sha256)
        {
            return Err(format!(
                "offline-pack-invalid: image model metadata does not match the catalog: {}",
                model.id
            ));
        }
        let relative = format!("models/{}", model.file_name);
        let key = relative.to_lowercase();
        if !expected_entries.insert(key.clone()) {
            return Err("offline-pack-invalid: duplicate image model entry".to_owned());
        }
        let archive_entry = archive_by_key.get(&key).ok_or_else(|| {
            format!("offline-pack-invalid: image model is missing from archive: {relative}")
        })?;
        if archive_entry.kind != "file" || archive_entry.size_bytes != model.size_bytes {
            return Err(format!(
                "offline-pack-invalid: manifest and archive disagree about {relative}"
            ));
        }
        unpacked_size_bytes = unpacked_size_bytes
            .checked_add(model.size_bytes)
            .ok_or_else(|| "offline-pack-invalid: size overflow".to_owned())?;
        if unpacked_size_bytes > MAX_UNPACKED_BYTES {
            return Err("offline-pack-invalid: package exceeds the 32 GiB limit".to_owned());
        }
    }
    if archive_by_key.len() != expected_entries.len()
        || archive_by_key
            .keys()
            .any(|key| !expected_entries.contains(key))
    {
        return Err("offline-pack-invalid: archive contains undeclared entries".to_owned());
    }
    Ok(ValidatedPack {
        manifest,
        entries,
        unpacked_size_bytes,
    })
}

/// Проверяет устройство пакета и сравнивает его с установленными компонентами,
/// не распаковывая и не изменяя файлы назначения.
pub fn preview_offline_pack(
    storage_root: &Path,
    source: &Path,
) -> Result<OfflinePackPreview, String> {
    let catalog = active_components(storage_root);
    let validated = validate_pack(source, &catalog)?;
    let states = component_states(storage_root);
    let components = validated
        .manifest
        .components
        .iter()
        .map(|component| {
            let state = states.iter().find(|state| state.id == component.id);
            let size_bytes = component
                .files
                .iter()
                .filter(|entry| entry.kind == "file")
                .map(|entry| entry.size_bytes)
                .sum();
            OfflinePackPreviewComponent {
                id: component.id.clone(),
                name: catalog
                    .iter()
                    .find(|spec| spec.id == component.id)
                    .map(|spec| spec.name.clone())
                    .unwrap_or_else(|| component.id.clone()),
                version: component.version.clone(),
                variant: component.variant.clone(),
                size_bytes,
                installed: state.is_some_and(|state| state.installed),
                installed_version: state.and_then(|state| state.version.clone()),
                installed_integrity: state
                    .map(|state| state.integrity.clone())
                    .unwrap_or_else(|| "not_installed".to_owned()),
            }
        })
        .collect();
    let models = validated
        .manifest
        .models
        .iter()
        .map(|model| {
            let spec = find_image_model(&model.id).expect("validated model id");
            let integrity = model_integrity(storage_root, spec);
            OfflinePackPreviewModel {
                id: model.id.clone(),
                name: spec.name.to_owned(),
                file_name: model.file_name.clone(),
                size_bytes: model.size_bytes,
                installed: integrity == "ok",
                integrity: integrity.to_owned(),
            }
        })
        .collect();
    let size_bytes = fs::metadata(source)
        .map_err(|error| format!("offline-pack-invalid: cannot inspect package: {error}"))?
        .len();
    Ok(OfflinePackPreview {
        size_bytes,
        unpacked_size_bytes: validated.unpacked_size_bytes,
        created_at_unix_ms: validated.manifest.created_at_unix_ms,
        app_version: validated.manifest.app_version,
        components,
        models,
        skipped_count: validated.manifest.skipped.len(),
    })
}

fn extract_component<F: FnMut(OfflinePackProgress)>(
    archive: &mut ZipArchive<File>,
    prepared: &PreparedComponent,
    staging_root: &Path,
    state: &mut ExtractionState<'_, F>,
) -> Result<(), String> {
    let mut buffer = vec![0u8; BUFFER_BYTES];
    let mut digests = HashMap::new();
    for entry in &prepared.manifest.files {
        check_cancel(state.cancel)?;
        let key = format!("components/{}/{}", prepared.spec.id, entry.path).to_lowercase();
        let archive_entry = state.zip_entries.get(&key).ok_or_else(|| {
            "offline-pack-invalid: component entry disappeared from archive".to_owned()
        })?;
        let target = staging_root.join(&entry.path);
        if entry.kind == "directory" {
            fs::create_dir_all(&target).map_err(|error| {
                format!(
                    "offline-pack-destination-error: cannot create component directory: {error}"
                )
            })?;
            continue;
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|error| {
                format!(
                    "offline-pack-destination-error: cannot create component directory: {error}"
                )
            })?;
        }
        let mut source = archive
            .by_index(archive_entry.index)
            .map_err(|error| format!("offline-pack-invalid: cannot open package entry: {error}"))?;
        if source.size() != entry.size_bytes {
            return Err(format!(
                "offline-pack-invalid: package entry size changed: {}",
                entry.path
            ));
        }
        let mut destination = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
            .map_err(|error| {
                format!("offline-pack-destination-error: cannot create component file: {error}")
            })?;
        let mut hasher = Sha256::new();
        let mut written = 0u64;
        loop {
            check_cancel(state.cancel)?;
            let read = source.read(&mut buffer).map_err(|error| {
                format!("offline-pack-integrity: cannot read package entry: {error}")
            })?;
            if read == 0 {
                break;
            }
            written = written
                .checked_add(read as u64)
                .ok_or_else(|| "offline-pack-invalid: extracted file size overflow".to_owned())?;
            if written > entry.size_bytes {
                return Err(format!(
                    "offline-pack-integrity: package entry exceeds its declared size: {}",
                    entry.path
                ));
            }
            hasher.update(&buffer[..read]);
            destination.write_all(&buffer[..read]).map_err(|error| {
                format!("offline-pack-destination-error: cannot write component file: {error}")
            })?;
            state.completed_bytes = state.completed_bytes.saturating_add(read as u64);
            emit_progress(
                state.on_progress,
                state.operation_id,
                "extracting",
                state.completed_bytes,
                state.total_bytes,
                Some(&prepared.spec.id),
            );
        }
        if written != entry.size_bytes {
            return Err(format!(
                "offline-pack-integrity: package entry is truncated: {}",
                entry.path
            ));
        }
        let digest: String = hasher
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        if !entry
            .sha256
            .as_deref()
            .is_some_and(|expected| expected.eq_ignore_ascii_case(&digest))
        {
            return Err(format!(
                "offline-pack-integrity: file checksum mismatch: {}",
                entry.path
            ));
        }
        digests.insert(entry.path.clone(), digest);
    }
    let actual_content = component_content_sha256(
        &prepared.spec.id,
        &prepared.manifest.version,
        &prepared.manifest.variant,
        &prepared.manifest.files,
        &digests,
    );
    if !actual_content.eq_ignore_ascii_case(&prepared.manifest.content_sha256) {
        return Err(format!(
            "offline-pack-integrity: component checksum mismatch: {}",
            prepared.spec.id
        ));
    }
    Ok(())
}

fn create_staging_directory(
    engine_root: &Path,
    component_id: &str,
    operation_id: &str,
) -> Result<(PathBuf, String), String> {
    let safe_operation: String = operation_id
        .chars()
        .filter(|character| character.is_ascii_alphanumeric() || *character == '-')
        .take(32)
        .collect();
    for attempt in 0..1000u32 {
        let name = format!(
            ".staging-offline-{component_id}-{safe_operation}-{}-{}-{attempt}",
            std::process::id(),
            now_unix_ms()
        );
        let path = engine_root.join(&name);
        match fs::create_dir(&path) {
            Ok(()) => return Ok((path, name)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(format!(
                    "offline-pack-destination-error: cannot create staging directory: {error}"
                ))
            }
        }
    }
    Err("offline-pack-destination-error: cannot allocate staging directory".to_owned())
}

fn extract_model_file<F: FnMut(OfflinePackProgress)>(
    archive: &mut ZipArchive<File>,
    model: &OfflinePackManifestModel,
    target: &Path,
    state: &mut ExtractionState<'_, F>,
) -> Result<String, String> {
    let key = format!("models/{}", model.file_name).to_lowercase();
    let archive_entry = state
        .zip_entries
        .get(&key)
        .ok_or_else(|| "offline-pack-invalid: image model disappeared from archive".to_owned())?;
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(|error| {
            format!("offline-pack-destination-error: cannot create model staging: {error}")
        })?;
    }
    let mut source = archive
        .by_index(archive_entry.index)
        .map_err(|error| format!("offline-pack-invalid: cannot open image model: {error}"))?;
    if source.size() != model.size_bytes {
        return Err("offline-pack-invalid: image model size changed".to_owned());
    }
    let mut destination = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(target)
        .map_err(|error| {
            format!("offline-pack-destination-error: cannot create image model: {error}")
        })?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; BUFFER_BYTES];
    let mut written = 0u64;
    loop {
        check_cancel(state.cancel)?;
        let read = source
            .read(&mut buffer)
            .map_err(|error| format!("offline-pack-integrity: cannot read image model: {error}"))?;
        if read == 0 {
            break;
        }
        written = written
            .checked_add(read as u64)
            .ok_or_else(|| "offline-pack-invalid: image model size overflow".to_owned())?;
        if written > model.size_bytes {
            return Err("offline-pack-integrity: image model exceeds its declared size".to_owned());
        }
        hasher.update(&buffer[..read]);
        destination.write_all(&buffer[..read]).map_err(|error| {
            format!("offline-pack-destination-error: cannot write image model: {error}")
        })?;
        state.completed_bytes = state.completed_bytes.saturating_add(read as u64);
        emit_progress(
            state.on_progress,
            state.operation_id,
            "extracting",
            state.completed_bytes,
            state.total_bytes,
            Some(&model.id),
        );
    }
    if written != model.size_bytes {
        return Err("offline-pack-integrity: image model is truncated".to_owned());
    }
    let digest: String = hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    if !digest.eq_ignore_ascii_case(&model.sha256) {
        return Err(format!(
            "offline-pack-integrity: image model checksum mismatch: {}",
            model.id
        ));
    }
    Ok(digest)
}

/// Проверяет каждый файл пакета во временных каталогах и устанавливает
/// компоненты с сохранением предыдущей версии для отката.
pub fn install_offline_pack<F: FnMut(OfflinePackProgress)>(
    storage_root: &Path,
    source: &Path,
    operation_id: &str,
    cancel: &AtomicBool,
    mut on_progress: F,
) -> Result<OfflinePackInstallResult, String> {
    check_cancel(cancel)?;
    let catalog = active_components(storage_root);
    let validated = validate_pack(source, &catalog)?;
    recover_components(storage_root)
        .map_err(|error| format!("offline-pack-destination-error: {error}"))?;
    let states_before = component_states(storage_root);
    let engine_root = storage_root.join("engines");
    fs::create_dir_all(&engine_root).map_err(|error| {
        format!("offline-pack-destination-error: cannot create engines directory: {error}")
    })?;
    let mut archive = ZipArchive::new(
        File::open(source)
            .map_err(|error| format!("offline-pack-invalid: cannot open package: {error}"))?,
    )
    .map_err(|error| format!("offline-pack-invalid: damaged ZIP archive: {error}"))?;
    let mut zip_entries = HashMap::new();
    for entry in &validated.entries {
        if entry.kind != "manifest" {
            zip_entries.insert(entry.relative.to_lowercase(), entry.clone());
        }
    }
    let mut prepared = Vec::new();
    for component in &validated.manifest.components {
        let spec = catalog
            .iter()
            .find(|spec| spec.id == component.id)
            .cloned()
            .ok_or_else(|| format!("offline-pack-invalid: unknown component: {}", component.id))?;
        let size_bytes = component
            .files
            .iter()
            .filter(|entry| entry.kind == "file")
            .map(|entry| entry.size_bytes)
            .sum();
        prepared.push(PreparedComponent {
            spec,
            manifest: component.clone(),
            size_bytes,
        });
    }
    let prepared_models: Vec<(&ImageModelSpec, OfflinePackManifestModel)> = validated
        .manifest
        .models
        .iter()
        .map(|model| {
            let spec = find_image_model(&model.id).expect("validated image model id");
            (spec, model.clone())
        })
        .collect();

    emit_progress(
        &mut on_progress,
        operation_id,
        "extracting",
        0,
        validated.unpacked_size_bytes,
        None,
    );
    let mut staging = Vec::new();
    let model_staging_root = storage_root.join("downloads").join("models");
    let mut model_staging = Vec::new();
    let extraction = (|| -> Result<(), String> {
        let mut extraction_state = ExtractionState {
            zip_entries: &zip_entries,
            operation_id,
            completed_bytes: 0,
            total_bytes: validated.unpacked_size_bytes,
            cancel,
            on_progress: &mut on_progress,
        };
        for item in &prepared {
            let (path, name) = create_staging_directory(&engine_root, &item.spec.id, operation_id)?;
            staging.push((item.spec.id.clone(), path.clone(), name));
            extract_component(&mut archive, item, &path, &mut extraction_state)?;
        }
        if !prepared_models.is_empty() {
            fs::create_dir_all(&model_staging_root).map_err(|error| {
                format!(
                    "offline-pack-destination-error: cannot create model staging directory: {error}"
                )
            })?;
        }
        for (index, (spec, manifest)) in prepared_models.iter().enumerate() {
            let target = model_staging_root.join(format!(
                ".offline-{}-{}-{index}.part",
                std::process::id(),
                now_unix_ms()
            ));
            let digest =
                extract_model_file(&mut archive, manifest, &target, &mut extraction_state)?;
            model_staging.push((spec.id, target, digest));
        }
        Ok(())
    })();
    if let Err(error) = extraction {
        for (_, path, _) in &staging {
            let _ = fs::remove_dir_all(path);
        }
        for (_, path, _) in &model_staging {
            let _ = fs::remove_file(path);
        }
        return Err(error);
    }

    emit_progress(
        &mut on_progress,
        operation_id,
        "activating",
        validated.unpacked_size_bytes,
        validated.unpacked_size_bytes,
        None,
    );
    let mut installed = Vec::new();
    let mut installed_models = Vec::new();
    let mut activated = HashSet::new();
    let mut activated_models = HashSet::new();
    let activation = (|| -> Result<(), String> {
        for (index, item) in prepared.iter().enumerate() {
            check_cancel(cancel)?;
            let state = states_before.iter().find(|state| state.id == item.spec.id);
            let action = if state.is_some_and(|state| state.integrity == "ok") {
                "update"
            } else {
                "install"
            };
            let (_, _, staging_name) = &staging[index];
            let executable = activate_prepared_component(
                storage_root,
                &item.spec,
                &item.manifest.version,
                &item.manifest.variant,
                &item.manifest.content_sha256,
                staging_name,
                action,
            )
            .map_err(|error| format!("offline-pack-activation: {}: {error}", item.spec.id))?;
            activated.insert(index);
            installed.push(OfflinePackInstalledComponent {
                id: item.spec.id.clone(),
                name: item.spec.name.clone(),
                version: item.manifest.version.clone(),
                variant: item.manifest.variant.clone(),
                size_bytes: item.size_bytes,
                path: storage_root
                    .join("engines")
                    .join(&item.spec.id)
                    .to_string_lossy()
                    .to_string(),
                executable: Some(executable.to_string_lossy().to_string()),
            });
        }
        for (index, (spec, manifest)) in prepared_models.iter().enumerate() {
            check_cancel(cancel)?;
            let (_, path, digest) = &model_staging[index];
            let installed_model =
                install_verified_model_file(storage_root, &manifest.id, path, digest).map_err(
                    |error| format!("offline-pack-activation: {}: {error}", manifest.id),
                )?;
            activated_models.insert(index);
            installed_models.push(OfflinePackInstalledModel {
                id: spec.id.to_owned(),
                name: spec.name.to_owned(),
                file_name: manifest.file_name.clone(),
                size_bytes: manifest.size_bytes,
                path: installed_model.path,
            });
        }
        Ok(())
    })();
    for (index, (_, path, _)) in staging.iter().enumerate() {
        if !activated.contains(&index) {
            let _ = fs::remove_dir_all(path);
        }
    }
    for (index, (_, path, _)) in model_staging.iter().enumerate() {
        if !activated_models.contains(&index) {
            let _ = fs::remove_file(path);
        }
    }
    activation?;
    emit_progress(
        &mut on_progress,
        operation_id,
        "finishing",
        validated.unpacked_size_bytes,
        validated.unpacked_size_bytes,
        None,
    );
    Ok(OfflinePackInstallResult {
        components: installed,
        models: installed_models,
        unpacked_size_bytes: validated.unpacked_size_bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::components::{components, manage_component};

    fn install_fixture(
        root: &Path,
        id: &str,
        version: &str,
        variant: &str,
        files: &[(&str, &[u8])],
    ) {
        let spec = components()
            .into_iter()
            .find(|item| item.id == id)
            .expect("component spec");
        let staging_name = format!(".staging-fixture-{id}");
        let staging = root.join("engines").join(&staging_name);
        fs::create_dir_all(&staging).expect("staging directory");
        for (relative, bytes) in files {
            let target = staging.join(relative);
            fs::create_dir_all(target.parent().expect("file parent")).expect("file parent");
            fs::write(target, bytes).expect("fixture file");
        }
        activate_prepared_component(
            root,
            &spec,
            version,
            variant,
            &"a".repeat(64),
            &staging_name,
            "install",
        )
        .expect("activate fixture");
    }

    fn archive_entries(path: &Path) -> Vec<(String, bool, Vec<u8>)> {
        let mut archive =
            ZipArchive::new(File::open(path).expect("open archive")).expect("parse archive");
        let mut entries = Vec::new();
        for index in 0..archive.len() {
            let mut file = archive.by_index(index).expect("archive entry");
            let name = file.name().to_owned();
            let directory = file.is_dir();
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes).expect("read archive entry");
            entries.push((name, directory, bytes));
        }
        entries
    }

    fn write_archive(path: &Path, entries: &[(String, bool, Vec<u8>)]) {
        let mut writer = ZipWriter::new(File::create(path).expect("create archive"));
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        for (name, directory, bytes) in entries {
            if *directory {
                writer
                    .add_directory(name, options)
                    .expect("archive directory");
            } else {
                writer
                    .start_file(name, options)
                    .expect("archive file header");
                writer.write_all(bytes).expect("archive file contents");
            }
        }
        writer.finish().expect("finish archive");
    }

    fn rewrite_manifest(
        source: &Path,
        destination: &Path,
        change: impl FnOnce(&mut serde_json::Value),
    ) {
        let mut entries = archive_entries(source);
        let manifest = entries
            .iter_mut()
            .find(|(name, _, _)| name == MANIFEST_NAME)
            .expect("manifest entry");
        let mut value: serde_json::Value =
            serde_json::from_slice(&manifest.2).expect("parse manifest JSON");
        change(&mut value);
        manifest.2 = serde_json::to_vec_pretty(&value).expect("encode manifest JSON");
        write_archive(destination, &entries);
    }

    fn export_fixture(storage: &Path, destination: &Path) -> OfflinePackExportResult {
        export_component_fixture(storage, "ffmpeg", destination)
    }

    fn export_component_fixture(
        storage: &Path,
        component_id: &str,
        destination: &Path,
    ) -> OfflinePackExportResult {
        export_offline_pack(
            storage,
            &[component_id.to_owned()],
            destination,
            "test-export",
            &AtomicBool::new(false),
            |_| {},
        )
        .expect("export package")
    }

    #[test]
    fn image_model_archive_entries_are_flat_and_catalog_scoped() {
        assert_eq!(
            zip_entry_relative("models/example.safetensors").unwrap(),
            ("models/example.safetensors".to_owned(), "file")
        );
        assert!(zip_entry_relative("models/nested/example.safetensors").is_err());
        assert!(zip_entry_relative("models/../escape.safetensors").is_err());
    }

    #[test]
    fn offline_pack_rejects_an_unknown_image_model() {
        let source_root = tempfile::tempdir().expect("source root");
        let target_root = tempfile::tempdir().expect("target root");
        let output = tempfile::tempdir().expect("output directory");
        install_fixture(
            source_root.path(),
            "ffmpeg",
            "9.0.2",
            "default",
            &[("bin/ffmpeg.exe", b"offline executable")],
        );
        let exported = export_fixture(source_root.path(), &output.path().join("components"));
        let changed = output.path().join("changed.uawpack");
        rewrite_manifest(Path::new(&exported.path), &changed, |manifest| {
            manifest["models"] = serde_json::json!([{
                "id": "unknown-model",
                "file_name": "unknown.safetensors",
                "size_bytes": 1,
                "sha256": "a".repeat(64)
            }]);
        });
        let error = preview_offline_pack(target_root.path(), &changed).unwrap_err();
        assert!(error.contains("unknown image model"));
    }

    #[test]
    fn round_trip_previews_and_installs_component() {
        let source_root = tempfile::tempdir().expect("source root");
        let target_root = tempfile::tempdir().expect("target root");
        let output = tempfile::tempdir().expect("output directory");
        install_fixture(
            source_root.path(),
            "ffmpeg",
            "9.0.2",
            "default",
            &[("bin/ffmpeg.exe", b"offline executable")],
        );
        let requested = output.path().join("components");
        let exported = export_fixture(source_root.path(), &requested);
        assert!(exported.path.ends_with("components.uawpack"));
        assert_eq!(exported.components.len(), 1);
        assert!(valid_sha256(&exported.sha256));
        assert_eq!(
            exported.size_bytes,
            fs::metadata(&exported.path).unwrap().len()
        );

        let preview = preview_offline_pack(target_root.path(), Path::new(&exported.path))
            .expect("preview package");
        assert_eq!(preview.components.len(), 1);
        assert!(!preview.components[0].installed);
        assert_eq!(preview.components[0].version, "9.0.2");

        let installed = install_offline_pack(
            target_root.path(),
            Path::new(&exported.path),
            "test-install",
            &AtomicBool::new(false),
            |_| {},
        )
        .expect("install package");
        assert_eq!(installed.components[0].id, "ffmpeg");
        assert_eq!(
            fs::read(target_root.path().join("engines/ffmpeg/bin/ffmpeg.exe"))
                .expect("installed executable"),
            b"offline executable"
        );
        let state = component_states(target_root.path())
            .into_iter()
            .find(|state| state.id == "ffmpeg")
            .expect("installed state");
        assert!(state.installed);
        assert_eq!(state.integrity, "ok");
        assert_eq!(state.version.as_deref(), Some("9.0.2"));
    }

    #[test]
    fn changed_file_is_rejected_before_activation() {
        let source_root = tempfile::tempdir().expect("source root");
        let target_root = tempfile::tempdir().expect("target root");
        let output = tempfile::tempdir().expect("output directory");
        install_fixture(
            source_root.path(),
            "ffmpeg",
            "9.0.2",
            "default",
            &[("bin/ffmpeg.exe", b"unique executable marker")],
        );
        let exported = export_fixture(source_root.path(), &output.path().join("valid"));
        let mut entries = archive_entries(Path::new(&exported.path));
        let executable = entries
            .iter_mut()
            .find(|(name, _, _)| name.ends_with("/ffmpeg.exe"))
            .expect("executable entry");
        executable.2[0] ^= 0xff;
        let tampered = output.path().join("tampered.uawpack");
        write_archive(&tampered, &entries);

        preview_offline_pack(target_root.path(), &tampered).expect("structural preview");
        let error = install_offline_pack(
            target_root.path(),
            &tampered,
            "test-tampered",
            &AtomicBool::new(false),
            |_| {},
        )
        .expect_err("changed file must fail checksum verification");
        assert!(error.starts_with("offline-pack-integrity:"), "{error}");
        assert!(!target_root.path().join("engines/ffmpeg").exists());
        assert!(fs::read_dir(target_root.path().join("engines"))
            .expect("engines directory")
            .all(|entry| !entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .starts_with(".staging-offline-")));
    }

    #[test]
    fn changed_manifest_content_checksum_is_rejected() {
        let source_root = tempfile::tempdir().expect("source root");
        let target_root = tempfile::tempdir().expect("target root");
        let output = tempfile::tempdir().expect("output directory");
        install_fixture(
            source_root.path(),
            "ffmpeg",
            "9.0.2",
            "default",
            &[("bin/ffmpeg.exe", b"executable")],
        );
        let exported = export_fixture(source_root.path(), &output.path().join("valid"));
        let altered = output.path().join("altered.uawpack");
        rewrite_manifest(Path::new(&exported.path), &altered, |value| {
            value["components"][0]["content_sha256"] = serde_json::Value::String("0".repeat(64));
        });
        let error = install_offline_pack(
            target_root.path(),
            &altered,
            "test-content-checksum",
            &AtomicBool::new(false),
            |_| {},
        )
        .expect_err("component checksum must be verified");
        assert!(error.starts_with("offline-pack-integrity:"), "{error}");
        assert!(!target_root.path().join("engines/ffmpeg").exists());

        let version_only = output.path().join("version-only.uawpack");
        rewrite_manifest(Path::new(&exported.path), &version_only, |value| {
            value["components"][0]["version"] = serde_json::Value::String("9.9.9".to_owned());
        });
        let error = install_offline_pack(
            target_root.path(),
            &version_only,
            "test-version-checksum",
            &AtomicBool::new(false),
            |_| {},
        )
        .expect_err("version must be bound to the component checksum");
        assert!(error.starts_with("offline-pack-integrity:"), "{error}");
    }

    #[test]
    fn extra_duplicate_and_traversal_entries_are_rejected() {
        assert!(validate_relative_path("../outside.txt").is_err());
        let source_root = tempfile::tempdir().expect("source root");
        let output = tempfile::tempdir().expect("output directory");
        install_fixture(
            source_root.path(),
            "ffmpeg",
            "9.0.2",
            "default",
            &[("bin/ffmpeg.exe", b"executable")],
        );
        let exported = export_fixture(source_root.path(), &output.path().join("valid"));
        let base = archive_entries(Path::new(&exported.path));

        let mut extra = base.clone();
        extra.push((
            "components/ffmpeg/extra.txt".to_owned(),
            false,
            b"extra".to_vec(),
        ));
        let extra_path = output.path().join("extra.uawpack");
        write_archive(&extra_path, &extra);
        assert!(preview_offline_pack(source_root.path(), &extra_path)
            .expect_err("extra entry")
            .starts_with("offline-pack-invalid:"));

        let mut duplicate = base.clone();
        let executable = duplicate
            .iter()
            .find(|(name, _, _)| name.ends_with("/ffmpeg.exe"))
            .expect("executable entry")
            .clone();
        duplicate.push((
            executable.0.replace("ffmpeg.exe", "FFMPEG.EXE"),
            executable.1,
            executable.2,
        ));
        let duplicate_path = output.path().join("duplicate.uawpack");
        write_archive(&duplicate_path, &duplicate);
        assert!(preview_offline_pack(source_root.path(), &duplicate_path)
            .expect_err("duplicate entry")
            .starts_with("offline-pack-invalid:"));

        let mut traversal = base;
        traversal.push((
            "components/ffmpeg/../outside.txt".to_owned(),
            false,
            b"outside".to_vec(),
        ));
        let traversal_path = output.path().join("traversal.uawpack");
        write_archive(&traversal_path, &traversal);
        assert!(preview_offline_pack(source_root.path(), &traversal_path)
            .expect_err("traversal entry")
            .starts_with("offline-pack-invalid:"));
    }

    #[test]
    fn export_excludes_caches_models_plugins_and_user_data() {
        let source_root = tempfile::tempdir().expect("source root");
        let output = tempfile::tempdir().expect("output directory");
        install_fixture(
            source_root.path(),
            "comfyui",
            "0.49.0",
            "nvidia",
            &[
                ("python_embeded/python.exe", b"python"),
                ("ComfyUI/main.py", b"main"),
                ("models/checkpoints/large.bin", b"model"),
                ("custom_nodes/my_plugin/__init__.py", b"plugin"),
                ("__pycache__/cached.pyc", b"cache"),
                ("output/result.png", b"result"),
                ("logs/debug.log", b"log"),
                ("temp/cache.tmp", b"tmp"),
                ("user/settings.json", b"settings"),
                ("keep/config.json", b"config"),
            ],
        );
        let exported = export_component_fixture(
            source_root.path(),
            "comfyui",
            &output.path().join("comfyui"),
        );
        assert!(exported.skipped_count >= 6);
        let manifest: serde_json::Value = serde_json::from_slice(
            &archive_entries(Path::new(&exported.path))
                .into_iter()
                .find(|(name, _, _)| name == MANIFEST_NAME)
                .expect("manifest")
                .2,
        )
        .expect("manifest JSON");
        let paths: Vec<&str> = manifest["components"][0]["files"]
            .as_array()
            .expect("files")
            .iter()
            .map(|entry| entry["path"].as_str().expect("path"))
            .collect();
        assert!(paths.contains(&"python_embeded/python.exe"));
        assert!(paths.contains(&"keep/config.json"));
        for path in &paths {
            let lower = path.to_ascii_lowercase();
            assert!(![
                "models/",
                "custom_nodes/",
                "__pycache__/",
                "output/",
                "logs/",
                "temp/",
                "user/"
            ]
            .iter()
            .any(|prefix| lower.starts_with(prefix)));
        }
        let skipped: Vec<&str> = manifest["skipped"]
            .as_array()
            .expect("skipped")
            .iter()
            .map(|entry| entry.as_str().expect("skipped path"))
            .collect();
        assert!(skipped.contains(&"comfyui/models"));
        assert!(skipped.contains(&"comfyui/custom_nodes"));
    }

    #[test]
    fn cancellation_removes_partial_files_and_preserves_installations() {
        let source_root = tempfile::tempdir().expect("source root");
        let target_root = tempfile::tempdir().expect("target root");
        let output = tempfile::tempdir().expect("output directory");
        install_fixture(
            source_root.path(),
            "ffmpeg",
            "9.0.2",
            "default",
            &[("bin/ffmpeg.exe", &vec![b'n'; BUFFER_BYTES + 128])],
        );
        let destination = output.path().join("cancelled.uawpack");
        fs::write(&destination, b"existing").expect("existing destination");
        let export_cancel = AtomicBool::new(false);
        let error = export_offline_pack(
            source_root.path(),
            &["ffmpeg".to_owned()],
            &destination,
            "test-cancel-export",
            &export_cancel,
            |progress| {
                if progress.stage == "packing" && progress.completed_bytes > 0 {
                    export_cancel.store(true, Ordering::SeqCst);
                }
            },
        )
        .expect_err("cancelled export");
        assert!(error.starts_with(CANCELLED_PREFIX), "{error}");
        assert_eq!(
            fs::read(&destination).expect("existing destination"),
            b"existing"
        );
        assert!(fs::read_dir(output.path())
            .expect("output directory")
            .all(|entry| !entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .contains(".part-")));

        install_fixture(
            target_root.path(),
            "ffmpeg",
            "9.0.2",
            "default",
            &[("bin/ffmpeg.exe", b"working old version")],
        );
        let valid = export_fixture(source_root.path(), &output.path().join("valid"));
        let install_cancel = AtomicBool::new(false);
        let error = install_offline_pack(
            target_root.path(),
            Path::new(&valid.path),
            "test-cancel-install",
            &install_cancel,
            |progress| {
                if progress.stage == "extracting" && progress.completed_bytes > 0 {
                    install_cancel.store(true, Ordering::SeqCst);
                }
            },
        )
        .expect_err("cancelled install");
        assert!(error.starts_with(CANCELLED_PREFIX), "{error}");
        assert_eq!(
            fs::read(target_root.path().join("engines/ffmpeg/bin/ffmpeg.exe"))
                .expect("working executable"),
            b"working old version"
        );
        assert!(fs::read_dir(target_root.path().join("engines"))
            .expect("engines directory")
            .all(|entry| !entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .starts_with(".staging-offline-")));
    }

    #[test]
    fn offline_update_keeps_previous_version_for_rollback() {
        let source_root = tempfile::tempdir().expect("source root");
        let target_root = tempfile::tempdir().expect("target root");
        let output = tempfile::tempdir().expect("output directory");
        install_fixture(
            source_root.path(),
            "ffmpeg",
            "9.0.3",
            "default",
            &[("bin/ffmpeg.exe", b"new offline version")],
        );
        install_fixture(
            target_root.path(),
            "ffmpeg",
            "9.0.2",
            "default",
            &[("bin/ffmpeg.exe", b"previous version")],
        );
        let exported = export_fixture(source_root.path(), &output.path().join("update"));
        let update = output.path().join("update-903.uawpack");
        rewrite_manifest(Path::new(&exported.path), &update, |value| {
            value["components"][0]["version"] = serde_json::Value::String("9.0.3".to_owned());
            let files: Vec<OfflinePackManifestEntry> =
                serde_json::from_value(value["components"][0]["files"].clone())
                    .expect("manifest files");
            let digests = files
                .iter()
                .filter_map(|entry| {
                    entry
                        .sha256
                        .clone()
                        .map(|digest| (entry.path.clone(), digest))
                })
                .collect();
            value["components"][0]["content_sha256"] = serde_json::Value::String(
                component_content_sha256("ffmpeg", "9.0.3", "default", &files, &digests),
            );
        });
        install_offline_pack(
            target_root.path(),
            &update,
            "test-update",
            &AtomicBool::new(false),
            |_| {},
        )
        .expect("offline update");
        let state = component_states(target_root.path())
            .into_iter()
            .find(|state| state.id == "ffmpeg")
            .expect("updated state");
        assert_eq!(state.version.as_deref(), Some("9.0.3"));
        assert!(state.rollback_available);
        assert_eq!(state.previous_version.as_deref(), Some("9.0.2"));
        manage_component(target_root.path(), "ffmpeg", None, "rollback", |_| {})
            .expect("rollback offline update");
        assert_eq!(
            fs::read(target_root.path().join("engines/ffmpeg/bin/ffmpeg.exe"))
                .expect("rolled back executable"),
            b"previous version"
        );
    }

    #[test]
    fn untracked_installation_must_be_reinstalled_before_export() {
        let root = tempfile::tempdir().expect("root");
        let output = tempfile::tempdir().expect("output directory");
        let executable = root.path().join("engines/ffmpeg/bin/ffmpeg.exe");
        fs::create_dir_all(executable.parent().expect("parent")).expect("component directory");
        fs::write(&executable, b"untracked").expect("untracked executable");
        let error = export_offline_pack(
            root.path(),
            &["ffmpeg".to_owned()],
            &output.path().join("blocked"),
            "test-untracked",
            &AtomicBool::new(false),
            |_| {},
        )
        .expect_err("untracked component must not be exported");
        assert!(
            error.starts_with("offline-pack-component-untracked:"),
            "{error}"
        );
    }
}
