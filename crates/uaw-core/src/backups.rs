use crate::db::MIGRATIONS;
use crate::security::StorageRoot;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

const BACKUP_FORMAT: &str = "uaw-backup";
const BACKUP_FORMAT_VERSION: u32 = 1;
const MIN_BACKUP_SCHEMA_VERSION: i64 = 6;
const MAX_ENTRIES: usize = 100_000;
const MAX_TOTAL_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const MAX_ARCHIVE_BYTES: u64 = MAX_TOTAL_BYTES + 64 * 1024 * 1024;
const MAX_MANIFEST_BYTES: usize = 512 * 1024;
const USER_ROOTS: [&str; 2] = ["documents", "projects"];
const REQUIRED_TABLES: [&str; 9] = [
    "schema_migrations",
    "app_state",
    "providers",
    "conversations",
    "messages",
    "generation_settings",
    "tool_audit",
    "mcp_servers",
    "agent_tasks",
];

static OPERATION_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Serialize)]
pub struct BackupSummary {
    pub id: String,
    pub created_at_unix_ms: i64,
    pub size_bytes: u64,
    pub app_version: String,
    pub valid: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct RestoreStageResult {
    pub backup_id: String,
    pub files: usize,
    pub bytes: u64,
    pub restart_required: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct BackupNotice {
    pub backup_id: String,
    pub occurred_at_unix_ms: i64,
    pub ok: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct BackupManifest {
    format: String,
    format_version: u32,
    app_version: String,
    created_at_unix_ms: i64,
    includes_secrets: bool,
    database_schema_version: i64,
    included_roots: Vec<String>,
    directories: Vec<String>,
    entries: Vec<BackupEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct BackupEntry {
    path: String,
    size: u64,
    sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PendingRestore {
    operation_id: String,
    backup_id: String,
    safety_backup_id: String,
    created_at_unix_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RestoreFailure {
    backup_id: String,
    occurred_at_unix_ms: i64,
}

struct SourceEntry {
    path: String,
    source: PathBuf,
    size: u64,
    sha256: String,
}

pub struct BackupService {
    root: StorageRoot,
    operation_lock: Mutex<()>,
}

impl BackupService {
    pub fn open(storage_root: &Path) -> Result<Self, String> {
        let root = StorageRoot::create(storage_root)
            .map_err(|error| format!("cannot open backup storage root: {error}"))?;
        for directory in ["backups", "restore", "documents", "projects"] {
            root.create_dir_all(Path::new(directory))
                .map_err(|error| format!("cannot create storage directory {directory}: {error}"))?;
        }
        Ok(Self {
            root,
            operation_lock: Mutex::new(()),
        })
    }

    pub fn list(&self) -> Result<Vec<BackupSummary>, String> {
        let _guard = self
            .operation_lock
            .lock()
            .map_err(|_| "backup lock poisoned".to_owned())?;
        self.list_unlocked()
    }

    pub fn create(&self) -> Result<BackupSummary, String> {
        let _guard = self
            .operation_lock
            .lock()
            .map_err(|_| "backup lock poisoned".to_owned())?;
        let id = self.next_backup_id("backup")?;
        let target = self.backup_path(&id)?;
        let manifest = create_backup_archive(&self.root, &target)?;
        Ok(BackupSummary {
            id,
            created_at_unix_ms: manifest.created_at_unix_ms,
            size_bytes: fs::metadata(&target)
                .map_err(|error| error.to_string())?
                .len(),
            app_version: manifest.app_version,
            valid: true,
        })
    }

    pub fn stage_restore(&self, backup_id: &str) -> Result<RestoreStageResult, String> {
        let _guard = self
            .operation_lock
            .lock()
            .map_err(|_| "backup lock poisoned".to_owned())?;
        validate_backup_id(backup_id)?;
        let archive_path = self.backup_path(backup_id)?;
        let manifest = validate_archive(&archive_path)?;

        let operation_id = unique_operation_id();
        let stage_rel = format!("restore/stage-{operation_id}");
        let stage_path = self
            .root
            .resolve_for_write(Path::new(&stage_rel))
            .map_err(|error| error.to_string())?;
        fs::create_dir(&stage_path).map_err(|error| error.to_string())?;

        let stage_result = (|| -> Result<(), String> {
            extract_archive(&archive_path, &manifest, &stage_path)?;
            validate_staged_database(&stage_path.join("metadata").join("uaw.db"), &manifest)?;
            let manifest_bytes =
                serde_json::to_vec_pretty(&manifest).map_err(|error| error.to_string())?;
            fs::write(stage_path.join("manifest.json"), manifest_bytes)
                .map_err(|error| error.to_string())?;

            let pending = PendingRestore {
                operation_id: operation_id.clone(),
                backup_id: backup_id.to_owned(),
                safety_backup_id: format!("pre-restore-{operation_id}.uawbackup"),
                created_at_unix_ms: now_ms(),
            };
            self.clear_previous_pending()?;
            write_json_atomic(
                &self
                    .root
                    .resolve_for_write(Path::new("restore/pending.json"))
                    .map_err(|error| error.to_string())?,
                &pending,
            )?;
            let _ = self
                .root
                .resolve_for_write(Path::new("restore/last-error.json"))
                .ok()
                .and_then(|path| fs::remove_file(path).ok());
            Ok(())
        })();

        if let Err(error) = stage_result {
            let _ = remove_tree_no_follow(&stage_path);
            return Err(error);
        }

        let user_files = manifest.entries.len().saturating_sub(1);
        let bytes = manifest.entries.iter().map(|entry| entry.size).sum();
        Ok(RestoreStageResult {
            backup_id: backup_id.to_owned(),
            files: user_files,
            bytes,
            restart_required: true,
        })
    }

    pub fn take_notice(&self) -> Result<Option<BackupNotice>, String> {
        let _guard = self
            .operation_lock
            .lock()
            .map_err(|_| "backup lock poisoned".to_owned())?;
        let error_path = self
            .root
            .resolve_for_write(Path::new("restore/last-error.json"))
            .map_err(|error| error.to_string())?;
        if error_path.exists() {
            let failure: RestoreFailure = read_json_file(&error_path)?;
            fs::remove_file(&error_path).map_err(|error| error.to_string())?;
            return Ok(Some(BackupNotice {
                backup_id: failure.backup_id,
                occurred_at_unix_ms: failure.occurred_at_unix_ms,
                ok: false,
            }));
        }

        let database_path = self
            .root
            .resolve_for_read(Path::new("metadata/uaw.db"))
            .map_err(|_| "database is not ready".to_owned())?;
        let connection = Connection::open(&database_path).map_err(|error| error.to_string())?;
        connection
            .busy_timeout(Duration::from_secs(5))
            .map_err(|error| error.to_string())?;
        let backup_id: Option<String> = connection
            .query_row(
                "SELECT value FROM app_state WHERE key='backup_restore_id'",
                [],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| error.to_string())?;
        let occurred_at: Option<String> = connection
            .query_row(
                "SELECT value FROM app_state WHERE key='backup_restore_at_unix_ms'",
                [],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| error.to_string())?;
        let Some(backup_id) = backup_id else {
            return Ok(None);
        };
        let occurred_at_unix_ms = occurred_at
            .and_then(|value| value.parse::<i64>().ok())
            .unwrap_or_else(now_ms);
        connection
            .execute(
                "DELETE FROM app_state WHERE key IN ('backup_restore_id','backup_restore_at_unix_ms')",
                [],
            )
            .map_err(|error| error.to_string())?;
        Ok(Some(BackupNotice {
            backup_id,
            occurred_at_unix_ms,
            ok: true,
        }))
    }

    pub fn apply_pending(&self) -> Result<(), String> {
        let _guard = self
            .operation_lock
            .lock()
            .map_err(|_| "backup lock poisoned".to_owned())?;
        let pending_path = self
            .root
            .resolve_for_write(Path::new("restore/pending.json"))
            .map_err(|error| error.to_string())?;
        if !pending_path.exists() {
            self.cleanup_orphans();
            return Ok(());
        }

        let pending: PendingRestore = match read_json_file(&pending_path) {
            Ok(value) => value,
            Err(_) => {
                let _ = fs::remove_file(&pending_path);
                write_failure(&self.root, "", now_ms());
                self.cleanup_orphans();
                return Ok(());
            }
        };
        if validate_pending(&pending).is_err() {
            let _ = fs::remove_file(&pending_path);
            write_failure(&self.root, "", now_ms());
            self.cleanup_orphans();
            return Ok(());
        }

        let prepared = self.prepare_apply(&pending);
        if prepared.is_err() {
            let _ = fs::remove_file(&pending_path);
            write_failure(&self.root, &pending.backup_id, now_ms());
            self.cleanup_for_operation(&pending.operation_id, true);
            return Ok(());
        }

        if let Err(_commit_error) = self.commit_apply(&pending) {
            if self.rollback_apply(&pending).is_err() {
                return Err(
                    "restore failed after changes began and automatic rollback also failed"
                        .to_owned(),
                );
            }
            let _ = fs::remove_file(&pending_path);
            write_failure(&self.root, &pending.backup_id, now_ms());
            self.cleanup_for_operation(&pending.operation_id, true);
            return Ok(());
        }

        fs::remove_file(&pending_path).map_err(|error| error.to_string())?;
        self.cleanup_for_operation(&pending.operation_id, true);
        Ok(())
    }

    fn prepare_apply(&self, pending: &PendingRestore) -> Result<(), String> {
        let stage_path = self.resolve_operation_dir("stage", &pending.operation_id, true)?;
        let manifest: BackupManifest = read_json_file(&stage_path.join("manifest.json"))?;
        validate_manifest(&manifest)?;
        verify_staged_files(&self.root, &stage_path, &manifest)?;
        validate_staged_database(&stage_path.join("metadata").join("uaw.db"), &manifest)?;

        self.ensure_rollback(pending)?;
        let safety_path = self.backup_path(&pending.safety_backup_id)?;
        if !safety_path.exists() {
            create_backup_archive(&self.root, &safety_path)?;
        }

        let temporary_rel = format!("metadata/uaw.db.restore-{}", pending.operation_id);
        let temporary_path = self
            .root
            .resolve_for_write(Path::new(&temporary_rel))
            .map_err(|error| error.to_string())?;
        remove_file_if_exists(&temporary_path)?;
        fs::copy(stage_path.join("metadata").join("uaw.db"), &temporary_path)
            .map_err(|error| error.to_string())?;

        let rollback_db = self
            .root
            .resolve_for_read(Path::new(&format!(
                "restore/rollback-{}/metadata/uaw.db",
                pending.operation_id
            )))
            .ok();
        let mut connection =
            Connection::open(&temporary_path).map_err(|error| error.to_string())?;
        connection
            .busy_timeout(Duration::from_secs(5))
            .map_err(|error| error.to_string())?;
        if let Some(source) = rollback_db {
            merge_credentials(&source, &mut connection)?;
        }
        connection
            .execute(
                "INSERT INTO app_state(key,value,updated_at_unix_ms) VALUES('backup_restore_id',?1,?2)\n                 ON CONFLICT(key) DO UPDATE SET value=excluded.value, updated_at_unix_ms=excluded.updated_at_unix_ms",
                params![pending.backup_id, pending.created_at_unix_ms],
            )
            .map_err(|error| error.to_string())?;
        connection
            .execute(
                "INSERT INTO app_state(key,value,updated_at_unix_ms) VALUES('backup_restore_at_unix_ms',?1,?2)\n                 ON CONFLICT(key) DO UPDATE SET value=excluded.value, updated_at_unix_ms=excluded.updated_at_unix_ms",
                params![now_ms().to_string(), pending.created_at_unix_ms],
            )
            .map_err(|error| error.to_string())?;
        drop(connection);
        Ok(())
    }

    fn commit_apply(&self, pending: &PendingRestore) -> Result<(), String> {
        let database_rel = Path::new("metadata/uaw.db");
        for suffix in ["", "-wal", "-shm", "-journal"] {
            let relative = format!("metadata/uaw.db{suffix}");
            let target = self
                .root
                .resolve_for_write(Path::new(&relative))
                .map_err(|error| error.to_string())?;
            remove_file_if_exists(&target)?;
        }
        let temporary = self
            .root
            .resolve_for_read(Path::new(&format!(
                "metadata/uaw.db.restore-{}",
                pending.operation_id
            )))
            .map_err(|error| error.to_string())?;
        let database = self
            .root
            .resolve_for_write(database_rel)
            .map_err(|error| error.to_string())?;
        fs::rename(&temporary, &database).map_err(|error| error.to_string())?;

        let stage_path = self.resolve_operation_dir("stage", &pending.operation_id, true)?;
        for root_name in USER_ROOTS {
            replace_tree(
                &self.root,
                &stage_path.join(root_name),
                Path::new(root_name),
            )?;
        }
        Ok(())
    }

    fn rollback_apply(&self, pending: &PendingRestore) -> Result<(), String> {
        let rollback_path = self.resolve_operation_dir("rollback", &pending.operation_id, true)?;
        if !rollback_path.join("ready").exists() {
            return Err("rollback snapshot is not ready".to_owned());
        }
        let rollback_db = rollback_path.join("metadata").join("uaw.db");
        for suffix in ["", "-wal", "-shm", "-journal"] {
            let relative = format!("metadata/uaw.db{suffix}");
            let target = self
                .root
                .resolve_for_write(Path::new(&relative))
                .map_err(|error| error.to_string())?;
            remove_file_if_exists(&target)?;
        }
        if rollback_db.exists() {
            let database = self
                .root
                .resolve_for_write(Path::new("metadata/uaw.db"))
                .map_err(|error| error.to_string())?;
            fs::copy(&rollback_db, &database).map_err(|error| error.to_string())?;
        }
        for root_name in USER_ROOTS {
            replace_tree(
                &self.root,
                &rollback_path.join(root_name),
                Path::new(root_name),
            )?;
        }
        Ok(())
    }

    fn ensure_rollback(&self, pending: &PendingRestore) -> Result<(), String> {
        let rollback_rel = format!("restore/rollback-{}", pending.operation_id);
        let rollback_path = self
            .root
            .resolve_for_write(Path::new(&rollback_rel))
            .map_err(|error| error.to_string())?;
        if rollback_path.join("ready").exists() {
            return Ok(());
        }
        remove_tree_if_exists(&rollback_path)?;
        fs::create_dir_all(rollback_path.join("metadata")).map_err(|error| error.to_string())?;
        fs::create_dir_all(rollback_path.join("documents")).map_err(|error| error.to_string())?;
        fs::create_dir_all(rollback_path.join("projects")).map_err(|error| error.to_string())?;

        let database = self
            .root
            .resolve_for_read(Path::new("metadata/uaw.db"))
            .ok();
        if let Some(database) = database {
            snapshot_database(&database, &rollback_path.join("metadata").join("uaw.db"))?;
        }
        for root_name in USER_ROOTS {
            let source = self
                .root
                .resolve_for_read(Path::new(root_name))
                .map_err(|error| error.to_string())?;
            copy_tree_regular(&source, &rollback_path.join(root_name))?;
        }
        fs::write(rollback_path.join("ready"), b"ready").map_err(|error| error.to_string())?;
        Ok(())
    }

    fn resolve_operation_dir(
        &self,
        prefix: &str,
        operation_id: &str,
        must_exist: bool,
    ) -> Result<PathBuf, String> {
        validate_operation_id(operation_id)?;
        let relative = format!("restore/{prefix}-{operation_id}");
        let result = if must_exist {
            self.root.resolve_for_read(Path::new(&relative))
        } else {
            self.root.resolve_for_write(Path::new(&relative))
        };
        result.map_err(|error| error.to_string())
    }

    fn backup_path(&self, backup_id: &str) -> Result<PathBuf, String> {
        validate_backup_id(backup_id)?;
        self.root
            .resolve_for_write(Path::new("backups").join(backup_id).as_path())
            .map_err(|error| error.to_string())
    }

    fn next_backup_id(&self, prefix: &str) -> Result<String, String> {
        let timestamp = now_ms();
        for suffix in 0..10_000u32 {
            let id = if suffix == 0 {
                format!("{prefix}-{timestamp}.uawbackup")
            } else {
                format!("{prefix}-{timestamp}-{suffix}.uawbackup")
            };
            if !self.backup_path(&id)?.exists() {
                return Ok(id);
            }
        }
        Err("cannot allocate a unique backup file name".to_owned())
    }

    fn list_unlocked(&self) -> Result<Vec<BackupSummary>, String> {
        let directory = self
            .root
            .resolve_for_read(Path::new("backups"))
            .map_err(|error| error.to_string())?;
        let mut summaries = Vec::new();
        for item in fs::read_dir(directory).map_err(|error| error.to_string())? {
            let item = item.map_err(|error| error.to_string())?;
            let path = item.path();
            let Some(id) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if !id.ends_with(".uawbackup") || validate_backup_id(id).is_err() {
                continue;
            }
            let metadata = fs::symlink_metadata(&path).map_err(|error| error.to_string())?;
            if !metadata.is_file() || is_reparse(&metadata) {
                continue;
            }
            let fallback_created = metadata
                .modified()
                .ok()
                .and_then(|value| value.duration_since(UNIX_EPOCH).ok())
                .map(|value| value.as_millis() as i64)
                .unwrap_or(0);
            match validate_archive(&path) {
                Ok(manifest) => summaries.push(BackupSummary {
                    id: id.to_owned(),
                    created_at_unix_ms: manifest.created_at_unix_ms,
                    size_bytes: metadata.len(),
                    app_version: manifest.app_version,
                    valid: true,
                }),
                Err(_) => {
                    let manifest = read_manifest_only(&path).ok();
                    summaries.push(BackupSummary {
                        id: id.to_owned(),
                        created_at_unix_ms: manifest
                            .as_ref()
                            .map(|value| value.created_at_unix_ms)
                            .unwrap_or(fallback_created),
                        size_bytes: metadata.len(),
                        app_version: manifest.map(|value| value.app_version).unwrap_or_default(),
                        valid: false,
                    });
                }
            }
        }
        summaries.sort_by(|left, right| {
            right
                .created_at_unix_ms
                .cmp(&left.created_at_unix_ms)
                .then_with(|| right.id.cmp(&left.id))
        });
        Ok(summaries)
    }

    fn clear_previous_pending(&self) -> Result<(), String> {
        let pending_path = self
            .root
            .resolve_for_write(Path::new("restore/pending.json"))
            .map_err(|error| error.to_string())?;
        if pending_path.exists() {
            if let Ok(previous) = read_json_file::<PendingRestore>(&pending_path) {
                self.cleanup_for_operation(&previous.operation_id, true);
            }
            fs::remove_file(&pending_path).map_err(|error| error.to_string())?;
        }
        Ok(())
    }

    fn cleanup_for_operation(&self, operation_id: &str, include_rollback: bool) {
        if validate_operation_id(operation_id).is_err() {
            return;
        }
        for prefix in ["stage", "work"] {
            let relative = format!("restore/{prefix}-{operation_id}");
            if let Ok(path) = self.root.resolve_for_write(Path::new(&relative)) {
                let _ = remove_tree_if_exists(&path);
            }
        }
        if include_rollback {
            let relative = format!("restore/rollback-{operation_id}");
            if let Ok(path) = self.root.resolve_for_write(Path::new(&relative)) {
                let _ = remove_tree_if_exists(&path);
            }
        }
        let temporary = format!("metadata/uaw.db.restore-{operation_id}");
        if let Ok(path) = self.root.resolve_for_write(Path::new(&temporary)) {
            let _ = remove_file_if_exists(&path);
        }
    }

    fn cleanup_orphans(&self) {
        let restore = match self.root.resolve_for_read(Path::new("restore")) {
            Ok(path) => path,
            Err(_) => return,
        };
        if let Ok(items) = fs::read_dir(&restore) {
            for item in items.flatten() {
                let name = item.file_name().to_string_lossy().to_string();
                if name.starts_with("stage-")
                    || name.starts_with("rollback-")
                    || name.starts_with("work-")
                    || name == "pending.json.tmp"
                    || name == "last-error.json.tmp"
                {
                    let _ = remove_tree_if_exists(&item.path());
                }
            }
        }
        if let Ok(metadata) = self.root.resolve_for_read(Path::new("metadata")) {
            if let Ok(items) = fs::read_dir(metadata) {
                for item in items.flatten() {
                    let name = item.file_name().to_string_lossy().to_string();
                    if name.starts_with("uaw.db.restore-") {
                        let _ = remove_file_if_exists(&item.path());
                    }
                }
            }
        }
        if let Ok(backups) = self.root.resolve_for_read(Path::new("backups")) {
            if let Ok(items) = fs::read_dir(backups) {
                for item in items.flatten() {
                    let name = item.file_name().to_string_lossy().to_string();
                    if name.starts_with('.') && name.ends_with(".tmp") {
                        let _ = remove_file_if_exists(&item.path());
                    }
                }
            }
        }
    }
}

pub fn apply_pending_restore(storage_root: &StorageRoot) -> Result<(), String> {
    let service = BackupService::open(storage_root.canonical())?;
    service.apply_pending()
}

fn validate_archive(path: &Path) -> Result<BackupManifest, String> {
    let metadata = fs::symlink_metadata(path).map_err(|error| error.to_string())?;
    if !metadata.is_file() || is_reparse(&metadata) {
        return Err("backup file must be a regular file".to_owned());
    }
    if metadata.len() > MAX_ARCHIVE_BYTES {
        return Err("backup archive is too large".to_owned());
    }
    let file = File::open(path).map_err(|error| error.to_string())?;
    let mut archive =
        ZipArchive::new(file).map_err(|error| format!("invalid backup archive: {error}"))?;
    if archive.len() > MAX_ENTRIES + 2 {
        return Err("backup archive contains too many files".to_owned());
    }
    let manifest = read_manifest_from_zip(&mut archive)?;
    validate_manifest(&manifest)?;

    let mut expected = HashMap::new();
    expected.insert("manifest.json".to_owned(), 0u64);
    for entry in &manifest.entries {
        expected.insert(entry.path.clone(), entry.size);
    }
    if archive.len() != expected.len() {
        return Err("backup archive contains unexpected files".to_owned());
    }
    let mut actual = HashSet::new();
    for index in 0..archive.len() {
        let entry = archive.by_index(index).map_err(|error| error.to_string())?;
        let name = entry.name().to_owned();
        if entry.encrypted() || !entry.is_file() || !actual.insert(name.clone()) {
            return Err("backup archive contains an invalid entry".to_owned());
        }
        let expected_size = expected
            .get(&name)
            .ok_or_else(|| "backup archive contains unexpected files".to_owned())?;
        if name == "manifest.json" {
            if entry.size() as usize > MAX_MANIFEST_BYTES {
                return Err("backup manifest is too large".to_owned());
            }
        } else if entry.size() != *expected_size {
            return Err("backup entry size does not match its manifest".to_owned());
        }
    }
    if actual != expected.keys().cloned().collect() {
        return Err("backup archive is incomplete".to_owned());
    }
    Ok(manifest)
}

fn read_manifest_only(path: &Path) -> Result<BackupManifest, String> {
    let file = File::open(path).map_err(|error| error.to_string())?;
    let mut archive = ZipArchive::new(file).map_err(|error| error.to_string())?;
    read_manifest_from_zip(&mut archive)
}

fn read_manifest_from_zip(archive: &mut ZipArchive<File>) -> Result<BackupManifest, String> {
    let entry = archive
        .by_name("manifest.json")
        .map_err(|_| "backup manifest is missing".to_owned())?;
    if entry.size() as usize > MAX_MANIFEST_BYTES {
        return Err("backup manifest is too large".to_owned());
    }
    let mut bytes = Vec::new();
    entry
        .take(MAX_MANIFEST_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    if bytes.len() > MAX_MANIFEST_BYTES {
        return Err("backup manifest is too large".to_owned());
    }
    serde_json::from_slice(&bytes).map_err(|error| format!("invalid backup manifest: {error}"))
}

fn validate_manifest(manifest: &BackupManifest) -> Result<(), String> {
    if manifest.format != BACKUP_FORMAT || manifest.format_version != BACKUP_FORMAT_VERSION {
        return Err("unsupported backup format".to_owned());
    }
    if manifest.includes_secrets {
        return Err("backup marked as containing secrets is not accepted".to_owned());
    }
    if manifest.app_version.is_empty() || manifest.app_version.len() > 64 {
        return Err("backup application version is invalid".to_owned());
    }
    if manifest.created_at_unix_ms <= 0 {
        return Err("backup creation time is invalid".to_owned());
    }
    let current_schema = MIGRATIONS
        .iter()
        .map(|migration| migration.version)
        .max()
        .unwrap_or(0);
    if manifest.database_schema_version < MIN_BACKUP_SCHEMA_VERSION
        || manifest.database_schema_version > current_schema
    {
        return Err("backup database version is not supported".to_owned());
    }

    let roots = manifest
        .included_roots
        .iter()
        .map(String::as_str)
        .collect::<BTreeSet<_>>();
    let expected_roots = USER_ROOTS.iter().copied().collect::<BTreeSet<_>>();
    if roots != expected_roots || manifest.included_roots.len() != USER_ROOTS.len() {
        return Err("backup roots are invalid".to_owned());
    }
    if manifest.directories.len() > MAX_ENTRIES {
        return Err("backup contains too many directories".to_owned());
    }
    let mut directories = HashSet::new();
    for directory in &manifest.directories {
        validate_user_archive_path(directory, true)?;
        if !directories.insert(directory.as_str()) {
            return Err("backup contains duplicate directories".to_owned());
        }
    }
    for root in USER_ROOTS {
        if !directories.contains(root) {
            return Err("backup directory list is incomplete".to_owned());
        }
    }
    for directory in &manifest.directories {
        let mut parent = directory.rsplit_once('/').map(|(value, _)| value);
        while let Some(value) = parent {
            if !directories.contains(value) {
                return Err("backup directory has no declared parent".to_owned());
            }
            parent = value.rsplit_once('/').map(|(part, _)| part);
        }
    }

    if manifest.entries.is_empty() || manifest.entries.len() > MAX_ENTRIES + 1 {
        return Err("backup contains an invalid number of files".to_owned());
    }
    let mut paths = HashSet::new();
    let mut total = 0u64;
    let mut database_entries = 0usize;
    for entry in &manifest.entries {
        if entry.path == "metadata/uaw.db" {
            database_entries += 1;
        } else {
            validate_user_archive_path(&entry.path, false)?;
            let mut parent = entry.path.rsplit_once('/').map(|(value, _)| value);
            while let Some(directory) = parent {
                if !directories.contains(directory) {
                    return Err("backup file has no declared parent directory".to_owned());
                }
                parent = directory.rsplit_once('/').map(|(value, _)| value);
            }
            if directories.contains(entry.path.as_str()) {
                return Err("backup path is both a file and a directory".to_owned());
            }
        }
        if !paths.insert(entry.path.as_str()) {
            return Err("backup contains duplicate file paths".to_owned());
        }
        if !is_sha256_hex(&entry.sha256) {
            return Err("backup contains an invalid checksum".to_owned());
        }
        total = total
            .checked_add(entry.size)
            .ok_or_else(|| "backup size overflow".to_owned())?;
        if total > MAX_TOTAL_BYTES {
            return Err("backup is too large".to_owned());
        }
    }
    if database_entries != 1 {
        return Err("backup database entry is missing or duplicated".to_owned());
    }
    Ok(())
}

fn validate_user_archive_path(path: &str, directory: bool) -> Result<(), String> {
    if path.is_empty()
        || path.len() > 1024
        || path.contains('\\')
        || path.contains('\0')
        || path.starts_with('/')
        || path.ends_with('/')
    {
        return Err("backup contains an unsafe path".to_owned());
    }
    let parts = path.split('/').collect::<Vec<_>>();
    if (!directory && parts.len() < 2) || parts.is_empty() || !USER_ROOTS.contains(&parts[0]) {
        return Err("backup contains a path outside user data".to_owned());
    }
    for part in parts {
        if part.is_empty()
            || part == "."
            || part == ".."
            || part.ends_with('.')
            || part.ends_with(' ')
            || part.chars().any(|character| {
                character.is_control()
                    || matches!(character, '<' | '>' | ':' | '"' | '|' | '?' | '*')
            })
            || is_windows_reserved_name(part)
        {
            return Err("backup contains an unsafe path".to_owned());
        }
    }
    Ok(())
}

fn is_windows_reserved_name(part: &str) -> bool {
    let stem = part
        .split('.')
        .next()
        .unwrap_or(part)
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || (stem.len() == 4
        && (stem.starts_with("COM") || stem.starts_with("LPT"))
        && stem.as_bytes()[3].is_ascii_digit()
        && stem.as_bytes()[3] != b'0')
}

fn create_backup_archive(root: &StorageRoot, target: &Path) -> Result<BackupManifest, String> {
    if target.exists() {
        return Err("backup target already exists".to_owned());
    }
    let (work_name, work_path) = create_work_dir(root, "work")?;
    let result = (|| -> Result<BackupManifest, String> {
        let source_database = root
            .resolve_for_read(Path::new("metadata/uaw.db"))
            .map_err(|error| format!("database is unavailable: {error}"))?;
        let snapshot = work_path.join("uaw.db");
        snapshot_database(&source_database, &snapshot)?;
        sanitize_snapshot(&snapshot)?;

        let mut entries = Vec::new();
        let database_size = fs::metadata(&snapshot)
            .map_err(|error| error.to_string())?
            .len();
        if database_size > MAX_TOTAL_BYTES {
            return Err("database is too large for a backup".to_owned());
        }
        entries.push(BackupEntry {
            path: "metadata/uaw.db".to_owned(),
            size: database_size,
            sha256: sha256_file(&snapshot)?,
        });

        let mut source_entries = Vec::new();
        let mut directories = Vec::new();
        let mut user_total = 0u64;
        for root_name in USER_ROOTS {
            collect_tree(
                root,
                Path::new(root_name),
                &mut source_entries,
                &mut directories,
                &mut user_total,
            )?;
        }
        source_entries.sort_by(|left, right| left.path.cmp(&right.path));
        directories.sort();
        directories.dedup();
        if entries.len() + source_entries.len() > MAX_ENTRIES + 1 {
            return Err("too many files to back up".to_owned());
        }
        if database_size
            .checked_add(user_total)
            .ok_or_else(|| "backup size overflow".to_owned())?
            > MAX_TOTAL_BYTES
        {
            return Err("UAW data is larger than the 4 GiB backup limit".to_owned());
        }
        for entry in source_entries {
            entries.push(BackupEntry {
                path: entry.path.clone(),
                size: entry.size,
                sha256: entry.sha256.clone(),
            });
        }

        let manifest = BackupManifest {
            format: BACKUP_FORMAT.to_owned(),
            format_version: BACKUP_FORMAT_VERSION,
            app_version: env!("CARGO_PKG_VERSION").to_owned(),
            created_at_unix_ms: now_ms(),
            includes_secrets: false,
            database_schema_version: MIGRATIONS
                .iter()
                .map(|migration| migration.version)
                .max()
                .unwrap_or(0),
            included_roots: USER_ROOTS.iter().map(|value| (*value).to_owned()).collect(),
            directories,
            entries,
        };
        validate_manifest(&manifest)?;
        let manifest_bytes =
            serde_json::to_vec_pretty(&manifest).map_err(|error| error.to_string())?;
        if manifest_bytes.len() > MAX_MANIFEST_BYTES {
            return Err("backup manifest is too large".to_owned());
        }

        let temporary = target
            .parent()
            .ok_or_else(|| "backup target has no parent".to_owned())?
            .join(format!(".backup-{work_name}.tmp"));
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .map_err(|error| error.to_string())?;
        let write_result = (|| -> Result<(), String> {
            let mut writer = ZipWriter::new(file);
            let options =
                SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
            writer
                .start_file("manifest.json", options)
                .map_err(|error| error.to_string())?;
            writer
                .write_all(&manifest_bytes)
                .map_err(|error| error.to_string())?;

            writer
                .start_file("metadata/uaw.db", options)
                .map_err(|error| error.to_string())?;
            write_and_verify_file(&mut writer, &snapshot, &manifest.entries[0])?;
            for (index, source) in collect_sources(root)?.into_iter().enumerate() {
                let manifest_entry = &manifest.entries[index + 1];
                if manifest_entry.path != source.path {
                    return Err("user files changed while the backup was being created".to_owned());
                }
                writer
                    .start_file(&source.path, options)
                    .map_err(|error| error.to_string())?;
                let source_path = root
                    .resolve_for_read(&source.source)
                    .map_err(|error| error.to_string())?;
                write_and_verify_file(&mut writer, &source_path, manifest_entry)?;
            }
            let file = writer.finish().map_err(|error| error.to_string())?;
            file.sync_all().map_err(|error| error.to_string())
        })();
        if let Err(error) = write_result {
            let _ = remove_file_if_exists(&temporary);
            return Err(error);
        }
        fs::rename(&temporary, target).map_err(|error| {
            let _ = remove_file_if_exists(&temporary);
            error.to_string()
        })?;
        Ok(manifest)
    })();
    let _ = remove_tree_if_exists(&work_path);
    result
}

fn collect_sources(root: &StorageRoot) -> Result<Vec<SourceEntry>, String> {
    let mut entries = Vec::new();
    let mut directories = Vec::new();
    let mut total = 0u64;
    for root_name in USER_ROOTS {
        collect_tree(
            root,
            Path::new(root_name),
            &mut entries,
            &mut directories,
            &mut total,
        )?;
    }
    entries.sort_by(|left, right| left.path.cmp(&right.path));
    Ok(entries)
}

fn collect_tree(
    root: &StorageRoot,
    relative: &Path,
    entries: &mut Vec<SourceEntry>,
    directories: &mut Vec<String>,
    total: &mut u64,
) -> Result<(), String> {
    let resolved = root
        .resolve_for_read(relative)
        .map_err(|error| error.to_string())?;
    let metadata = fs::symlink_metadata(&resolved).map_err(|error| error.to_string())?;
    if is_reparse(&metadata) {
        return Err("backup does not follow symbolic links or junctions".to_owned());
    }
    if !metadata.is_dir() {
        return Err("user data root is not a directory".to_owned());
    }
    directories.push(archive_path(relative)?);
    for item in fs::read_dir(&resolved).map_err(|error| error.to_string())? {
        let item = item.map_err(|error| error.to_string())?;
        let child_relative = relative.join(item.file_name());
        let child_resolved = root
            .resolve_for_read(&child_relative)
            .map_err(|error| error.to_string())?;
        let metadata = fs::symlink_metadata(&child_resolved).map_err(|error| error.to_string())?;
        if is_reparse(&metadata) {
            return Err("backup does not follow symbolic links or junctions".to_owned());
        }
        if metadata.is_dir() {
            collect_tree(root, &child_relative, entries, directories, total)?;
        } else if metadata.is_file() {
            if entries.len() >= MAX_ENTRIES {
                return Err("too many files to back up".to_owned());
            }
            *total = total
                .checked_add(metadata.len())
                .ok_or_else(|| "backup size overflow".to_owned())?;
            if *total > MAX_TOTAL_BYTES {
                return Err("UAW data is larger than the 4 GiB backup limit".to_owned());
            }
            entries.push(SourceEntry {
                path: archive_path(&child_relative)?,
                source: child_relative,
                size: metadata.len(),
                sha256: sha256_file(&child_resolved)?,
            });
        } else {
            return Err("user data contains an unsupported file type".to_owned());
        }
    }
    Ok(())
}

fn archive_path(relative: &Path) -> Result<String, String> {
    let mut parts = Vec::new();
    for component in relative.components() {
        match component {
            Component::Normal(value) => {
                let value = value
                    .to_str()
                    .ok_or_else(|| "a file name is not valid Unicode".to_owned())?;
                parts.push(value);
            }
            _ => return Err("user data contains an unsafe path".to_owned()),
        }
    }
    Ok(parts.join("/"))
}

fn snapshot_database(source: &Path, target: &Path) -> Result<(), String> {
    remove_file_if_exists(target)?;
    let connection = Connection::open(source).map_err(|error| error.to_string())?;
    connection
        .busy_timeout(Duration::from_secs(5))
        .map_err(|error| error.to_string())?;
    let target_text = target
        .to_str()
        .ok_or_else(|| "database path is not valid Unicode".to_owned())?;
    connection
        .execute("VACUUM INTO ?1", params![target_text])
        .map_err(|error| format!("cannot create consistent database snapshot: {error}"))?;
    Ok(())
}

fn sanitize_snapshot(path: &Path) -> Result<(), String> {
    let connection = Connection::open(path).map_err(|error| error.to_string())?;
    connection
        .busy_timeout(Duration::from_secs(5))
        .map_err(|error| error.to_string())?;
    connection
        .execute_batch(
            "PRAGMA secure_delete = ON;\n             UPDATE providers SET api_key_cipher = NULL;\n             UPDATE mcp_servers SET args_json = '[]', args_cipher = NULL;",
        )
        .map_err(|error| error.to_string())?;
    connection
        .execute_batch("VACUUM; PRAGMA journal_mode = DELETE;")
        .map_err(|error| error.to_string())?;
    drop(connection);
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut sidecar = path.as_os_str().to_os_string();
        sidecar.push(suffix);
        remove_file_if_exists(Path::new(&sidecar))?;
    }
    Ok(())
}

fn extract_archive(
    archive_path: &Path,
    manifest: &BackupManifest,
    destination: &Path,
) -> Result<(), String> {
    let file = File::open(archive_path).map_err(|error| error.to_string())?;
    let mut archive = ZipArchive::new(file).map_err(|error| error.to_string())?;
    for directory in &manifest.directories {
        let target = safe_join(destination, directory)?;
        fs::create_dir_all(target).map_err(|error| error.to_string())?;
    }
    for entry in &manifest.entries {
        let archive_entry = archive
            .by_name(&entry.path)
            .map_err(|_| "backup archive is missing a declared file".to_owned())?;
        if archive_entry.size() != entry.size || archive_entry.encrypted() {
            return Err("backup entry changed after validation".to_owned());
        }
        let target = safe_join(destination, &entry.path)?;
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
            .map_err(|error| error.to_string())?;
        let mut reader = archive_entry.take(entry.size + 1);
        let mut hasher = Sha256::new();
        let mut written = 0u64;
        let mut buffer = [0u8; 64 * 1024];
        loop {
            let read = reader
                .read(&mut buffer)
                .map_err(|error| error.to_string())?;
            if read == 0 {
                break;
            }
            written = written
                .checked_add(read as u64)
                .ok_or_else(|| "backup entry size overflow".to_owned())?;
            if written > entry.size {
                return Err("backup entry is larger than declared".to_owned());
            }
            hasher.update(&buffer[..read]);
            output
                .write_all(&buffer[..read])
                .map_err(|error| error.to_string())?;
        }
        output.sync_all().map_err(|error| error.to_string())?;
        if written != entry.size || hex_digest(hasher.finalize().as_slice()) != entry.sha256 {
            return Err("backup file checksum mismatch".to_owned());
        }
    }
    Ok(())
}

fn verify_staged_files(
    root: &StorageRoot,
    stage: &Path,
    manifest: &BackupManifest,
) -> Result<(), String> {
    let stage_relative = stage
        .strip_prefix(root.canonical())
        .map_err(|_| "staging directory is outside the storage root".to_owned())?;
    for entry in &manifest.entries {
        let mut relative = stage_relative.to_path_buf();
        for part in entry.path.split('/') {
            relative.push(part);
        }
        let target = root
            .resolve_for_read(&relative)
            .map_err(|_| "staged backup file is outside the storage root".to_owned())?;
        let metadata = fs::symlink_metadata(&target).map_err(|error| error.to_string())?;
        if !metadata.is_file() || is_reparse(&metadata) || metadata.len() != entry.size {
            return Err("staged backup file is invalid".to_owned());
        }
        if sha256_file(&target)? != entry.sha256 {
            return Err("staged backup file checksum mismatch".to_owned());
        }
    }
    Ok(())
}

fn validate_staged_database(path: &Path, manifest: &BackupManifest) -> Result<(), String> {
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|error| format!("cannot open backup database: {error}"))?;
    let integrity: String = connection
        .query_row("PRAGMA integrity_check", [], |row| row.get(0))
        .map_err(|error| error.to_string())?;
    if integrity != "ok" {
        return Err("backup database failed its integrity check".to_owned());
    }
    let version: i64 = connection
        .query_row(
            "SELECT COALESCE(MAX(version),0) FROM schema_migrations",
            [],
            |row| row.get(0),
        )
        .map_err(|error| error.to_string())?;
    if version != manifest.database_schema_version {
        return Err("backup database version does not match its manifest".to_owned());
    }
    for table in REQUIRED_TABLES {
        let exists: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name=?1",
                params![table],
                |row| row.get(0),
            )
            .map_err(|error| error.to_string())?;
        if exists != 1 {
            return Err("backup database is missing required application tables".to_owned());
        }
    }
    let provider_secrets: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM providers WHERE api_key_cipher IS NOT NULL",
            [],
            |row| row.get(0),
        )
        .map_err(|error| error.to_string())?;
    let mcp_secrets: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM mcp_servers WHERE args_cipher IS NOT NULL OR trim(args_json) NOT IN ('','[]','null')",
            [],
            |row| row.get(0),
        )
        .map_err(|error| error.to_string())?;
    if provider_secrets != 0 || mcp_secrets != 0 {
        return Err("backup unexpectedly contains protected credentials".to_owned());
    }
    Ok(())
}

fn merge_credentials(source: &Path, target: &mut Connection) -> Result<(), String> {
    let source = Connection::open_with_flags(
        source,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|error| error.to_string())?;
    struct SavedProvider {
        id: i64,
        name: String,
        mode: String,
        kind: String,
        base_url: String,
        default_model: String,
        cipher: Vec<u8>,
    }
    struct SavedMcp {
        id: i64,
        name: String,
        command: String,
        cipher: Option<Vec<u8>>,
        args_json: String,
    }

    let providers = {
        let mut statement = source
            .prepare("SELECT id,name,mode,kind,base_url,default_model,api_key_cipher FROM providers WHERE api_key_cipher IS NOT NULL")
            .map_err(|error| error.to_string())?;
        let rows = statement
            .query_map([], |row| {
                Ok(SavedProvider {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    mode: row.get(2)?,
                    kind: row.get(3)?,
                    base_url: row.get(4)?,
                    default_model: row.get(5)?,
                    cipher: row.get(6)?,
                })
            })
            .map_err(|error| error.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|error| error.to_string())?
    };
    let mcps = {
        let mut statement = source
            .prepare("SELECT id,name,command,args_cipher,args_json FROM mcp_servers WHERE args_cipher IS NOT NULL OR (trim(args_json) NOT IN ('','[]','null'))")
            .map_err(|error| error.to_string())?;
        let rows = statement
            .query_map([], |row| {
                Ok(SavedMcp {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    command: row.get(2)?,
                    cipher: row.get(3)?,
                    args_json: row.get(4)?,
                })
            })
            .map_err(|error| error.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|error| error.to_string())?
    };

    let transaction = target.transaction().map_err(|error| error.to_string())?;
    for provider in providers {
        transaction
            .execute(
                "UPDATE providers SET api_key_cipher=?1 WHERE id=?2 AND name=?3 AND mode=?4 AND kind=?5 AND base_url=?6 AND default_model=?7 AND api_key_cipher IS NULL",
                params![
                    provider.cipher,
                    provider.id,
                    provider.name,
                    provider.mode,
                    provider.kind,
                    provider.base_url,
                    provider.default_model
                ],
            )
            .map_err(|error| error.to_string())?;
    }
    for mcp in mcps {
        if let Some(cipher) = mcp.cipher {
            transaction
                .execute(
                    "UPDATE mcp_servers SET args_json='[]', args_cipher=?1 WHERE id=?2 AND name=?3 AND command=?4 AND args_cipher IS NULL",
                    params![cipher, mcp.id, mcp.name, mcp.command],
                )
                .map_err(|error| error.to_string())?;
        } else {
            transaction
                .execute(
                    "UPDATE mcp_servers SET args_json=?1, args_cipher=NULL WHERE id=?2 AND name=?3 AND command=?4 AND args_cipher IS NULL AND trim(args_json) IN ('','[]','null')",
                    params![mcp.args_json, mcp.id, mcp.name, mcp.command],
                )
                .map_err(|error| error.to_string())?;
        }
    }
    transaction.commit().map_err(|error| error.to_string())
}

fn replace_tree(root: &StorageRoot, source: &Path, relative_target: &Path) -> Result<(), String> {
    let source_metadata = fs::symlink_metadata(source).map_err(|error| error.to_string())?;
    if !source_metadata.is_dir() || is_reparse(&source_metadata) {
        return Err("restore source directory is invalid".to_owned());
    }
    let target = root
        .resolve_for_write(relative_target)
        .map_err(|error| error.to_string())?;
    remove_tree_if_exists(&target)?;
    fs::create_dir_all(&target).map_err(|error| error.to_string())?;
    copy_tree_regular(source, &target)
}

fn copy_tree_regular(source: &Path, target: &Path) -> Result<(), String> {
    let metadata = fs::symlink_metadata(source).map_err(|error| error.to_string())?;
    if is_reparse(&metadata) {
        return Ok(());
    }
    if metadata.is_dir() {
        fs::create_dir_all(target).map_err(|error| error.to_string())?;
        for item in fs::read_dir(source).map_err(|error| error.to_string())? {
            let item = item.map_err(|error| error.to_string())?;
            copy_tree_regular(&item.path(), &target.join(item.file_name()))?;
        }
    } else if metadata.is_file() {
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        fs::copy(source, target).map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn write_and_verify_file(
    writer: &mut ZipWriter<File>,
    path: &Path,
    expected: &BackupEntry,
) -> Result<(), String> {
    let mut file = File::open(path).map_err(|error| error.to_string())?;
    let mut hasher = Sha256::new();
    let mut written = 0u64;
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer).map_err(|error| error.to_string())?;
        if read == 0 {
            break;
        }
        written = written
            .checked_add(read as u64)
            .ok_or_else(|| "backup entry size overflow".to_owned())?;
        if written > expected.size {
            return Err("a file changed while the backup was being created".to_owned());
        }
        hasher.update(&buffer[..read]);
        writer
            .write_all(&buffer[..read])
            .map_err(|error| error.to_string())?;
    }
    if written != expected.size || hex_digest(hasher.finalize().as_slice()) != expected.sha256 {
        return Err("a file changed while the backup was being created".to_owned());
    }
    Ok(())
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
    Ok(hex_digest(hasher.finalize().as_slice()))
}

fn hex_digest(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn validate_backup_id(value: &str) -> Result<(), String> {
    if value.len() > 128
        || !value.ends_with(".uawbackup")
        || value.starts_with('.')
        || value
            .chars()
            .any(|character| !(character.is_ascii_alphanumeric() || matches!(character, '-' | '.')))
        || value.contains("..")
    {
        return Err("backup identifier is invalid".to_owned());
    }
    Ok(())
}

fn validate_operation_id(value: &str) -> Result<(), String> {
    if value.is_empty()
        || value.len() > 96
        || value.contains("..")
        || !value
            .chars()
            .all(|character| character.is_ascii_digit() || character == '-')
    {
        return Err("restore operation identifier is invalid".to_owned());
    }
    Ok(())
}

fn validate_pending(pending: &PendingRestore) -> Result<(), String> {
    validate_operation_id(&pending.operation_id)?;
    validate_backup_id(&pending.backup_id)?;
    validate_backup_id(&pending.safety_backup_id)?;
    if pending.created_at_unix_ms <= 0 {
        return Err("restore operation time is invalid".to_owned());
    }
    Ok(())
}

fn unique_operation_id() -> String {
    format!(
        "{}-{}-{}",
        now_ms(),
        std::process::id(),
        OPERATION_COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

fn create_work_dir(root: &StorageRoot, prefix: &str) -> Result<(String, PathBuf), String> {
    for _ in 0..100 {
        let name = unique_operation_id();
        let relative = format!("restore/{prefix}-{name}");
        let path = root
            .resolve_for_write(Path::new(&relative))
            .map_err(|error| error.to_string())?;
        match fs::create_dir(&path) {
            Ok(()) => return Ok((name, path)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.to_string()),
        }
    }
    Err("cannot allocate a temporary work directory".to_owned())
}

fn safe_join(base: &Path, archive_relative: &str) -> Result<PathBuf, String> {
    let mut target = base.to_path_buf();
    for part in archive_relative.split('/') {
        target.push(part);
    }
    Ok(target)
}

fn remove_tree_if_exists(path: &Path) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(_) => remove_tree_no_follow(path),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.to_string()),
    }
}

fn remove_tree_no_follow(path: &Path) -> Result<(), String> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.to_string()),
    };
    if is_reparse(&metadata) {
        if metadata.is_dir() {
            fs::remove_dir(path).map_err(|error| error.to_string())
        } else {
            fs::remove_file(path).map_err(|error| error.to_string())
        }
    } else if metadata.is_dir() {
        for item in fs::read_dir(path).map_err(|error| error.to_string())? {
            let item = item.map_err(|error| error.to_string())?;
            remove_tree_no_follow(&item.path())?;
        }
        fs::remove_dir(path).map_err(|error| error.to_string())
    } else {
        fs::remove_file(path).map_err(|error| error.to_string())
    }
}

