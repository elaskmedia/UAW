//! Инвентаризация лишних файлов в корне данных UAW и безопасная очистка.
//!
//! Сканируются только служебные места: временные каталоги, кэш, брошенные
//! установки компонентов, старая корзина и история документов, старые
//! загрузки и ротированные журналы. Документы, модели, история, профили,
//! резервные копии и медиа в список на удаление не попадают. Удаляется
//! только то, что вернуло повторное сканирование, и только после
//! подтверждения пользователя.

use serde::Serialize;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const DAY_MS: u64 = 24 * 60 * 60 * 1000;
pub const TRASH_RETENTION_MS: u64 = 30 * DAY_MS;
pub const HISTORY_RETENTION_MS: u64 = 30 * DAY_MS;
pub const DOWNLOADS_RETENTION_MS: u64 = 7 * DAY_MS;
pub const LOGS_RETENTION_MS: u64 = 14 * DAY_MS;
const DUPLICATE_MIN_BYTES: u64 = 256 * 1024;

#[derive(Debug, Clone, Serialize)]
pub struct CleanupCandidate {
    pub id: String,
    pub category: String,
    pub bytes: u64,
    pub files: u64,
    pub modified_at_unix_ms: u64,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct DuplicateGroup {
    pub bytes: u64,
    pub files: Vec<String>,
    pub wasted_bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct StorageInventory {
    pub root: String,
    pub generated_at_unix_ms: u64,
    pub total_bytes: u64,
    pub total_files: u64,
    pub candidates: Vec<CleanupCandidate>,
    pub candidates_bytes: u64,
    pub duplicates: Vec<DuplicateGroup>,
    pub duplicates_wasted_bytes: u64,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct CleanupReport {
    pub removed: Vec<String>,
    pub failed: Vec<String>,
    pub freed_bytes: u64,
    pub freed_files: u64,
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

fn modified_ms(metadata: &fs::Metadata) -> u64 {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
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

fn collect_files(path: &Path, out: &mut Vec<(String, PathBuf, u64)>) {
    let mut pending = vec![(path.to_path_buf(), String::new())];
    while let Some((current, relative)) = pending.pop() {
        let Ok(metadata) = fs::symlink_metadata(&current) else {
            continue;
        };
        if is_reparse(&metadata) {
            continue;
        }
        if metadata.is_dir() {
            if let Ok(entries) = fs::read_dir(&current) {
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().to_string();
                    let child_relative = if relative.is_empty() {
                        name
                    } else {
                        format!("{relative}/{name}")
                    };
                    pending.push((entry.path(), child_relative));
                }
            }
        } else if metadata.is_file() {
            out.push((relative, current, metadata.len()));
        }
    }
}

fn sha256_file(path: &Path) -> Option<String> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let mut file = fs::File::open(path).ok()?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    loop {
        let read = file.read(&mut buffer).ok()?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Some(
        hasher
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect(),
    )
}

fn rotated_log_name(name: &str) -> bool {
    name.starts_with("core-") && name.ends_with(".jsonl")
}

#[derive(Debug, Clone)]
struct RawCandidate {
    relative: String,
    full: PathBuf,
    category: &'static str,
    bytes: u64,
    files: u64,
    modified_ms: u64,
    reason: &'static str,
}

fn push_candidate(
    out: &mut Vec<RawCandidate>,
    root: &Path,
    relative: &str,
    category: &'static str,
    reason: &'static str,
) {
    let full = root.join(relative);
    let Ok(metadata) = fs::symlink_metadata(&full) else {
        return;
    };
    if is_reparse(&metadata) {
        return;
    }
    let (bytes, files) = if metadata.is_dir() {
        if fs::read_dir(&full).is_ok_and(|mut entries| entries.next().is_none()) {
            (0, 0)
        } else {
            tree_stats(&full)
        }
    } else {
        (metadata.len(), 1)
    };
    out.push(RawCandidate {
        relative: relative.replace('\\', "/"),
        full,
        category,
        bytes,
        files,
        modified_ms: modified_ms(&metadata),
        reason,
    });
}

fn collect_candidates(root: &Path, now: u64) -> Vec<RawCandidate> {
    let mut out = Vec::new();
    // Временные файлы песочницы движков: всегда можно удалить.
    if let Ok(entries) = fs::read_dir(root.join("sandbox-tmp")) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            push_candidate(
                &mut out,
                root,
                &format!("sandbox-tmp/{name}"),
                "temp",
                "Временные файлы песочницы движков и конвертации",
            );
        }
    }
    // Кэш UAW.
    if let Ok(entries) = fs::read_dir(root.join("cache")) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            push_candidate(&mut out, root, &format!("cache/{name}"), "cache", "Кэш UAW");
        }
    }
    // Брошенные установки и старые резервные копии компонентов.
    if let Ok(entries) = fs::read_dir(root.join("engines")) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with(".staging-") || name.starts_with(".rollback-current-") {
                let reason = if name.starts_with(".staging-") {
                    "Незавершённая установка компонента"
                } else {
                    "Устаревшая резервная копия обновления компонента"
                };
                push_candidate(
                    &mut out,
                    root,
                    &format!("engines/{name}"),
                    "staging",
                    reason,
                );
            }
        }
    }
    // Корзина документов старше срока хранения.
    if let Ok(entries) = fs::read_dir(root.join("documents").join(".trash")) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            let Ok(metadata) = fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if is_reparse(&metadata) || !metadata.is_dir() {
                continue;
            }
            let Some(created) = name.parse::<u64>().ok() else {
                continue;
            };
            if now.saturating_sub(created) >= TRASH_RETENTION_MS {
                push_candidate(
                    &mut out,
                    root,
                    &format!("documents/.trash/{name}"),
                    "trash",
                    "Удалённый документ в корзине UAW старше 30 дней",
                );
            }
        }
    }
    // Старая история версий документов: отдельные файлы старше 30 дней.
    let history_root = root.join("documents").join(".history");
    let mut pending = vec![(history_root, String::new())];
    while let Some((current, relative)) = pending.pop() {
        let Ok(entries) = fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            let relative_path = if relative.is_empty() {
                name
            } else {
                format!("{relative}/{name}")
            };
            let Ok(metadata) = fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if is_reparse(&metadata) {
                continue;
            }
            if metadata.is_dir() {
                pending.push((entry.path(), relative_path));
            } else if now.saturating_sub(modified_ms(&metadata)) >= HISTORY_RETENTION_MS {
                push_candidate(
                    &mut out,
                    root,
                    &format!("documents/.history/{relative_path}"),
                    "history",
                    "Версия документа старше 30 дней",
                );
            }
        }
    }
    // Старые загрузки и установщики.
    if let Ok(entries) = fs::read_dir(root.join("downloads")) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            let Ok(metadata) = fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if is_reparse(&metadata) {
                continue;
            }
            if now.saturating_sub(modified_ms(&metadata)) >= DOWNLOADS_RETENTION_MS {
                push_candidate(
                    &mut out,
                    root,
                    &format!("downloads/{name}"),
                    "downloads",
                    "Старый скачанный файл или установщик старше 7 дней",
                );
            }
        }
    }
    // Ротированные журналы старше срока хранения.
    if let Ok(entries) = fs::read_dir(root.join("logs")) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if !rotated_log_name(&name) {
                continue;
            }
            let Ok(metadata) = fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if is_reparse(&metadata) || !metadata.is_file() {
                continue;
            }
            if now.saturating_sub(modified_ms(&metadata)) >= LOGS_RETENTION_MS {
                push_candidate(
                    &mut out,
                    root,
                    &format!("logs/{name}"),
                    "logs",
                    "Устаревший журнал UAW старше 14 дней",
                );
            }
        }
    }
    out
}

