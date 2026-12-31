//! Перенос корня данных UAW в другую папку с проверкой контрольных сумм,
//! журналом и откатом.
//!
//! Перенос выполняется в работающем UAW: копируется каждая запись корня,
//! база данных снимается через VACUUM INTO, записанные файлы перечитываются
//! и сверяются по SHA-256. Пока копия не подтверждена, старая папка не
//! изменяется. После успешной проверки выбор новой папки сохраняется в
//! bootstrap-конфиге, а при следующем запуске UAW из новой папки старые
//! записи удаляются. Откат запускает такой же перенос в обратную сторону и
//! восстанавливает прежний выбор папки данных.

use crate::storage_location::{
    looks_like_data_root, looks_like_data_root_without_bootstrap_config, plain_path,
    save_storage_root_override_at, saved_storage_root, validate_storage_directory, StorageLocation,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Имя файла журнала рядом с bootstrap-конфигом UAW.
pub const MIGRATION_JOURNAL_FILE: &str = "storage-migration.json";

pub const PHASE_MIGRATING: &str = "migrating";
pub const PHASE_AWAITING_RESTART: &str = "awaiting_restart";
pub const PHASE_COMPLETED: &str = "completed";
pub const PHASE_ROLLBACK_AWAITING_RESTART: &str = "rollback_awaiting_restart";
pub const PHASE_ROLLED_BACK: &str = "rolled_back";
pub const PHASE_FAILED: &str = "failed";

pub const DIRECTION_MOVE: &str = "move";
pub const DIRECTION_ROLLBACK: &str = "rollback";

/// Записи корня данных, которые UAW создаёт сам. Нужны, когда корень
/// совпадает с папкой программы: файлы самой программы переносить нельзя.
pub const DATA_ENTRIES: &[&str] = &[
    "artifacts",
    "backups",
    "cache",
    "catalog",
    "component-rollback",
    "component-state",
    "config",
    "data",
    "documents",
    "downloads",
    "engine-data",
    "engines",
    "logs",
    "media",
    "metadata",
    "pc",
    "projects",
    "restore",
    "runtime",
    "sandbox-tmp",
];

const PART_SUFFIX: &str = ".uaw-migrate-part";
const SQLITE_EPHEMERAL: &[&str] = &["uaw.db-wal", "uaw.db-shm", "uaw.db-journal"];
const FREE_SPACE_MARGIN_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MigrationEntry {
    pub name: String,
    pub is_dir: bool,
    pub bytes: u64,
    pub files: u64,
    #[serde(default)]
    pub done: bool,
    #[serde(default)]
    pub cleaned: bool,
    /// Запись старого корня, которая не копируется, потому что в папке
    /// программы уже есть собственный bootstrap-конфиг. После перезапуска
    /// она всё равно удаляется из старого корня как перенесённая.
    #[serde(default)]
    pub skip_copy: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OllamaMigration {
    pub source: String,
    pub target: String,
    pub bytes: u64,
    pub files: u64,
    /// pending | copied | skipped_running | moved | absent
    #[serde(default)]
    pub state: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MigrationJournal {
    pub schema: u32,
    pub direction: String,
    pub phase: String,
    pub source_root: String,
    pub target_root: String,
    pub previous_manual_root: Option<String>,
    pub target_preexisted: bool,
    pub created_at_unix_ms: u64,
    pub updated_at_unix_ms: u64,
    pub total_bytes: u64,
    pub total_files: u64,
    pub copied_bytes: u64,
    pub copied_files: u64,
    pub entries: Vec<MigrationEntry>,
    #[serde(default)]
    pub ollama: Option<OllamaMigration>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub cleanup_errors: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MigrationProgress {
    pub phase: String,
    pub current: String,
    pub copied_bytes: u64,
    pub total_bytes: u64,
    pub copied_files: u64,
    pub total_files: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct MigrationPlan {
    pub source_root: String,
    pub target_root: String,
    pub possible: bool,
    pub reasons: Vec<String>,
    pub entries: Vec<MigrationEntry>,
    pub total_bytes: u64,
    pub total_files: u64,
    pub free_bytes: Option<u64>,
    pub target_not_empty: bool,
    pub target_has_data: bool,
    pub ollama_source: String,
    pub ollama_target: String,
    pub ollama_bytes: u64,
    pub ollama_files: u64,
    pub ollama_present: bool,
    pub ollama_running: bool,
    pub program_dir: String,
    pub default_target: String,
}

/// Папка моделей Ollama внутри корня данных UAW.
pub fn ollama_models_dir(root: &Path) -> PathBuf {
    root.join("engine-data").join("ollama").join("models")
}

/// Прежняя папка моделей Ollama (%USERPROFILE%\.ollama\models), если она есть.
pub fn ollama_models_source() -> Option<PathBuf> {
    let profile = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"))?;
    let candidate = PathBuf::from(profile).join(".ollama").join("models");
    candidate.is_dir().then_some(candidate)
}

pub fn journal_for(settings_file: &Path) -> PathBuf {
    settings_file
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(MIGRATION_JOURNAL_FILE)
}

pub fn read_journal_at(path: &Path) -> Option<MigrationJournal> {
    let bytes = fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

pub fn write_journal_at(path: &Path, journal: &MigrationJournal) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| {
            format!(
                "Не удалось создать каталог журнала переноса «{}»: {error}",
                parent.display()
            )
        })?;
    }
    let mut bytes = serde_json::to_vec_pretty(journal).map_err(|error| error.to_string())?;
    bytes.push(b'\n');
    let temporary = path.with_extension("json.tmp");
    fs::write(&temporary, &bytes).map_err(|error| {
        format!(
            "Не удалось записать журнал переноса «{}»: {error}",
            path.display()
        )
    })?;
    fs::rename(&temporary, path).map_err(|error| {
        let _ = fs::remove_file(&temporary);
        format!(
            "Не удалось сохранить журнал переноса «{}»: {error}",
            path.display()
        )
    })
}

pub fn status(location: &StorageLocation) -> Option<MigrationJournal> {
    read_journal_at(&journal_for(&location.settings_file))
}

/// Удаляет журнал завершённого или неудачного переноса.
pub fn dismiss(location: &StorageLocation) -> Result<(), String> {
    let path = journal_for(&location.settings_file);
    let Some(journal) = read_journal_at(&path) else {
        return Ok(());
    };
    if matches!(
        journal.phase.as_str(),
        PHASE_MIGRATING | PHASE_AWAITING_RESTART | PHASE_ROLLBACK_AWAITING_RESTART
    ) {
        return Err("Нельзя закрыть сообщение, пока перенос не завершён.".to_owned());
    }
    fs::remove_file(&path).map_err(|error| format!("Не удалось удалить журнал переноса: {error}"))
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

fn normalize_compare(path: &Path) -> String {
    plain_path(path)
        .trim_end_matches(['\\', '/'])
        .replace('/', "\\")
        .to_ascii_lowercase()
}

fn same_path(left: &Path, right: &Path) -> bool {
    match (fs::canonicalize(left), fs::canonicalize(right)) {
        (Ok(left), Ok(right)) => normalize_compare(&left) == normalize_compare(&right),
        _ => normalize_compare(left) == normalize_compare(right),
    }
}

fn is_within(child: &Path, parent: &Path) -> bool {
    let child = normalize_compare(child);
    let parent = normalize_compare(parent);
    if parent.is_empty() || child == parent {
        return false;
    }
    child.starts_with(&format!("{parent}\\")) || child.starts_with(&format!("{parent}/"))
}

#[cfg(windows)]
fn is_reparse(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    metadata.file_attributes() & 0x400 != 0
}

#[cfg(not(windows))]
fn is_reparse(metadata: &fs::Metadata) -> bool {
    metadata.file_type().is_symlink()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file = File::open(path)
        .map_err(|error| format!("Не удалось открыть «{}»: {error}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| format!("Не удалось прочитать «{}»: {error}", path.display()))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex(&hasher.finalize()))
}

fn tree_stats(path: &Path) -> (u64, u64) {
    let mut bytes = 0u64;
    let mut files = 0u64;
    let mut pending = vec![path.to_path_buf()];
    while let Some(current) = pending.pop() {
        let Ok(metadata) = fs::symlink_metadata(&current) else {
            continue;
        };
        if is_reparse(&metadata) {
            continue;
        }
        if metadata.is_dir() {
            if let Ok(entries) = fs::read_dir(&current) {
                pending.extend(entries.flatten().map(|entry| entry.path()));
            }
        } else {
            bytes = bytes.saturating_add(metadata.len());
            files += 1;
        }
    }
    (bytes, files)
}

fn existing_ancestor(path: &Path) -> PathBuf {
    let mut current = path.to_path_buf();
    while !current.exists() {
        match current.parent() {
            Some(parent) if parent != current => current = parent.to_path_buf(),
            _ => break,
        }
    }
    current
}

fn collect_entries(source_root: &Path, program_dir: &Path) -> Vec<MigrationEntry> {
    let portable = same_path(source_root, program_dir);
    let Ok(read) = fs::read_dir(source_root) else {
        return Vec::new();
    };
    let mut entries = Vec::new();
    for item in read.flatten() {
        let name = item.file_name().to_string_lossy().to_string();
        if portable && (name == "config" || !DATA_ENTRIES.contains(&name.as_str())) {
            continue;
        }
        if name.starts_with(".uaw-migrate") {
            continue;
        }
        let path = item.path();
        let Ok(metadata) = fs::symlink_metadata(&path) else {
            continue;
        };
        if is_reparse(&metadata) {
            continue;
        }
        let (bytes, files) = if metadata.is_dir() {
            tree_stats(&path)
        } else {
            (metadata.len(), 1)
        };
        entries.push(MigrationEntry {
            name,
            is_dir: metadata.is_dir(),
            bytes,
            files,
            done: false,
            cleaned: false,
            skip_copy: false,
        });
    }
    entries.sort_by(|left, right| {
        right
            .bytes
            .cmp(&left.bytes)
            .then_with(|| left.name.cmp(&right.name))
    });
    entries
}

/// Разрешает перенос в уже существующую папку программы, если в ней нет
/// данных UAW и переносимые записи не сталкиваются с посторонними файлами.
/// Собственный bootstrap-конфиг программы сохраняется, а его старая копия
/// в источнике после успешного перезапуска только удаляется.
fn merge_into_program_directory(
    program_dir: &Path,
    source_root: &Path,
    target_root: &Path,
    entries: &mut [MigrationEntry],
) -> Option<String> {
    if !same_path(target_root, program_dir)
        || same_path(source_root, program_dir)
        || !target_root.is_dir()
    {
        return Some(
            "В выбранной папке уже есть файлы. Перенос возможен только в новую или пустую папку."
                .to_owned(),
        );
    }
    if looks_like_data_root_without_bootstrap_config(target_root) {
        return Some(
            "В папке программы уже есть данные UAW. Выберите новую или пустую папку.".to_owned(),
        );
    }
    for entry in entries {
        let destination = target_root.join(&entry.name);
        if !destination.exists() {
            continue;
        }
        if entry.name == "config" {
            entry.skip_copy = true;
            entry.done = true;
            entry.bytes = 0;
            entry.files = 0;
            continue;
        }
        return Some(format!(
            "В папке программы уже есть объект «{}». Выберите новую или пустую папку.",
            entry.name
        ));
    }
    None
}

fn plan_between(
    program_dir: &Path,
    source_root: &Path,
    target_root: &Path,
    ollama: Option<&Path>,
) -> (Vec<String>, Vec<MigrationEntry>, bool, bool) {
    let mut reasons = Vec::new();
    if same_path(source_root, target_root) {
        reasons.push("Выбранная папка совпадает с текущей папкой данных.".to_owned());
    }
    if is_within(target_root, source_root) {
        reasons.push("Нельзя выбрать папку внутри текущей папки данных.".to_owned());
    }
    if is_within(source_root, target_root) {
        reasons.push(
            "Выбранная папка содержит текущую папку данных. Укажите отдельную папку.".to_owned(),
        );
    }
    let target_is_file = target_root.exists() && !target_root.is_dir();
    if target_is_file {
        reasons.push(format!(
            "Путь «{}» указывает на файл. Выберите папку.",
            target_root.display()
        ));
    }
    let target_not_empty = !target_is_file
        && target_root.is_dir()
        && fs::read_dir(target_root).is_ok_and(|mut entries| entries.next().is_some());
    let mut entries = collect_entries(source_root, program_dir);
    if target_not_empty {
        if let Some(reason) =
            merge_into_program_directory(program_dir, source_root, target_root, &mut entries)
        {
            reasons.push(reason);
        }
    }
    if entries.is_empty() && ollama.is_none() {
        reasons.push("В текущей папке данных нет данных для переноса.".to_owned());
    }
    (reasons, entries, target_not_empty, target_is_file)
}

/// План переноса из активной папки данных в новую.
pub fn plan_migration(
    location: &StorageLocation,
    target_root: &Path,
    ollama_models: Option<&Path>,
    ollama_running: bool,
) -> MigrationPlan {
    let program_dir = location.program_dir.as_path();
    let source_root = location.root.as_path();
    let (reasons, entries, target_not_empty, target_is_file) =
        plan_between(program_dir, source_root, target_root, ollama_models);
    let total_bytes: u64 = entries.iter().map(|entry| entry.bytes).sum();
    let total_files: u64 = entries.iter().map(|entry| entry.files).sum();
    let (ollama_bytes, ollama_files) = ollama_models.map(tree_stats).unwrap_or((0, 0));
    let free_bytes = if target_is_file {
        None
    } else {
        crate::installer::free_disk_bytes(&existing_ancestor(target_root))
    };
    let needed = total_bytes.saturating_add(ollama_bytes);
    let mut reasons = reasons;
    if let Some(available) = free_bytes {
        if available < needed.saturating_add(FREE_SPACE_MARGIN_BYTES) {
            reasons.push(format!(
                "Недостаточно места в новой папке: нужно {}, свободно {}.",
                crate::installer::format_bytes_ru(needed),
                crate::installer::format_bytes_ru(available)
            ));
        }
    }
    let ollama_target = ollama_models_dir(target_root);
    MigrationPlan {
        source_root: plain_path(source_root),
        target_root: plain_path(target_root),
        possible: reasons.is_empty(),
        reasons,
        entries,
        total_bytes,
        total_files,
        free_bytes,
        target_not_empty,
        target_has_data: if same_path(target_root, program_dir) {
            looks_like_data_root_without_bootstrap_config(target_root)
        } else {
            looks_like_data_root(target_root)
        },
        ollama_source: ollama_models.map(plain_path).unwrap_or_default(),
        ollama_target: plain_path(&ollama_target),
        ollama_bytes,
        ollama_files,
        ollama_present: ollama_models.is_some(),
        ollama_running,
        program_dir: plain_path(program_dir),
        default_target: String::new(),
    }
}

fn partial_path(destination: &Path) -> PathBuf {
    let name = destination
        .file_name()
        .map(|value| value.to_string_lossy().to_string())
        .unwrap_or_default();
    destination.with_file_name(format!("{name}{PART_SUFFIX}"))
}

struct CopyContext<'a> {
    total_bytes: u64,
    total_files: u64,
    copied_bytes: u64,
    copied_files: u64,
    last_emit: Instant,
    progress: &'a mut dyn FnMut(&MigrationProgress),
}

impl CopyContext<'_> {
    fn emit(&mut self, phase: &str, current: &str, force: bool) {
        let now = Instant::now();
        if !force && now.duration_since(self.last_emit) < Duration::from_millis(200) {
            return;
        }
        self.last_emit = now;
        (self.progress)(&MigrationProgress {
            phase: phase.to_owned(),
            current: current.to_owned(),
            copied_bytes: self.copied_bytes,
            total_bytes: self.total_bytes,
            copied_files: self.copied_files,
            total_files: self.total_files,
        });
    }
}

fn copy_file_verified(src: &Path, dst: &Path, ctx: &mut CopyContext) -> Result<(), String> {
    let src_meta = fs::symlink_metadata(src)
        .map_err(|error| format!("Не удалось прочитать «{}»: {error}", src.display()))?;
    if is_reparse(&src_meta) || !src_meta.is_file() {
        return Ok(());
    }
    let size = src_meta.len();
    let display = plain_path(src);
    if dst.exists() {
        let dst_meta = fs::metadata(dst)
            .map_err(|error| format!("Не удалось прочитать «{}»: {error}", dst.display()))?;
        if dst_meta.is_file() && dst_meta.len() == size && sha256_file(dst)? == sha256_file(src)? {
            ctx.copied_bytes = ctx.copied_bytes.saturating_add(size);
            ctx.copied_files += 1;
            ctx.emit("copying", &display, false);
            return Ok(());
        }
        return Err(format!(
            "В новой папке уже есть файл с другим содержимым: {}",
            plain_path(dst)
        ));
    }
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent).map_err(|error| {
            format!("Не удалось создать каталог «{}»: {error}", parent.display())
        })?;
    }
    let part = partial_path(dst);
    if part.exists() {
        let _ = fs::remove_file(&part);
    }
    let mut input = File::open(src)
        .map_err(|error| format!("Не удалось открыть «{}»: {error}", src.display()))?;
    let mut output = File::create(&part)
        .map_err(|error| format!("Не удалось создать «{}»: {error}", part.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    loop {
        let read = input
            .read(&mut buffer)
            .map_err(|error| format!("Не удалось прочитать «{}»: {error}", src.display()))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        output
            .write_all(&buffer[..read])
            .map_err(|error| format!("Не удалось записать «{}»: {error}", part.display()))?;
        ctx.copied_bytes = ctx.copied_bytes.saturating_add(read as u64);
        ctx.emit("copying", &display, false);
    }
    output
        .flush()
        .map_err(|error| format!("Не удалось записать «{}»: {error}", part.display()))?;
    drop(output);
    drop(input);
    let expected = hex(&hasher.finalize());
    let actual = sha256_file(&part)?;
    if expected != actual {
        let _ = fs::remove_file(&part);
        return Err(format!(
            "Контрольная сумма не совпала после копирования «{}». Файл в новой папке удалён.",
            display
        ));
    }
    if dst.exists() {
        let _ = fs::remove_file(&part);
        return Err(format!(
            "В новой папке уже есть файл с тем же именем: {}",
            plain_path(dst)
        ));
    }
    fs::rename(&part, dst).map_err(|error| {
        format!(
            "Не удалось переименовать «{}» в «{}»: {error}",
            part.display(),
            dst.display()
        )
    })?;
    if let Ok(time) = src_meta.modified() {
        if let Ok(file) = File::options().write(true).open(dst) {
            let _ = file.set_modified(time);
        }
    }
    ctx.copied_files += 1;
    ctx.emit("copying", &display, false);
    Ok(())
}

fn copy_tree_verified(src: &Path, dst: &Path, ctx: &mut CopyContext) -> Result<(), String> {
    let metadata = fs::symlink_metadata(src)
        .map_err(|error| format!("Не удалось прочитать «{}»: {error}", src.display()))?;
    if is_reparse(&metadata) {
        return Ok(());
    }
    if metadata.is_file() {
        return copy_file_verified(src, dst, ctx);
    }
    if !metadata.is_dir() {
        return Ok(());
    }
    fs::create_dir_all(dst)
        .map_err(|error| format!("Не удалось создать каталог «{}»: {error}", dst.display()))?;
    let mut children: Vec<PathBuf> = fs::read_dir(src)
        .map_err(|error| format!("Не удалось прочитать каталог «{}»: {error}", src.display()))?
        .flatten()
        .map(|entry| entry.path())
        .collect();
    children.sort();
    for child in children {
        let Some(name) = child.file_name() else {
            continue;
        };
        copy_tree_verified(&child, &dst.join(name), ctx)?;
    }
    Ok(())
}

fn snapshot_sqlite(src_db: &Path, dst_db: &Path, ctx: &mut CopyContext) -> Result<(), String> {
    let part = partial_path(dst_db);
    if part.exists() {
        let _ = fs::remove_file(&part);
    }
    if let Some(parent) = dst_db.parent() {
        fs::create_dir_all(parent).map_err(|error| {
            format!("Не удалось создать каталог «{}»: {error}", parent.display())
        })?;
    }
    let connection = rusqlite::Connection::open(src_db).map_err(|error| {
        format!(
            "Не удалось открыть базу данных «{}»: {error}",
            src_db.display()
        )
    })?;
    let part_text = plain_path(&part);
    connection
        .execute("VACUUM INTO ?1", rusqlite::params![part_text])
        .map_err(|error| format!("Не удалось снять копию базы данных: {error}"))?;
    drop(connection);
    let check: String = {
        let snapshot = rusqlite::Connection::open_with_flags(
            &part,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .map_err(|error| format!("Не удалось проверить копию базы данных: {error}"))?;
        snapshot
            .query_row("PRAGMA quick_check", [], |row| row.get(0))
            .map_err(|error| format!("Не удалось проверить копию базы данных: {error}"))?
    };
    if check != "ok" {
        let _ = fs::remove_file(&part);
        return Err(format!("Копия базы данных повреждена: {check}"));
    }
    if dst_db.exists() {
        let _ = fs::remove_file(dst_db);
    }
    fs::rename(&part, dst_db).map_err(|error| {
        format!(
            "Не удалось сохранить копию базы данных «{}»: {error}",
            dst_db.display()
        )
    })?;
    let size = fs::metadata(dst_db).map(|meta| meta.len()).unwrap_or(0);
    ctx.copied_bytes = ctx.copied_bytes.saturating_add(size);
    ctx.copied_files += 1;
    ctx.emit("copying", &plain_path(dst_db), false);
    Ok(())
}

fn copy_entry_verified(src: &Path, dst: &Path, ctx: &mut CopyContext) -> Result<(), String> {
    let name = src
        .file_name()
        .map(|value| value.to_string_lossy().to_string())
        .unwrap_or_default();
    if name != "metadata" || !src.is_dir() {
        return copy_tree_verified(src, dst, ctx);
    }
    fs::create_dir_all(dst)
        .map_err(|error| format!("Не удалось создать каталог «{}»: {error}", dst.display()))?;
    let mut children: Vec<PathBuf> = fs::read_dir(src)
        .map_err(|error| format!("Не удалось прочитать каталог «{}»: {error}", src.display()))?
        .flatten()
        .map(|entry| entry.path())
        .collect();
    children.sort();
    for child in children {
        let Some(child_name) = child
            .file_name()
            .map(|value| value.to_string_lossy().to_string())
        else {
            continue;
        };
        if SQLITE_EPHEMERAL.contains(&child_name.as_str()) {
            continue;
        }
        if child_name == "uaw.db" && child.is_file() {
            snapshot_sqlite(&child, &dst.join("uaw.db"), ctx)?;
            continue;
        }
        copy_tree_verified(&child, &dst.join(&child_name), ctx)?;
    }
    Ok(())
}

fn cleanup_target_root(
    target_root: &Path,
    preexisted: bool,
    journal: &MigrationJournal,
    program_dir: &Path,
) -> Vec<String> {
    let mut errors = Vec::new();
    if !target_root.exists() {
        return errors;
    }
    if preexisted && same_path(target_root, program_dir) {
        // В папке программы уже лежат исполняемые файлы. После ошибки
        // удаляем только записи, которые создал этот перенос: план не
        // разрешает слияние с уже существующими одноимёнными данными.
        for entry in &journal.entries {
            if entry.skip_copy {
                continue;
            }
            let path = target_root.join(&entry.name);
            if !path.exists() {
                continue;
            }
            let result = if path.is_dir() {
                fs::remove_dir_all(&path)
            } else {
                fs::remove_file(&path)
            };
            if let Err(error) = result {
                errors.push(format!(
                    "Не удалось удалить частичную копию «{}»: {error}",
                    plain_path(&path)
                ));
            }
        }
        return errors;
    }
    if !preexisted {
        if let Err(error) = fs::remove_dir_all(target_root) {
            errors.push(format!(
                "Не удалось удалить частичную копию «{}»: {error}",
                target_root.display()
            ));
        }
        return errors;
    }
    let Ok(read) = fs::read_dir(target_root) else {
        errors.push(format!(
            "Не удалось прочитать «{}» для очистки.",
            target_root.display()
        ));
        return errors;
    };
    for entry in read.flatten() {
        let path = entry.path();
        let result = if path.is_dir() {
            fs::remove_dir_all(&path)
        } else {
            fs::remove_file(&path)
        };
        if let Err(error) = result {
            errors.push(format!(
                "Не удалось удалить «{}»: {error}",
                plain_path(&path)
            ));
        }
    }
    errors
}

fn emit_progress(
    progress: &mut dyn FnMut(&MigrationProgress),
    journal: &MigrationJournal,
    phase: &str,
    current: &str,
) {
    progress(&MigrationProgress {
        phase: phase.to_owned(),
        current: current.to_owned(),
        copied_bytes: journal.copied_bytes,
        total_bytes: journal.total_bytes,
        copied_files: journal.copied_files,
        total_files: journal.total_files,
    });
}

/// Удаляет скопированные записи из старой папки после запуска из новой.
fn cleanup_source(journal: &mut MigrationJournal, program_dir: &Path) -> Vec<String> {
    let source_root = PathBuf::from(&journal.source_root);
    let mut errors = Vec::new();
    for entry in journal.entries.iter_mut() {
        if entry.cleaned {
            continue;
        }
        let path = source_root.join(&entry.name);
        if !path.exists() {
            entry.cleaned = true;
            continue;
        }
        let result = if path.is_dir() {
            fs::remove_dir_all(&path)
        } else {
            fs::remove_file(&path)
        };
        match result {
            Ok(()) => entry.cleaned = true,
            Err(error) => errors.push(format!(
                "Не удалось удалить «{}»: {error}",
                plain_path(&path)
            )),
        }
    }
    if let Some(ollama) = journal.ollama.as_mut() {
        if ollama.state == "copied" {
            let source = PathBuf::from(&ollama.source);
            if source.exists() {
                match fs::remove_dir_all(&source) {
                    Ok(()) => ollama.state = "moved".to_owned(),
                    Err(error) => errors.push(format!(
                        "Не удалось удалить прежнюю папку моделей Ollama «{}»: {error}",
                        plain_path(&source)
                    )),
                }
            } else {
                ollama.state = "moved".to_owned();
            }
        }
    }
    // Освободившаяся папка данных удаляется целиком, если она пуста и не
    // является папкой программы.
    if errors.is_empty() && source_root.is_dir() && !same_path(&source_root, program_dir) {
        let _ = fs::remove_dir(&source_root);
    }
    errors
}

#[allow(clippy::too_many_arguments)]
fn build_journal(
    direction: &str,
    phase: &str,
    source_root: &Path,
    target_root: &Path,
    previous_manual_root: Option<&Path>,
    target_preexisted: bool,
    entries: &[MigrationEntry],
    ollama: Option<OllamaMigration>,
) -> MigrationJournal {
    let now = now_ms();
    let total_bytes: u64 = entries.iter().map(|entry| entry.bytes).sum::<u64>()
        + ollama.as_ref().map(|record| record.bytes).unwrap_or(0);
    let total_files: u64 = entries.iter().map(|entry| entry.files).sum::<u64>()
        + ollama.as_ref().map(|record| record.files).unwrap_or(0);
    MigrationJournal {
        schema: 1,
        direction: direction.to_owned(),
        phase: phase.to_owned(),
        source_root: plain_path(source_root),
        target_root: plain_path(target_root),
        previous_manual_root: previous_manual_root.map(plain_path),
        target_preexisted,
        created_at_unix_ms: now,
        updated_at_unix_ms: now,
        total_bytes,
        total_files,
        copied_bytes: 0,
        copied_files: 0,
        entries: entries.to_vec(),
        ollama,
        error: None,
        cleanup_errors: Vec::new(),
    }
}

fn run_copy(
    journal: &mut MigrationJournal,
    journal_path: &Path,
    ollama_copy: bool,
    progress: &mut dyn FnMut(&MigrationProgress),
) -> Result<(), String> {
    let mut ctx = CopyContext {
        total_bytes: journal.total_bytes,
        total_files: journal.total_files,
        copied_bytes: journal.copied_bytes,
        copied_files: journal.copied_files,
        last_emit: Instant::now() - Duration::from_secs(1),
        progress,
    };
    let source_root = PathBuf::from(&journal.source_root);
    let target_root = PathBuf::from(&journal.target_root);
    for index in 0..journal.entries.len() {
        let entry = journal.entries[index].clone();
        if entry.skip_copy || entry.done {
            continue;
        }
        let src = source_root.join(&entry.name);
        let dst = target_root.join(&entry.name);
        ctx.emit("copying", &entry.name, true);
        copy_entry_verified(&src, &dst, &mut ctx)?;
        journal.entries[index].done = true;
        journal.copied_bytes = ctx.copied_bytes;
        journal.copied_files = ctx.copied_files;
        journal.updated_at_unix_ms = now_ms();
        write_journal_at(journal_path, journal)?;
        ctx.emit("copying", &entry.name, true);
    }
    if ollama_copy {
        if let Some(ollama) = journal.ollama.as_mut() {
            if ollama.state == "pending" {
                let src = PathBuf::from(&ollama.source);
                let dst = PathBuf::from(&ollama.target);
                ctx.emit("ollama", &ollama.source, true);
                copy_tree_verified(&src, &dst, &mut ctx)?;
                ollama.state = "copied".to_owned();
                journal.copied_bytes = ctx.copied_bytes;
                journal.copied_files = ctx.copied_files;
                journal.updated_at_unix_ms = now_ms();
                write_journal_at(journal_path, journal)?;
            }
        }
    }
    Ok(())
}

fn require_plan(
    location: &StorageLocation,
    target_root: &Path,
    ollama_models: Option<&Path>,
    ollama_running: bool,
) -> Result<MigrationPlan, String> {
    let plan = plan_migration(location, target_root, ollama_models, ollama_running);
    if !plan.possible {
        return Err(plan.reasons.join(" "));
    }
    Ok(plan)
}

fn ollama_record(plan: &MigrationPlan) -> Option<OllamaMigration> {
    if !plan.ollama_present {
        return None;
    }
    Some(OllamaMigration {
        source: plan.ollama_source.clone(),
        target: plan.ollama_target.clone(),
        bytes: plan.ollama_bytes,
        files: plan.ollama_files,
        state: if plan.ollama_running {
            "skipped_running".to_owned()
        } else {
            "pending".to_owned()
        },
    })
}

/// Переносит данные из активной папки в новую и сохраняет выбор новой папки.
pub fn execute_move(
    location: &StorageLocation,
    target_root: &Path,
    progress: &mut dyn FnMut(&MigrationProgress),
) -> Result<MigrationJournal, String> {
    let ollama = ollama_models_source();
    execute_move_with(
        location,
        target_root,
        ollama.as_deref(),
        crate::ollama_setup::is_listening(),
        progress,
    )
}

/// Тестируемая часть переноса с явно заданным каталогом моделей Ollama.
pub fn execute_move_with(
    location: &StorageLocation,
    target_root: &Path,
    ollama_models: Option<&Path>,
    ollama_running: bool,
    progress: &mut dyn FnMut(&MigrationProgress),
) -> Result<MigrationJournal, String> {
    let journal_path = journal_for(&location.settings_file);
    if let Some(existing) = read_journal_at(&journal_path) {
        if matches!(
            existing.phase.as_str(),
            PHASE_MIGRATING | PHASE_AWAITING_RESTART | PHASE_ROLLBACK_AWAITING_RESTART
        ) {
            return Err(
                "Предыдущий перенос ещё не завершён. Перезапустите UAW и повторите.".to_owned(),
            );
        }
    }
    let plan = require_plan(location, target_root, ollama_models, ollama_running)?;
    let previous = saved_storage_root(&location.settings_file);
    let target_preexisted = target_root.exists();
    validate_storage_directory(target_root)?;
    let mut journal = build_journal(
        DIRECTION_MOVE,
        PHASE_MIGRATING,
        &location.root,
        target_root,
        previous.as_deref(),
        target_preexisted,
        &plan.entries,
        ollama_record(&plan),
    );
    write_journal_at(&journal_path, &journal)?;
    emit_progress(progress, &journal, "copying", "");
    if let Err(error) = run_copy(&mut journal, &journal_path, true, progress) {
        let cleanup_errors = cleanup_target_root(
            target_root,
            target_preexisted,
            &journal,
            &location.program_dir,
        );
        journal.phase = PHASE_FAILED.to_owned();
        journal.error = Some(error.clone());
        journal.cleanup_errors.extend(cleanup_errors);
        journal.updated_at_unix_ms = now_ms();
        let _ = write_journal_at(&journal_path, &journal);
        return Err(error);
    }
    if let Err(error) = save_storage_root_override_at(&location.settings_file, Some(target_root)) {
        let cleanup_errors = cleanup_target_root(
            target_root,
            target_preexisted,
            &journal,
            &location.program_dir,
        );
        journal.phase = PHASE_FAILED.to_owned();
        journal.error = Some(error.clone());
        journal.cleanup_errors.extend(cleanup_errors);
        journal.updated_at_unix_ms = now_ms();
        let _ = write_journal_at(&journal_path, &journal);
        return Err(error);
    }
    journal.phase = PHASE_AWAITING_RESTART.to_owned();
    journal.updated_at_unix_ms = now_ms();
    write_journal_at(&journal_path, &journal)?;
    emit_progress(progress, &journal, "done", "");
    Ok(journal)
}

/// Запускает откат: переносит данные из новой папки обратно в прежнюю и
/// восстанавливает прежний выбор папки данных.
pub fn execute_rollback(
    location: &StorageLocation,
    progress: &mut dyn FnMut(&MigrationProgress),
) -> Result<MigrationJournal, String> {
    let journal_path = journal_for(&location.settings_file);
    let existing = read_journal_at(&journal_path)
        .ok_or_else(|| "Нет журнала переноса данных для отката.".to_owned())?;
    if existing.phase != PHASE_COMPLETED {
        return Err("Откат возможен только после завершённого переноса данных.".to_owned());
    }
    if !same_path(&location.root, Path::new(&existing.target_root)) {
        return Err("Откат выполняется из новой папки данных после переноса.".to_owned());
    }
    let target_root = PathBuf::from(&existing.source_root);
    let previous = existing.previous_manual_root.as_deref().map(PathBuf::from);
    let program_dir = location.program_dir.clone();
    let mut entries = collect_entries(&location.root, &program_dir);
    if entries.is_empty() {
        return Err("В текущей папке данных нет данных для возврата.".to_owned());
    }
    if target_root.exists() && same_path(&target_root, &program_dir) {
        if let Some(reason) =
            merge_into_program_directory(&program_dir, &location.root, &target_root, &mut entries)
        {
            return Err(reason);
        }
    } else if target_root.exists() {
        let empty = fs::read_dir(&target_root).is_ok_and(|mut entries| entries.next().is_none());
        if !empty {
            return Err(format!(
                "Прежняя папка «{}» не пуста. Удалите оставшиеся в ней файлы и повторите откат.",
                plain_path(&target_root)
            ));
        }
    }
    let total_bytes: u64 = entries.iter().map(|entry| entry.bytes).sum();
    let free = crate::installer::free_disk_bytes(&existing_ancestor(&target_root));
    if let Some(available) = free {
        if available < total_bytes.saturating_add(FREE_SPACE_MARGIN_BYTES) {
            return Err(format!(
                "Недостаточно места в прежней папке для отката: нужно {}, свободно {}.",
                crate::installer::format_bytes_ru(total_bytes),
                crate::installer::format_bytes_ru(available)
            ));
        }
    }
    let target_preexisted = target_root.exists();
    validate_storage_directory(&target_root)?;
    let mut journal = build_journal(
        DIRECTION_ROLLBACK,
        PHASE_MIGRATING,
        &location.root,
        &target_root,
        previous.as_deref(),
        target_preexisted,
        &entries,
        None,
    );
    write_journal_at(&journal_path, &journal)?;
    emit_progress(progress, &journal, "copying", "");
    if let Err(error) = run_copy(&mut journal, &journal_path, false, progress) {
        let cleanup_errors =
            cleanup_target_root(&target_root, target_preexisted, &journal, &program_dir);
        journal.phase = PHASE_FAILED.to_owned();
        journal.error = Some(error.clone());
        journal.cleanup_errors.extend(cleanup_errors);
        journal.updated_at_unix_ms = now_ms();
        let _ = write_journal_at(&journal_path, &journal);
        return Err(error);
    }
    // На время следующего запуска явно выбираем прежний корень. Для отката
    // в папку программы это необходимо: до очистки в ней ещё лежит копия
    // данных, и без явного выбора UAW снова открылся бы из неё.
    if let Err(error) = save_storage_root_override_at(&location.settings_file, Some(&target_root)) {
        let cleanup_errors =
            cleanup_target_root(&target_root, target_preexisted, &journal, &program_dir);
        journal.phase = PHASE_FAILED.to_owned();
        journal.error = Some(error.clone());
        journal.cleanup_errors.extend(cleanup_errors);
        journal.updated_at_unix_ms = now_ms();
        let _ = write_journal_at(&journal_path, &journal);
        return Err(error);
    }
    journal.phase = PHASE_ROLLBACK_AWAITING_RESTART.to_owned();
    journal.updated_at_unix_ms = now_ms();
    write_journal_at(&journal_path, &journal)?;
    emit_progress(progress, &journal, "done", "");
    Ok(journal)
}

/// Приводит журнал переноса в согласованное состояние при запуске UAW.
pub fn reconcile_on_startup(location: &StorageLocation) -> Option<MigrationJournal> {
    let journal_path = journal_for(&location.settings_file);
    let mut journal = read_journal_at(&journal_path)?;
    let active_root = location.root.as_path();
    let at_target = same_path(Path::new(&journal.target_root), active_root);
    let at_source = same_path(Path::new(&journal.source_root), active_root);
    let mut changed = false;
    match journal.phase.as_str() {
        PHASE_MIGRATING => {
            // Процесс завершился во время копирования: исходная папка цела,
            // удаляем частичную копию в новой папке.
            if at_source {
                let cleanup_errors = cleanup_target_root(
                    Path::new(&journal.target_root),
                    journal.target_preexisted,
                    &journal,
                    &location.program_dir,
                );
                journal.cleanup_errors = cleanup_errors;
            }
            journal.phase = PHASE_FAILED.to_owned();
            journal.error = Some(
                "Прошлый перенос данных был прерван. Данные остались в прежней папке.".to_owned(),
            );
            changed = true;
        }
        PHASE_AWAITING_RESTART if at_target => {
            let errors = cleanup_source(&mut journal, &location.program_dir);
            journal.cleanup_errors = errors;
            journal.phase = PHASE_COMPLETED.to_owned();
            changed = true;
        }
        PHASE_ROLLBACK_AWAITING_RESTART if at_target => {
            let mut errors = cleanup_source(&mut journal, &location.program_dir);
            if errors.is_empty() {
                let previous = journal.previous_manual_root.as_deref().map(PathBuf::from);
                if let Err(error) =
                    save_storage_root_override_at(&location.settings_file, previous.as_deref())
                {
                    errors.push(format!(
                        "Не удалось восстановить прежний выбор папки данных: {error}"
                    ));
                }
            }
            journal.cleanup_errors = errors;
            if journal.cleanup_errors.is_empty() {
                journal.phase = PHASE_ROLLED_BACK.to_owned();
            }
            changed = true;
        }
        _ => {}
    }
    if changed {
        journal.updated_at_unix_ms = now_ms();
        let _ = write_journal_at(&journal_path, &journal);
    }
    Some(journal)
}

/// Повторяет очистку старой папки, если при запуске часть файлов была занята.
pub fn retry_cleanup(location: &StorageLocation) -> Option<MigrationJournal> {
    let journal_path = journal_for(&location.settings_file);
    let mut journal = read_journal_at(&journal_path)?;
    let at_target = same_path(Path::new(&journal.target_root), &location.root);
    if !at_target {
        return Some(journal);
    }
    match journal.phase.as_str() {
        PHASE_COMPLETED
        | PHASE_ROLLED_BACK
        | PHASE_AWAITING_RESTART
        | PHASE_ROLLBACK_AWAITING_RESTART => {
            let had_errors = !journal.cleanup_errors.is_empty();
            if !had_errors
                && journal.phase != PHASE_AWAITING_RESTART
                && journal.phase != PHASE_ROLLBACK_AWAITING_RESTART
            {
                return Some(journal);
            }
            let errors = cleanup_source(&mut journal, &location.program_dir);
            journal.cleanup_errors = errors;
            if journal.phase == PHASE_AWAITING_RESTART {
                journal.phase = PHASE_COMPLETED.to_owned();
            }
            if matches!(
                journal.phase.as_str(),
                PHASE_ROLLED_BACK | PHASE_ROLLBACK_AWAITING_RESTART
            ) && journal.cleanup_errors.is_empty()
            {
                let selected_target = saved_storage_root(&location.settings_file)
                    .is_some_and(|path| same_path(&path, &location.root));
                if selected_target {
                    let previous = journal.previous_manual_root.as_deref().map(PathBuf::from);
                    if let Err(error) =
                        save_storage_root_override_at(&location.settings_file, previous.as_deref())
                    {
                        journal.cleanup_errors.push(format!(
                            "Не удалось восстановить прежний выбор папки данных: {error}"
                        ));
                    } else if journal.phase == PHASE_ROLLBACK_AWAITING_RESTART {
                        journal.phase = PHASE_ROLLED_BACK.to_owned();
                    }
                }
            }
            journal.updated_at_unix_ms = now_ms();
            let _ = write_journal_at(&journal_path, &journal);
        }
        _ => {}
    }
    Some(journal)
}

/// Повторная попытка перенести модели Ollama, если при первом переносе
/// Ollama была запущена.
pub fn retry_ollama(location: &StorageLocation) -> Result<MigrationJournal, String> {
    retry_ollama_with(location, crate::ollama_setup::is_listening())
}

fn retry_ollama_with(
    location: &StorageLocation,
    ollama_running: bool,
) -> Result<MigrationJournal, String> {
    let journal_path = journal_for(&location.settings_file);
    let mut journal =
        read_journal_at(&journal_path).ok_or_else(|| "Нет журнала переноса данных.".to_owned())?;
    let Some(ollama) = journal.ollama.clone() else {
        return Ok(journal);
    };
    if matches!(ollama.state.as_str(), "copied" | "moved") {
        return Ok(journal);
    }
    let source = PathBuf::from(&ollama.source);
    if !source.is_dir() {
        if let Some(record) = journal.ollama.as_mut() {
            record.state = "absent".to_owned();
        }
        journal.updated_at_unix_ms = now_ms();
        write_journal_at(&journal_path, &journal)?;
        return Ok(journal);
    }
    if ollama_running {
        return Err("Ollama запущена. Закройте Ollama и повторите перенос её моделей.".to_owned());
    }
    let target = if ollama.target.is_empty() {
        ollama_models_dir(&location.root)
    } else {
        PathBuf::from(&ollama.target)
    };
    if !target.starts_with(&location.root) && !is_within(&target, &location.root) {
        return Err("Каталог моделей Ollama вне текущей папки данных.".to_owned());
    }
    let mut ctx = CopyContext {
        // Модели уже учтены в общем объёме журнала, даже если первый проход
        // пропустил их из-за запущенной Ollama.
        total_bytes: journal.total_bytes,
        total_files: journal.total_files,
        copied_bytes: journal.copied_bytes,
        copied_files: journal.copied_files,
        last_emit: Instant::now() - Duration::from_secs(1),
        progress: &mut |_progress| {},
    };
    copy_tree_verified(&source, &target, &mut ctx)
        .map_err(|error| format!("Не удалось перенести модели Ollama: {error}"))?;
    // Копия проверена: удаляем прежнюю папку моделей.
    let _ = fs::remove_dir_all(&source);
    if let Some(record) = journal.ollama.as_mut() {
        record.state = "moved".to_owned();
        record.target = plain_path(&target);
    }
    journal.copied_bytes = ctx.copied_bytes;
    journal.copied_files = ctx.copied_files;
    journal.updated_at_unix_ms = now_ms();
    write_journal_at(&journal_path, &journal)?;
    Ok(journal)
}

/// Папка назначения по умолчанию для переноса: папка программы UAW.
/// Если в ней уже есть данные UAW, план переноса будет отклонён, и
/// пользователь сможет выбрать другую папку. Исполняемые файлы и
/// bootstrap-настройки самой программы переносу не мешают.
pub fn default_destination(program_dir: &Path) -> PathBuf {
    program_dir.to_path_buf()
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage_location::LocationSource;
    use tempfile::tempdir;

    #[test]
    fn default_migration_destination_is_the_program_directory() {
        let directory = tempdir().unwrap();
        let program = directory.path().join("UAW");
        fs::create_dir_all(&program).unwrap();
        assert_eq!(default_destination(&program), program);
    }

    fn make_location(root: &Path, program_dir: &Path, settings_file: &Path) -> StorageLocation {
        StorageLocation {
            root: root.to_path_buf(),
            source: LocationSource::Manual,
            program_dir: program_dir.to_path_buf(),
            settings_file: settings_file.to_path_buf(),
            manual_root: None,
            legacy_root: None,
            warning: None,
        }
    }

    fn make_db(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let connection = rusqlite::Connection::open(path).unwrap();
        connection
            .execute_batch(
                "CREATE TABLE items(id INTEGER PRIMARY KEY, name TEXT);
                 INSERT INTO items(name) VALUES ('alpha'), ('beta');",
            )
            .unwrap();
    }

    fn build_fixture(directory: &Path) -> (PathBuf, PathBuf, PathBuf, PathBuf) {
        let program = directory.join("program");
        let source = directory.join("old-data");
        let target = directory.join("new-data");
        fs::create_dir_all(&program).unwrap();
        let settings = program.join("config").join("uaw.json");
        fs::create_dir_all(source.join("documents")).unwrap();
        fs::write(source.join("documents").join("report.txt"), b"hello").unwrap();
        fs::create_dir_all(source.join("engines").join("ffmpeg").join("bin")).unwrap();
        fs::write(
            source.join("engines/ffmpeg/bin/ffmpeg.exe"),
            vec![7u8; 200_000],
        )
        .unwrap();
        make_db(&source.join("metadata").join("uaw.db"));
        fs::write(source.join("metadata").join("uaw.db-wal"), b"wal").unwrap();
        fs::write(source.join("metadata").join("local-models.json"), b"{}").unwrap();
        (program, source, target, settings)
    }

    #[test]
    fn move_copies_verifies_and_cleans_source_after_restart() {
        let directory = tempdir().unwrap();
        let (program, source, target, settings) = build_fixture(directory.path());
        let source_location = make_location(&source, &program, &settings);

        let mut events = Vec::new();
        let journal = execute_move_with(&source_location, &target, None, false, &mut |progress| {
            events.push(progress.clone())
        })
        .unwrap();
        assert_eq!(journal.phase, PHASE_AWAITING_RESTART);
        assert!(journal.error.is_none());
        // Исходная папка не тронута до перезапуска.
        assert!(source.join("documents/report.txt").exists());
        assert_eq!(
            fs::read(target.join("documents/report.txt")).unwrap(),
            b"hello"
        );
        assert_eq!(
            fs::read(target.join("engines/ffmpeg/bin/ffmpeg.exe")).unwrap(),
            vec![7u8; 200_000]
        );
        assert!(!target.join("metadata/uaw.db-wal").exists());
        let connection = rusqlite::Connection::open(target.join("metadata/uaw.db")).unwrap();
        let count: i64 = connection
            .query_row("SELECT COUNT(*) FROM items", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 2);
        assert_eq!(
            crate::storage_location::saved_storage_root(&settings).as_deref(),
            Some(target.as_path())
        );
        assert!(events.iter().any(|event| event.phase == "done"));

        let new_location = make_location(&target, &program, &settings);
        let journal = reconcile_on_startup(&new_location).unwrap();
        assert_eq!(journal.phase, PHASE_COMPLETED);
        assert!(journal.cleanup_errors.is_empty());
        assert!(!source.exists());
        assert!(target.join("documents/report.txt").exists());
    }

    #[test]
    fn rollback_returns_data_and_restores_previous_choice() {
        let directory = tempdir().unwrap();
        let (program, source, target, settings) = build_fixture(directory.path());
        let source_location = make_location(&source, &program, &settings);
        execute_move_with(&source_location, &target, None, false, &mut |_| {}).unwrap();
        let new_location = make_location(&target, &program, &settings);
        reconcile_on_startup(&new_location).unwrap();

        let journal = execute_rollback(&new_location, &mut |_| {}).unwrap();
        assert_eq!(journal.phase, PHASE_ROLLBACK_AWAITING_RESTART);
        assert_eq!(
            crate::storage_location::saved_storage_root(&settings).as_deref(),
            Some(source.as_path())
        );
        assert_eq!(
            fs::read(source.join("documents/report.txt")).unwrap(),
            b"hello"
        );
        // Новая папка ещё существует до перезапуска.
        assert!(target.join("documents/report.txt").exists());

        let back_location = make_location(&source, &program, &settings);
        let journal = reconcile_on_startup(&back_location).unwrap();
        assert_eq!(journal.phase, PHASE_ROLLED_BACK);
        assert!(journal.cleanup_errors.is_empty());
        assert!(!target.exists());
        assert!(crate::storage_location::saved_storage_root(&settings).is_none());
        assert!(source.join("documents/report.txt").exists());
        assert!(source.join("engines/ffmpeg/bin/ffmpeg.exe").exists());
        let connection = rusqlite::Connection::open(source.join("metadata/uaw.db")).unwrap();
        let count: i64 = connection
            .query_row("SELECT COUNT(*) FROM items", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 2);
    }

    #[test]
    fn failed_copy_keeps_source_and_removes_partial_target() {
        let directory = tempdir().unwrap();
        let (program, source, target, settings) = build_fixture(directory.path());
        // Повреждаем базу: снимок VACUUM INTO завершится ошибкой.
        fs::write(source.join("metadata/uaw.db"), b"not a database").unwrap();
        let source_location = make_location(&source, &program, &settings);
        let error = execute_move_with(&source_location, &target, None, false, &mut |_| {})
            .expect_err("повреждённая база должна остановить перенос");
        assert!(!error.is_empty());
        assert!(!target.exists());
        assert!(source.join("documents/report.txt").exists());
        assert!(source.join("engines/ffmpeg/bin/ffmpeg.exe").exists());
        assert!(crate::storage_location::saved_storage_root(&settings).is_none());
        let journal = read_journal_at(&journal_for(&settings)).unwrap();
        assert_eq!(journal.phase, PHASE_FAILED);
        assert!(journal.error.is_some());
    }

    #[test]
    fn plan_rejects_busy_inside_and_same_targets() {
        let directory = tempdir().unwrap();
        let (program, source, target, settings) = build_fixture(directory.path());
        let source_location = make_location(&source, &program, &settings);

        let plan = plan_migration(&source_location, &source, None, false);
        assert!(!plan.possible);

        let inside = source.join("nested");
        let plan = plan_migration(&source_location, &inside, None, false);
        assert!(!plan.possible);

        fs::create_dir_all(&target).unwrap();
        fs::write(target.join("keep.txt"), b"user file").unwrap();
        let plan = plan_migration(&source_location, &target, None, false);
        assert!(!plan.possible);
        assert!(plan.target_not_empty);

        let empty_target = directory.path().join("empty-target");
        fs::create_dir_all(&empty_target).unwrap();
        let plan = plan_migration(&source_location, &empty_target, None, false);
        assert!(plan.possible, "{:?}", plan.reasons);
        assert!(plan.total_bytes >= 200_000);
        assert!(!plan.target_not_empty);
        assert!(!plan.target_has_data);
    }

    #[test]
    fn program_directory_target_allows_program_files_but_rejects_existing_data_or_overlaps() {
        let directory = tempdir().unwrap();
        let (program, source, target, settings) = build_fixture(directory.path());
        fs::write(program.join("uaw-desktop.exe"), b"exe").unwrap();
        save_storage_root_override_at(&settings, None).unwrap();
        fs::create_dir_all(source.join("config")).unwrap();
        fs::write(source.join("config").join("uaw.json"), b"legacy-config").unwrap();
        let location = make_location(&source, &program, &settings);

        let plan = plan_migration(&location, &program, None, false);
        assert!(plan.possible, "{:?}", plan.reasons);
        assert!(plan.target_not_empty);
        assert!(!plan.target_has_data);
        let config = plan
            .entries
            .iter()
            .find(|entry| entry.name == "config")
            .unwrap();
        assert!(config.skip_copy);
        assert!(config.done);
        assert_eq!(config.bytes, 0);

        // Посторонний одноимённый каталог в папке программы не перезаписывается.
        fs::create_dir_all(source.join("runtime")).unwrap();
        fs::create_dir_all(program.join("runtime")).unwrap();
        let plan = plan_migration(&location, &program, None, false);
        assert!(!plan.possible);
        assert!(plan.reasons.iter().any(|reason| reason.contains("runtime")));
        fs::remove_dir_all(program.join("runtime")).unwrap();

        // Если в папке программы уже есть данные, слияние запрещено.
        make_db(&program.join("metadata").join("uaw.db"));
        let plan = plan_migration(&location, &program, None, false);
        assert!(!plan.possible);
        assert!(plan.target_has_data);
        let _ = target;
    }

    #[test]
    fn migration_into_program_directory_keeps_program_and_bootstrap_config() {
        let directory = tempdir().unwrap();
        let (program, source, _, settings) = build_fixture(directory.path());
        fs::write(program.join("uaw-desktop.exe"), b"exe").unwrap();
        save_storage_root_override_at(&settings, None).unwrap();
        fs::create_dir_all(source.join("config")).unwrap();
        fs::write(source.join("config").join("uaw.json"), b"legacy-config").unwrap();
        let location = make_location(&source, &program, &settings);

        let journal = execute_move_with(&location, &program, None, false, &mut |_| {}).unwrap();
        assert_eq!(journal.phase, PHASE_AWAITING_RESTART);
        assert_eq!(fs::read(program.join("uaw-desktop.exe")).unwrap(), b"exe");
        assert_ne!(
            fs::read(program.join("config").join("uaw.json")).unwrap(),
            b"legacy-config"
        );
        assert_eq!(
            crate::storage_location::saved_storage_root(&settings).as_deref(),
            Some(program.as_path())
        );

        let new_location = make_location(&program, &program, &settings);
        let journal = reconcile_on_startup(&new_location).unwrap();
        assert_eq!(journal.phase, PHASE_COMPLETED);
        assert!(journal.cleanup_errors.is_empty());
        assert!(!source.exists());
        assert!(program.join("uaw-desktop.exe").exists());
        assert!(program.join("documents").join("report.txt").exists());
        assert!(program.join("metadata").join("uaw.db").exists());
    }

    #[test]
    fn failed_copy_into_program_directory_removes_only_copied_entries() {
        let directory = tempdir().unwrap();
        let (program, source, _, settings) = build_fixture(directory.path());
        fs::write(program.join("uaw-desktop.exe"), b"exe").unwrap();
        save_storage_root_override_at(&settings, None).unwrap();
        let config_before = fs::read(program.join("config").join("uaw.json")).unwrap();
        fs::write(source.join("metadata").join("uaw.db"), b"not a database").unwrap();
        let location = make_location(&source, &program, &settings);

        let error = execute_move_with(&location, &program, None, false, &mut |_| {})
            .expect_err("повреждённая база должна остановить перенос");
        assert!(!error.is_empty());
        assert_eq!(fs::read(program.join("uaw-desktop.exe")).unwrap(), b"exe");
        assert_eq!(
            fs::read(program.join("config").join("uaw.json")).unwrap(),
            config_before
        );
        assert!(!program.join("documents").exists());
        assert!(!program.join("engines").exists());
        assert!(!program.join("metadata").exists());
        assert!(source.join("documents").join("report.txt").exists());
    }

    #[test]
    fn rollback_can_restore_portable_data_into_existing_program_directory() {
        let directory = tempdir().unwrap();
        let program = directory.path().join("program");
        let target = directory.path().join("new-data");
        let settings = program.join("config").join("uaw.json");
        fs::create_dir_all(program.join("documents")).unwrap();
        fs::write(program.join("documents").join("report.txt"), b"hello").unwrap();
        fs::write(program.join("uaw-desktop.exe"), b"exe").unwrap();
        make_db(&program.join("metadata").join("uaw.db"));
        save_storage_root_override_at(&settings, None).unwrap();
        let portable = make_location(&program, &program, &settings);

        execute_move_with(&portable, &target, None, false, &mut |_| {}).unwrap();
        let moved = make_location(&target, &program, &settings);
        reconcile_on_startup(&moved).unwrap();
        assert!(!program.join("documents").exists());
        assert!(program.join("uaw-desktop.exe").exists());
        assert!(settings.exists());

        let journal = execute_rollback(&moved, &mut |_| {}).unwrap();
        assert_eq!(journal.phase, PHASE_ROLLBACK_AWAITING_RESTART);
        assert_eq!(
            crate::storage_location::saved_storage_root(&settings).as_deref(),
            Some(program.as_path())
        );
        let restored = make_location(&program, &program, &settings);
        let journal = reconcile_on_startup(&restored).unwrap();
        assert_eq!(journal.phase, PHASE_ROLLED_BACK);
        assert!(journal.cleanup_errors.is_empty());
        assert_eq!(
            fs::read(program.join("documents").join("report.txt")).unwrap(),
            b"hello"
        );
        assert!(program.join("metadata").join("uaw.db").exists());
        assert!(program.join("uaw-desktop.exe").exists());
        assert!(!target.exists());
        assert!(crate::storage_location::saved_storage_root(&settings).is_none());
    }

    #[test]
    fn portable_source_moves_only_data_entries_and_keeps_program_files() {
        let directory = tempdir().unwrap();
        let program = directory.path().join("program");
        let target = directory.path().join("new-data");
        fs::create_dir_all(&program).unwrap();
        fs::write(program.join("uaw-desktop.exe"), b"exe").unwrap();
        make_db(&program.join("metadata").join("uaw.db"));
        fs::create_dir_all(program.join("engines").join("ffmpeg")).unwrap();
        fs::write(program.join("engines/ffmpeg/readme.txt"), b"engine").unwrap();
        let settings = program.join("config").join("uaw.json");
        save_storage_root_override_at(&settings, None).unwrap();
        let portable = make_location(&program, &program, &settings);

        let journal = execute_move_with(&portable, &target, None, false, &mut |_| {}).unwrap();
        assert_eq!(journal.phase, PHASE_AWAITING_RESTART);
        assert!(target.join("metadata/uaw.db").exists());
        assert!(target.join("engines/ffmpeg/readme.txt").exists());
        assert!(!target.join("uaw-desktop.exe").exists());
        assert!(!target.join("config").exists());
        assert!(journal.entries.iter().all(|entry| entry.name != "config"));

        let new_location = make_location(&target, &program, &settings);
        let journal = reconcile_on_startup(&new_location).unwrap();
        assert_eq!(journal.phase, PHASE_COMPLETED);
        assert!(journal.cleanup_errors.is_empty());
        assert!(program.join("uaw-desktop.exe").exists());
        assert!(settings.exists());
        assert!(!program.join("engines").exists());
        assert!(!program.join("metadata").exists());
        assert!(target.join("engines/ffmpeg/readme.txt").exists());
    }

    #[test]
    fn interrupted_migration_is_rolled_back_on_startup() {
        let directory = tempdir().unwrap();
        let (program, source, target, settings) = build_fixture(directory.path());
        let source_location = make_location(&source, &program, &settings);
        let mut journal = build_journal(
            DIRECTION_MOVE,
            PHASE_MIGRATING,
            &source,
            &target,
            None,
            false,
            &collect_entries(&source, &program),
            None,
        );
        journal.entries[0].done = true;
        write_journal_at(&journal_for(&settings), &journal).unwrap();
        fs::create_dir_all(target.join("documents")).unwrap();
        fs::write(target.join("documents/report.txt"), b"partial").unwrap();

        let recovered = reconcile_on_startup(&source_location).unwrap();
        assert_eq!(recovered.phase, PHASE_FAILED);
        assert!(recovered.error.is_some());
        assert!(!target.exists());
        assert!(source.join("documents/report.txt").exists());
        assert!(crate::storage_location::saved_storage_root(&settings).is_none());
    }

    #[test]
    fn ollama_models_move_into_new_root_and_old_models_are_removed_after_restart() {
        let directory = tempdir().unwrap();
        let (program, source, target, settings) = build_fixture(directory.path());
        let ollama_models = directory.path().join("ollama").join("models");
        fs::create_dir_all(ollama_models.join("blobs")).unwrap();
        fs::write(
            ollama_models.join("blobs").join("sha256-a"),
            vec![3u8; 4096],
        )
        .unwrap();
        let source_location = make_location(&source, &program, &settings);

        let journal = execute_move_with(
            &source_location,
            &target,
            Some(&ollama_models),
            false,
            &mut |_| {},
        )
        .unwrap();
        let ollama = journal.ollama.as_ref().unwrap();
        assert_eq!(ollama.state, "copied");
        assert!(target
            .join("engine-data/ollama/models/blobs/sha256-a")
            .exists());
        assert!(ollama_models.exists());

        let new_location = make_location(&target, &program, &settings);
        let journal = reconcile_on_startup(&new_location).unwrap();
        assert_eq!(journal.phase, PHASE_COMPLETED);
        assert_eq!(journal.ollama.as_ref().unwrap().state, "moved");
        assert!(!ollama_models.exists());
        assert!(target
            .join("engine-data/ollama/models/blobs/sha256-a")
            .exists());
    }

    #[test]
    fn running_ollama_models_are_skipped_and_can_be_moved_later() {
        let directory = tempdir().unwrap();
        let (program, source, target, settings) = build_fixture(directory.path());
        let ollama_models = directory.path().join("ollama").join("models");
        fs::create_dir_all(&ollama_models).unwrap();
        fs::write(ollama_models.join("blob"), vec![5u8; 1024]).unwrap();
        let source_location = make_location(&source, &program, &settings);
        let journal = execute_move_with(
            &source_location,
            &target,
            Some(&ollama_models),
            true,
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(journal.ollama.as_ref().unwrap().state, "skipped_running");
        let new_location = make_location(&target, &program, &settings);
        let journal = reconcile_on_startup(&new_location).unwrap();
        assert_eq!(journal.phase, PHASE_COMPLETED);
        assert!(ollama_models.exists());
        assert!(!target.join("engine-data/ollama").exists());

        // Если прежняя папка моделей исчезла, повторная попытка просто
        // помечает перенос завершённым без сети и без запуска Ollama.
        fs::remove_dir_all(&ollama_models).unwrap();
        let journal = retry_ollama_with(&new_location, false).unwrap();
        assert_eq!(journal.ollama.as_ref().unwrap().state, "absent");
    }

    #[test]
    fn retry_ollama_moves_models_without_double_counting_total() {
        let directory = tempdir().unwrap();
        let (program, source, target, settings) = build_fixture(directory.path());
        let ollama_models = directory.path().join("ollama").join("models");
        fs::create_dir_all(ollama_models.join("blobs")).unwrap();
        fs::write(ollama_models.join("blobs").join("blob"), vec![5u8; 4096]).unwrap();
        let source_location = make_location(&source, &program, &settings);
        let journal = execute_move_with(
            &source_location,
            &target,
            Some(&ollama_models),
            true,
            &mut |_| {},
        )
        .unwrap();
        let expected_total = journal.total_bytes;
        let expected_files = journal.total_files;
        assert_eq!(journal.ollama.as_ref().unwrap().state, "skipped_running");
        assert!(expected_total >= 4096);

        let new_location = make_location(&target, &program, &settings);
        reconcile_on_startup(&new_location).unwrap();
        let journal = retry_ollama_with(&new_location, false).unwrap();
        assert_eq!(journal.ollama.as_ref().unwrap().state, "moved");
        assert_eq!(journal.total_bytes, expected_total);
        assert_eq!(journal.total_files, expected_files);
        assert!(journal.copied_bytes >= 4096);
        assert!(!ollama_models.exists());
        assert!(target.join("engine-data/ollama/models/blobs/blob").exists());
    }
}
