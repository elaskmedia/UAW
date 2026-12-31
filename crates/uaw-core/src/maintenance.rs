//! Safe, bounded storage maintenance.  Only files in UAW-owned temporary
//! locations are eligible; user documents, models and active downloads are
//! outside the cleanup rules.

use serde::Serialize;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const STAGING_MAX_AGE_MS: u64 = 24 * 60 * 60 * 1000;
pub const DOWNLOAD_MAX_AGE_MS: u64 = 7 * 24 * 60 * 60 * 1000;
pub const HISTORY_MAX_AGE_MS: u64 = 30 * 24 * 60 * 60 * 1000;
pub const ROLLBACK_MAX_AGE_MS: u64 = 30 * 24 * 60 * 60 * 1000;
pub const LOG_ROTATE_BYTES: u64 = 4 * 1024 * 1024;

/// Ротация активного журнала при запуске: большой logs/core.jsonl
/// переименовывается в logs/core-<время>.jsonl и дальше живёт как
/// устаревший журнал, который инвентаризация может предложить удалить.
pub fn rotate_active_log(storage_root: &Path) -> Option<PathBuf> {
    let active = storage_root.join("logs").join("core.jsonl");
    let metadata = fs::metadata(&active).ok()?;
    if metadata.len() < LOG_ROTATE_BYTES {
        return None;
    }
    let rotated = storage_root
        .join("logs")
        .join(format!("core-{}.jsonl", now_ms()));
    fs::rename(&active, &rotated).ok()?;
    Some(rotated)
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct MaintenanceReport {
    pub removed_files: usize,
    pub removed_directories: usize,
    pub freed_bytes: u64,
    pub removed_rollbacks: Vec<String>,
    pub errors: Vec<String>,
    pub completed_at_unix_ms: u64,
}

pub fn run_startup_cleanup(storage_root: &Path) -> MaintenanceReport {
    let mut report = MaintenanceReport {
        completed_at_unix_ms: now_ms(),
        ..Default::default()
    };
    let now = now_ms();

    clean_old_files(
        &storage_root.join("downloads"),
        now.saturating_sub(DOWNLOAD_MAX_AGE_MS),
        false,
        true,
        &mut report,
    );
    clean_named_directories(
        &storage_root.join("engines"),
        |name| name.starts_with(".staging-") || name.starts_with(".rollback-current-"),
        now.saturating_sub(STAGING_MAX_AGE_MS),
        &mut report,
    );
    clean_old_files(
        &storage_root.join("documents").join(".history"),
        now.saturating_sub(HISTORY_MAX_AGE_MS),
        true,
        true,
        &mut report,
    );
    clean_trash(
        &storage_root.join("documents").join(".trash"),
        now,
        &mut report,
    );
    clean_old_files(
        &storage_root.join("backups"),
        now.saturating_sub(STAGING_MAX_AGE_MS),
        false,
        false,
        &mut report,
    );

    let rollbacks = crate::components::prune_component_rollbacks(storage_root, ROLLBACK_MAX_AGE_MS);
    report.freed_bytes = report.freed_bytes.saturating_add(rollbacks.freed_bytes);
    report.removed_rollbacks = rollbacks.removed;
    report.errors.extend(rollbacks.errors);
    report
}

fn clean_old_files(
    root: &Path,
    cutoff: u64,
    recursive: bool,
    all_files: bool,
    report: &mut MaintenanceReport,
) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(metadata) = fs::symlink_metadata(&path) else {
            continue;
        };
        if is_reparse(&metadata) {
            continue;
        }
        if metadata.is_dir() {
            if recursive {
                clean_old_files(&path, cutoff, true, all_files, report);
                let _ = fs::remove_dir(&path);
            }
            continue;
        }
        let eligible = all_files
            || path
                .file_name()
                .and_then(|value| value.to_str())
                .is_some_and(eligible_temporary_file);
        if eligible && modified_ms(&metadata).is_some_and(|time| time < cutoff) {
            let bytes = metadata.len();
            match fs::remove_file(&path) {
                Ok(()) => {
                    report.removed_files += 1;
                    report.freed_bytes = report.freed_bytes.saturating_add(bytes);
                }
                Err(error) => report
                    .errors
                    .push(format!("{}: {error}", path.to_string_lossy())),
            }
        }
    }
}

