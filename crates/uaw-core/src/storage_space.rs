//! Свободное место для активной папки данных и папки программы.

use crate::storage_location::plain_path;
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiskSpaceInfo {
    pub path: String,
    pub available_bytes: Option<u64>,
    pub total_bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StorageSpaceView {
    pub data_root: String,
    pub program_dir: String,
    pub data_disk: DiskSpaceInfo,
    pub program_disk: DiskSpaceInfo,
    pub checked_at_unix_ms: u64,
}

/// Возвращает сведения о дисках для активного корня данных и папки программы.
pub fn storage_space_view(active_root: &Path, program_dir: &Path) -> StorageSpaceView {
    StorageSpaceView {
        data_root: plain_path(active_root),
        program_dir: plain_path(program_dir),
        data_disk: disk_space(active_root),
        program_disk: disk_space(program_dir),
        checked_at_unix_ms: now_ms(),
    }
}

/// Свободное и общее место на накопителе, которому принадлежит `path`.
pub fn disk_space(path: &Path) -> DiskSpaceInfo {
    let probe = existing_ancestor(path);
    let (available_bytes, total_bytes) = platform::disk_space(&probe);
    DiskSpaceInfo {
        path: plain_path(path),
        available_bytes,
        total_bytes,
    }
}

fn existing_ancestor(path: &Path) -> PathBuf {
    let mut current = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };
    loop {
        if current.exists() {
            return current;
        }
        if !current.pop() {
            return PathBuf::from(".");
        }
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(windows)]
mod platform {
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    pub(super) fn disk_space(path: &Path) -> (Option<u64>, Option<u64>) {
        let wide: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let mut available = 0_u64;
        let mut total = 0_u64;
        let mut free = 0_u64;
        let ok =
            unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut available, &mut total, &mut free) };
        if ok == 0 {
            (None, None)
        } else {
            (Some(available), Some(total))
        }
    }
}

#[cfg(not(windows))]
mod platform {
    use std::path::Path;

    pub(super) fn disk_space(_path: &Path) -> (Option<u64>, Option<u64>) {
        (None, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn view_reports_the_active_and_program_paths() {
        let directory = tempdir().unwrap();
        let data = directory.path().join("data");
        let program = directory.path().join("program");
        fs::create_dir_all(&data).unwrap();
        fs::create_dir_all(&program).unwrap();

        let view = storage_space_view(&data, &program);

        assert_eq!(view.data_root, plain_path(&data));
        assert_eq!(view.program_dir, plain_path(&program));
        assert_eq!(view.data_disk.path, plain_path(&data));
        assert_eq!(view.program_disk.path, plain_path(&program));
        assert!(view.checked_at_unix_ms > 0);
    }

    #[cfg(windows)]
    #[test]
    fn existing_folder_reports_positive_disk_space() {
        let directory = tempdir().unwrap();
        let info = disk_space(directory.path());
        assert!(info.available_bytes.unwrap_or(0) > 0);
        assert!(info.total_bytes.unwrap_or(0) > 0);
    }

    #[test]
    fn missing_folder_uses_an_existing_parent_for_the_probe() {
        let directory = tempdir().unwrap();
        let missing = directory.path().join("not-created").join("nested");
        let info = disk_space(&missing);
        assert_eq!(info.path, plain_path(&missing));
    }
}