fn duplicates_in(candidates: &[RawCandidate]) -> Vec<DuplicateGroup> {
    let mut files: Vec<(String, PathBuf, u64)> = Vec::new();
    for candidate in candidates {
        collect_files(&candidate.full, &mut files);
    }
    let mut by_size: BTreeMap<u64, Vec<(String, PathBuf)>> = BTreeMap::new();
    for (relative, path, size) in files {
        if size >= DUPLICATE_MIN_BYTES {
            by_size.entry(size).or_default().push((relative, path));
        }
    }
    let mut groups = Vec::new();
    for (size, entries) in by_size {
        if entries.len() < 2 {
            continue;
        }
        let mut by_hash: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (relative, path) in entries {
            if let Some(hash) = sha256_file(&path) {
                by_hash.entry(hash).or_default().push(relative);
            }
        }
        for names in by_hash.values() {
            if names.len() < 2 {
                continue;
            }
            let wasted = size.saturating_mul(names.len() as u64 - 1);
            groups.push(DuplicateGroup {
                bytes: size,
                files: names.clone(),
                wasted_bytes: wasted,
            });
        }
    }
    groups.sort_by_key(|group| std::cmp::Reverse(group.wasted_bytes));
    groups
}

/// Полная инвентаризация: объём корня и список лишних файлов с дубликатами.
pub fn scan_inventory(root: &Path) -> StorageInventory {
    let now = now_ms();
    let (total_bytes, total_files) = tree_stats(root);
    let raw = collect_candidates(root, now);
    let duplicates = duplicates_in(&raw);
    let candidates: Vec<CleanupCandidate> = raw
        .iter()
        .map(|candidate| CleanupCandidate {
            id: candidate.relative.clone(),
            category: candidate.category.to_owned(),
            bytes: candidate.bytes,
            files: candidate.files,
            modified_at_unix_ms: candidate.modified_ms,
            reason: candidate.reason.to_owned(),
        })
        .collect();
    let candidates_bytes: u64 = candidates.iter().map(|candidate| candidate.bytes).sum();
    let duplicates_wasted_bytes: u64 = duplicates.iter().map(|group| group.wasted_bytes).sum();
    StorageInventory {
        root: crate::storage_location::plain_path(root),
        generated_at_unix_ms: now,
        total_bytes,
        total_files,
        candidates,
        candidates_bytes,
        duplicates,
        duplicates_wasted_bytes,
    }
}