fn eligible_temporary_file(name: &str) -> bool {
    name.ends_with(".resume.json")
        || name.starts_with('.')
            && (name.ends_with(".tmp") || name.contains(".part-") || name.contains(".uaw-tmp-"))
        || !name.starts_with('.') && (name.ends_with(".download") || name.ends_with(".part"))
}

fn clean_named_directories<F>(root: &Path, matches: F, cutoff: u64, report: &mut MaintenanceReport)
where
    F: Fn(&str) -> bool,
{
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(metadata) = fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if !metadata.is_dir() || is_reparse(&metadata) {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if !matches(&name) {
            continue;
        }
        if modified_ms(&metadata).is_none_or(|time| time >= cutoff) {
            continue;
        }
        let bytes = tree_size(&entry.path()).unwrap_or(0);
        match fs::remove_dir_all(entry.path()) {
            Ok(()) => {
                report.removed_directories += 1;
                report.freed_bytes = report.freed_bytes.saturating_add(bytes);
            }
            Err(error) => report
                .errors
                .push(format!("{}: {error}", entry.path().to_string_lossy())),
        }
    }
}

fn clean_trash(root: &Path, now: u64, report: &mut MaintenanceReport) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(metadata) = fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if !metadata.is_dir() || is_reparse(&metadata) {
            continue;
        }
        let Some(created) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u64>().ok())
        else {
            continue;
        };
        if now.saturating_sub(created) < HISTORY_MAX_AGE_MS {
            continue;
        }
        let bytes = tree_size(&entry.path()).unwrap_or(0);
        match fs::remove_dir_all(entry.path()) {
            Ok(()) => {
                report.removed_directories += 1;
                report.freed_bytes = report.freed_bytes.saturating_add(bytes);
            }
            Err(error) => report
                .errors
                .push(format!("{}: {error}", entry.path().to_string_lossy())),
        }
    }
}

fn tree_size(path: &Path) -> Result<u64, String> {
    let mut total = 0u64;
    let mut pending: Vec<PathBuf> = vec![path.to_path_buf()];
    while let Some(current) = pending.pop() {
        let metadata = fs::symlink_metadata(&current).map_err(|error| error.to_string())?;
        if is_reparse(&metadata) {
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

fn modified_ms(metadata: &fs::Metadata) -> Option<u64> {
    metadata
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|duration| duration.as_millis() as u64)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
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

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn cleanup_touches_only_ua_w_temporary_locations() {
        let directory = tempdir().unwrap();
        let root = directory.path();
        fs::create_dir_all(root.join("downloads")).unwrap();
        fs::create_dir_all(root.join("engines/.staging-ffmpeg-test/nested")).unwrap();
        fs::create_dir_all(root.join("engines/ffmpeg")).unwrap();
        fs::create_dir_all(root.join("documents/.history/a")).unwrap();
        fs::create_dir_all(root.join("documents/.trash/1")).unwrap();
        fs::write(root.join("downloads/resume.part"), b"partial").unwrap();
        fs::write(
            root.join("engines/.staging-ffmpeg-test/nested/file"),
            b"staging",
        )
        .unwrap();
        fs::write(root.join("engines/ffmpeg/keep.exe"), b"installed").unwrap();
        fs::write(root.join("documents/report.txt"), b"user document").unwrap();
        fs::write(root.join("documents/.history/a/old.txt"), b"history").unwrap();
        fs::write(root.join("documents/.trash/1/report.txt"), b"trash").unwrap();

        let mut report = MaintenanceReport::default();
        clean_old_files(&root.join("downloads"), u64::MAX, false, true, &mut report);
        clean_old_files(
            &root.join("documents/.history"),
            u64::MAX,
            true,
            true,
            &mut report,
        );
        clean_trash(&root.join("documents/.trash"), u64::MAX, &mut report);
        clean_named_directories(
            &root.join("engines"),
            |name| name.starts_with(".staging-"),
            u64::MAX,
            &mut report,
        );

        assert!(!root.join("downloads/resume.part").exists());
        assert!(!root.join("engines/.staging-ffmpeg-test").exists());
        assert!(!root.join("documents/.history/a/old.txt").exists());
        assert!(!root.join("documents/.trash/1").exists());
        assert!(root.join("engines/ffmpeg/keep.exe").exists());
        assert!(root.join("documents/report.txt").exists());
        assert!(report.removed_files >= 2);
        assert!(report.removed_directories >= 2);
    }
}