fn remove_file_if_exists(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.to_string()),
    }
}

fn is_reparse(metadata: &fs::Metadata) -> bool {
    if metadata.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x0400 != 0
    }
    #[cfg(not(windows))]
    {
        false
    }
}

fn read_json_file<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T, String> {
    let metadata = fs::symlink_metadata(path).map_err(|error| error.to_string())?;
    if !metadata.is_file() || is_reparse(&metadata) {
        return Err("JSON file must be a regular file".to_owned());
    }
    if metadata.len() > 1024 * 1024 {
        return Err("JSON file is too large".to_owned());
    }
    let bytes = fs::read(path).map_err(|error| error.to_string())?;
    serde_json::from_slice(&bytes).map_err(|error| error.to_string())
}

fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(value).map_err(|error| error.to_string())?;
    let temporary = path.with_extension("json.tmp");
    remove_file_if_exists(&temporary)?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .map_err(|error| error.to_string())?;
    file.write_all(&bytes).map_err(|error| error.to_string())?;
    file.sync_all().map_err(|error| error.to_string())?;
    drop(file);
    remove_file_if_exists(path)?;
    fs::rename(&temporary, path).map_err(|error| error.to_string())
}

fn write_failure(root: &StorageRoot, backup_id: &str, occurred_at_unix_ms: i64) {
    let Ok(path) = root.resolve_for_write(Path::new("restore/last-error.json")) else {
        return;
    };
    let _ = write_json_atomic(
        &path,
        &RestoreFailure {
            backup_id: backup_id.to_owned(),
            occurred_at_unix_ms,
        },
    );
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Database;
    use crate::secrets::{protect_secret, unprotect_secret};
    use tempfile::tempdir;

    const PROVIDER_SECRET: &str = "sk-backup-test-secret-7319";
    const MCP_SECRET: &str = "--token=BACKUP_TEST_MCP_1164";

    struct SeededSecrets {
        provider_cipher: Vec<u8>,
        mcp_cipher: Vec<u8>,
    }

    fn prepare_root() -> (tempfile::TempDir, PathBuf) {
        let directory = tempdir().unwrap();
        let root = directory.path().to_path_buf();
        BackupService::open(&root).unwrap();
        fs::create_dir_all(root.join("documents")).unwrap();
        fs::create_dir_all(root.join("projects")).unwrap();
        fs::write(
            root.join("documents").join("report.txt"),
            "original document",
        )
        .unwrap();
        fs::write(root.join("projects").join("app.txt"), "original project").unwrap();
        let database_path = root.join("metadata").join("uaw.db");
        drop(Database::open(&database_path).unwrap());
        (directory, root)
    }

    fn seed_secrets(root: &Path) -> SeededSecrets {
        let database_path = root.join("metadata").join("uaw.db");
        let connection = Connection::open(&database_path).unwrap();
        connection.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
        let provider_cipher = protect_secret(PROVIDER_SECRET.as_bytes()).unwrap();
        let mcp_cipher =
            protect_secret(&serde_json::to_vec(&vec![MCP_SECRET.to_owned()]).unwrap()).unwrap();
        let now = now_ms();
        connection
            .execute(
                "INSERT INTO providers(name,mode,kind,base_url,default_model,api_key_cipher,enabled,created_at_unix_ms,updated_at_unix_ms)\n                 VALUES('Cloud','cloud','openai_compatible','https://example.invalid/v1','model-x',?1,1,?2,?2)",
                params![provider_cipher, now],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO mcp_servers(name,command,args_json,args_cipher,enabled,created_at_unix_ms)\n                 VALUES('Local MCP','mcp-test','[]',?1,1,?2)",
                params![mcp_cipher, now],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO conversations(title,mode,provider_id,model,system_prompt,temperature,max_tokens,created_at_unix_ms,updated_at_unix_ms)\n                 VALUES('Saved chat','cloud',1,'model-x','',0.7,2048,?1,?1)",
                params![now],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO messages(conversation_id,role,content,status,created_at_unix_ms)\n                 VALUES(1,'user','Message kept by backup','complete',?1)",
                params![now],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO app_state(key,value,updated_at_unix_ms) VALUES('backup_probe','inside-backup',?1)",
                params![now],
            )
            .unwrap();
        SeededSecrets {
            provider_cipher,
            mcp_cipher,
        }
    }

    fn archive_entry_bytes(path: &Path, name: &str) -> Vec<u8> {
        let mut archive = ZipArchive::new(File::open(path).unwrap()).unwrap();
        let mut entry = archive.by_name(name).unwrap();
        let mut bytes = Vec::new();
        entry.read_to_end(&mut bytes).unwrap();
        bytes
    }

    fn rewrite_archive_entry(path: &Path, target: &str, replacement: &[u8]) {
        let mut archive = ZipArchive::new(File::open(path).unwrap()).unwrap();
        let mut contents = Vec::new();
        for index in 0..archive.len() {
            let mut entry = archive.by_index(index).unwrap();
            let name = entry.name().to_owned();
            let mut bytes = Vec::new();
            entry.read_to_end(&mut bytes).unwrap();
            if name == target {
                bytes = replacement.to_vec();
            }
            contents.push((name, bytes));
        }
        drop(archive);
        let temporary = path.with_extension("rewrite.tmp");
        let file = File::create(&temporary).unwrap();
        let mut writer = ZipWriter::new(file);
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        for (name, bytes) in contents {
            writer.start_file(name, options).unwrap();
            writer.write_all(&bytes).unwrap();
        }
        writer.finish().unwrap();
        fs::remove_file(path).unwrap();
        fs::rename(temporary, path).unwrap();
    }

    fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
        !needle.is_empty()
            && haystack
                .windows(needle.len())
                .any(|window| window == needle)
    }

    #[test]
    fn backup_restores_user_data_and_keeps_local_credentials_out_of_archive() {
        let (_directory, root) = prepare_root();
        let secrets = seed_secrets(&root);
        let service = BackupService::open(&root).unwrap();
        let created = service.create().unwrap();
        assert_eq!(
            created.id,
            format!(
                "{}.uawbackup",
                Path::new(&created.id)
                    .file_stem()
                    .unwrap()
                    .to_str()
                    .unwrap()
            )
        );

        let archive_path = root.join("backups").join(&created.id);
        let manifest = validate_archive(&archive_path).unwrap();
        assert!(!manifest.includes_secrets);
        assert_eq!(manifest.included_roots, vec!["documents", "projects"]);

        let archived_db = archive_entry_bytes(&archive_path, "metadata/uaw.db");
        assert!(!contains_subslice(&archived_db, PROVIDER_SECRET.as_bytes()));
        assert!(!contains_subslice(&archived_db, MCP_SECRET.as_bytes()));
        assert!(!contains_subslice(&archived_db, &secrets.provider_cipher));
        assert!(!contains_subslice(&archived_db, &secrets.mcp_cipher));
        let inspection_dir = tempdir().unwrap();
        let inspection_db = inspection_dir.path().join("snapshot.db");
        fs::write(&inspection_db, &archived_db).unwrap();
        let inspection = Connection::open(&inspection_db).unwrap();
        let provider_secrets: i64 = inspection
            .query_row(
                "SELECT COUNT(*) FROM providers WHERE api_key_cipher IS NOT NULL",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let mcp_secrets: i64 = inspection
            .query_row(
                "SELECT COUNT(*) FROM mcp_servers WHERE args_cipher IS NOT NULL OR args_json <> '[]'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!((provider_secrets, mcp_secrets), (0, 0));

        fs::write(
            root.join("documents").join("report.txt"),
            "changed document",
        )
        .unwrap();
        fs::write(root.join("projects").join("app.txt"), "changed project").unwrap();
        fs::write(root.join("projects").join("new.txt"), "should be removed").unwrap();
        let connection = Connection::open(root.join("metadata").join("uaw.db")).unwrap();
        connection
            .execute_batch(
                "PRAGMA foreign_keys=ON;\n                 UPDATE app_state SET value='changed-outside-backup' WHERE key='backup_probe';\n                 INSERT INTO conversations(title,mode,provider_id,model,system_prompt,temperature,max_tokens,created_at_unix_ms,updated_at_unix_ms)\n                 VALUES('Temporary chat','cloud',1,'model-x','',0.7,2048,1,1);",
            )
            .unwrap();
        drop(connection);

        let staged = service.stage_restore(&created.id).unwrap();
        assert!(staged.restart_required);
        apply_pending_restore(&StorageRoot::create(&root).unwrap()).unwrap();

        let connection = Connection::open(root.join("metadata").join("uaw.db")).unwrap();
        let marker: String = connection
            .query_row(
                "SELECT value FROM app_state WHERE key='backup_probe'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let conversations: i64 = connection
            .query_row("SELECT COUNT(*) FROM conversations", [], |row| row.get(0))
            .unwrap();
        let provider_cipher: Vec<u8> = connection
            .query_row(
                "SELECT api_key_cipher FROM providers WHERE id=1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let mcp_cipher: Vec<u8> = connection
            .query_row(
                "SELECT args_cipher FROM mcp_servers WHERE id=1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(marker, "inside-backup");
        assert_eq!(conversations, 1);
        assert_eq!(
            unprotect_secret(&provider_cipher).unwrap(),
            PROVIDER_SECRET.as_bytes()
        );
        let restored_args: Vec<String> =
            serde_json::from_slice(&unprotect_secret(&mcp_cipher).unwrap()).unwrap();
        assert_eq!(restored_args, vec![MCP_SECRET]);
        drop(connection);

        assert_eq!(
            fs::read_to_string(root.join("documents").join("report.txt")).unwrap(),
            "original document"
        );
        assert_eq!(
            fs::read_to_string(root.join("projects").join("app.txt")).unwrap(),
            "original project"
        );
        assert!(!root.join("projects").join("new.txt").exists());
        let summaries = service.list().unwrap();
        assert!(summaries.iter().any(|item| item.id == created.id));
        assert!(summaries
            .iter()
            .any(|item| item.id.starts_with("pre-restore-")));
        assert!(service.take_notice().unwrap().unwrap().ok);
        assert!(service.take_notice().unwrap().is_none());
    }

    #[test]
    fn corrupted_archive_is_rejected_before_restore_can_be_staged() {
        let (_directory, root) = prepare_root();
        let service = BackupService::open(&root).unwrap();
        let created = service.create().unwrap();
        let archive_path = root.join("backups").join(&created.id);
        let mut database = archive_entry_bytes(&archive_path, "metadata/uaw.db");
        let last = database.len() - 1;
        database[last] ^= 0x5a;
        rewrite_archive_entry(&archive_path, "metadata/uaw.db", &database);
        let error = service.stage_restore(&created.id).unwrap_err();
        assert!(
            error.contains("checksum") || error.contains("database") || error.contains("entry")
        );
        assert!(!root.join("restore").join("pending.json").exists());
    }

    #[test]
    fn unsafe_manifest_paths_and_secret_flags_are_rejected() {
        let mut manifest = BackupManifest {
            format: BACKUP_FORMAT.to_owned(),
            format_version: BACKUP_FORMAT_VERSION,
            app_version: "0.1.0".to_owned(),
            created_at_unix_ms: now_ms(),
            includes_secrets: false,
            database_schema_version: 6,
            included_roots: vec!["documents".to_owned(), "projects".to_owned()],
            directories: vec!["documents".to_owned(), "projects".to_owned()],
            entries: vec![BackupEntry {
                path: "metadata/uaw.db".to_owned(),
                size: 1,
                sha256: "0".repeat(64),
            }],
        };
        validate_manifest(&manifest).unwrap();
        manifest.entries.push(BackupEntry {
            path: "documents/../escape.txt".to_owned(),
            size: 1,
            sha256: "0".repeat(64),
        });
        assert!(validate_manifest(&manifest).is_err());
        manifest.entries.pop();
        manifest.includes_secrets = true;
        assert!(validate_manifest(&manifest).is_err());
    }

    #[test]
    fn tampered_staging_is_discarded_without_replacing_current_data() {
        let (_directory, root) = prepare_root();
        let service = BackupService::open(&root).unwrap();
        let created = service.create().unwrap();
        fs::write(
            root.join("documents").join("report.txt"),
            "current document",
        )
        .unwrap();
        service.stage_restore(&created.id).unwrap();
        let pending: PendingRestore =
            read_json_file(&root.join("restore").join("pending.json")).unwrap();
        let staged_report = root
            .join("restore")
            .join(format!("stage-{}", pending.operation_id))
            .join("documents")
            .join("report.txt");
        fs::write(&staged_report, "tampered document").unwrap();
        apply_pending_restore(&StorageRoot::create(&root).unwrap()).unwrap();
        assert_eq!(
            fs::read_to_string(root.join("documents").join("report.txt")).unwrap(),
            "current document"
        );
        assert!(!root.join("restore").join("pending.json").exists());
        let notice = service.take_notice().unwrap().unwrap();
        assert!(!notice.ok);
    }
}