fn safe_relative(root: &Path, id: &str) -> Option<PathBuf> {
    if id.is_empty() || id.contains('\0') || id.contains('\\') {
        return None;
    }
    let candidate = Path::new(id);
    if !candidate
        .components()
        .all(|component| matches!(component, std::path::Component::Normal(_)))
    {
        return None;
    }
    let full = root.join(candidate);
    if full == root {
        return None;
    }
    Some(full)
}

/// Удаляет выбранные кандидаты, только если повторное сканирование снова
/// считает их лишними. Возвращает отчёт об удалённом.
pub fn clean_candidates(root: &Path, ids: &[String]) -> CleanupReport {
    let wanted: std::collections::BTreeSet<&str> = ids.iter().map(String::as_str).collect();
    let inventory = scan_inventory(root);
    let mut report = CleanupReport::default();
    for candidate in inventory.candidates {
        if !wanted.contains(candidate.id.as_str()) {
            continue;
        }
        let Some(full) = safe_relative(root, &candidate.id) else {
            report
                .failed
                .push(format!("Недопустимый путь: {}", candidate.id));
            continue;
        };
        let Ok(metadata) = fs::symlink_metadata(&full) else {
            continue;
        };
        if is_reparse(&metadata) {
            report
                .failed
                .push(format!("Пропущена ссылка: {}", candidate.id));
            continue;
        }
        let result = if metadata.is_dir() {
            fs::remove_dir_all(&full)
        } else {
            fs::remove_file(&full)
        };
        match result {
            Ok(()) => {
                report.freed_bytes = report.freed_bytes.saturating_add(candidate.bytes);
                report.freed_files += candidate.files;
                report.removed.push(candidate.id);
            }
            Err(error) => report.failed.push(format!("{}: {error}", candidate.id)),
        }
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tempfile::tempdir;

    fn age(path: &Path, days: u64) {
        let past = SystemTime::now() - Duration::from_millis(days * DAY_MS);
        let file = fs::File::options().write(true).open(path).unwrap();
        file.set_modified(past).unwrap();
    }

    fn build_root(root: &Path) -> (PathBuf, PathBuf, PathBuf) {
        fs::create_dir_all(root.join("sandbox-tmp/torch")).unwrap();
        fs::write(root.join("sandbox-tmp/torch/scratch.bin"), vec![1u8; 1024]).unwrap();
        fs::create_dir_all(root.join("cache/thumbs")).unwrap();
        fs::write(root.join("cache/thumbs/a.png"), vec![2u8; 512]).unwrap();
        fs::create_dir_all(root.join("engines/.staging-comfyui")).unwrap();
        fs::write(
            root.join("engines/.staging-comfyui/part.bin"),
            vec![3u8; 256],
        )
        .unwrap();
        fs::create_dir_all(root.join("engines/ffmpeg")).unwrap();
        fs::write(root.join("engines/ffmpeg/ffmpeg.exe"), b"engine").unwrap();
        let old_trash = root.join("documents/.trash/1000");
        fs::create_dir_all(&old_trash).unwrap();
        fs::write(old_trash.join("old.txt"), b"deleted document").unwrap();
        let fresh_trash = root.join("documents/.trash/9999999999999");
        fs::create_dir_all(&fresh_trash).unwrap();
        fs::write(fresh_trash.join("new.txt"), b"fresh document").unwrap();
        fs::create_dir_all(root.join("documents/.history/v1")).unwrap();
        let history = root.join("documents/.history/v1/old.txt");
        fs::write(&history, b"old version").unwrap();
        age(&history, 40);
        fs::write(
            root.join("documents/.history/v1/recent.txt"),
            b"new version",
        )
        .unwrap();
        fs::write(root.join("documents/report.txt"), b"current document").unwrap();
        fs::create_dir_all(root.join("downloads")).unwrap();
        fs::create_dir_all(root.join("logs")).unwrap();
        let old_download = root.join("downloads/OllamaSetup.exe");
        fs::write(&old_download, vec![4u8; 4096]).unwrap();
        age(&old_download, 10);
        let fresh_download = root.join("downloads/new.part");
        fs::write(&fresh_download, b"downloading").unwrap();
        let rotated = root.join("logs/core-1700000000000.jsonl");
        fs::write(&rotated, b"old log").unwrap();
        age(&rotated, 20);
        fs::write(root.join("logs/core.jsonl"), b"active log").unwrap();
        fs::create_dir_all(root.join("engine-data/comfyui/models/checkpoints")).unwrap();
        fs::write(
            root.join("engine-data/comfyui/models/checkpoints/model.safetensors"),
            vec![9u8; 2048],
        )
        .unwrap();
        (old_download, fresh_download, rotated)
    }

    #[test]
    fn inventory_lists_only_safe_leftovers() {
        let directory = tempdir().unwrap();
        let root = directory.path();
        build_root(root);
        let inventory = scan_inventory(root);
        let ids: Vec<&str> = inventory
            .candidates
            .iter()
            .map(|candidate| candidate.id.as_str())
            .collect();
        assert!(ids.contains(&"sandbox-tmp/torch"));
        assert!(ids.contains(&"cache/thumbs"));
        assert!(ids.contains(&"engines/.staging-comfyui"));
        assert!(ids.contains(&"documents/.trash/1000"));
        assert!(ids.contains(&"documents/.history/v1/old.txt"));
        assert!(!ids.iter().any(|id| id.contains("recent.txt")));
        assert!(ids.contains(&"downloads/OllamaSetup.exe"));
        assert!(ids.contains(&"logs/core-1700000000000.jsonl"));
        assert!(!ids.contains(&"engines/ffmpeg"));
        assert!(!ids.iter().any(|id| id.contains("9999999999999")));
        assert!(!ids.iter().any(|id| id.contains("new.part")));
        assert!(!ids.iter().any(|id| id.contains("core.jsonl")));
        assert!(!ids.iter().any(|id| id.contains("report.txt")));
        assert!(!ids.iter().any(|id| id.contains("model.safetensors")));
        assert!(inventory.total_bytes > 0);
        assert!(inventory.candidates_bytes > 0);
        let temp = inventory
            .candidates
            .iter()
            .find(|candidate| candidate.id == "sandbox-tmp/torch")
            .unwrap();
        assert_eq!(temp.category, "temp");
        assert_eq!(temp.bytes, 1024);
        assert_eq!(temp.files, 1);
    }

    #[test]
    fn clean_removes_only_selected_candidates() {
        let directory = tempdir().unwrap();
        let root = directory.path();
        build_root(root);
        let report = clean_candidates(
            root,
            &[
                "sandbox-tmp/torch".to_owned(),
                "documents/.trash/1000".to_owned(),
                "../outside".to_owned(),
                "documents/report.txt".to_owned(),
                "engines/ffmpeg".to_owned(),
                "downloads/new.part".to_owned(),
            ],
        );
        assert!(report.removed.contains(&"sandbox-tmp/torch".to_owned()));
        assert!(report.removed.contains(&"documents/.trash/1000".to_owned()));
        assert!(!root.join("sandbox-tmp/torch").exists());
        assert!(!root.join("documents/.trash/1000").exists());
        assert!(root.join("documents/report.txt").exists());
        assert!(root.join("engines/ffmpeg/ffmpeg.exe").exists());
        assert!(root.join("downloads/new.part").exists());
        assert!(root.join("documents/.trash/9999999999999/new.txt").exists());
        assert!(report.freed_bytes >= 1024);
    }

    #[test]
    fn duplicates_are_reported_for_candidate_areas() {
        let directory = tempdir().unwrap();
        let root = directory.path();
        let payload = vec![7u8; 512 * 1024];
        fs::create_dir_all(root.join("sandbox-tmp/a")).unwrap();
        fs::create_dir_all(root.join("cache/b")).unwrap();
        fs::write(root.join("sandbox-tmp/a/big.bin"), &payload).unwrap();
        fs::write(root.join("cache/b/big.bin"), &payload).unwrap();
        fs::create_dir_all(root.join("documents")).unwrap();
        fs::write(root.join("documents/unique.bin"), &payload).unwrap();
        let inventory = scan_inventory(root);
        assert_eq!(inventory.duplicates.len(), 1);
        let group = &inventory.duplicates[0];
        assert_eq!(group.files.len(), 2);
        assert_eq!(group.wasted_bytes, payload.len() as u64);
        assert_eq!(inventory.duplicates_wasted_bytes, payload.len() as u64);
    }

    #[test]
    fn rotate_active_log_moves_large_log_to_rotated_name() {
        let directory = tempdir().unwrap();
        let root = directory.path();
        fs::create_dir_all(root.join("logs")).unwrap();
        fs::write(root.join("logs/core.jsonl"), vec![b'x'; 128]).unwrap();
        assert!(crate::maintenance::rotate_active_log(root).is_none());
        assert!(root.join("logs/core.jsonl").exists());

        fs::write(
            root.join("logs/core.jsonl"),
            vec![b'x'; crate::maintenance::LOG_ROTATE_BYTES as usize + 1],
        )
        .unwrap();
        let rotated = crate::maintenance::rotate_active_log(root).unwrap();
        assert!(rotated.exists());
        assert!(!root.join("logs/core.jsonl").exists());
        let name = rotated.file_name().unwrap().to_string_lossy().to_string();
        assert!(rotated_log_name(&name));
    }
}
