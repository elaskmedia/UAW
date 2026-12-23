use std::collections::BTreeMap;
use std::fs;
use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionDecision {
    Allow,
    Deny,
    RequireConfirmation,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyOutcome {
    Allow,
    Deny,
    ConfirmationRequired,
}

#[derive(Debug, Clone)]
pub struct PermissionPolicy {
    decisions: BTreeMap<String, PermissionDecision>,
}

impl PermissionPolicy {
    pub fn deny_all() -> Self {
        Self {
            decisions: BTreeMap::new(),
        }
    }

    pub fn with(mut self, permission: &str, decision: PermissionDecision) -> Self {
        self.decisions.insert(permission.to_owned(), decision);
        self
    }

    /// Caller confirmation is deliberately ignored. Only a trusted Core-owned
    /// confirmation flow may later turn a requirement into an allowance.
    pub fn evaluate(&self, permission: &str, _caller_claims_confirmed: bool) -> PolicyOutcome {
        match self
            .decisions
            .get(permission)
            .copied()
            .unwrap_or(PermissionDecision::Deny)
        {
            PermissionDecision::Allow => PolicyOutcome::Allow,
            PermissionDecision::Deny => PolicyOutcome::Deny,
            PermissionDecision::RequireConfirmation => PolicyOutcome::ConfirmationRequired,
        }
    }
}

#[derive(Debug, Clone)]
pub struct StorageRoot {
    canonical: PathBuf,
}

impl StorageRoot {
    pub fn create(path: &Path) -> io::Result<Self> {
        fs::create_dir_all(path)?;
        Ok(Self {
            canonical: fs::canonicalize(path)?,
        })
    }

    pub fn canonical(&self) -> &Path {
        &self.canonical
    }

    pub fn resolve_for_read(&self, requested: &Path) -> io::Result<PathBuf> {
        let candidate = self.safe_join(requested)?;
        self.reject_reparse_points(&candidate)?;
        let canonical = fs::canonicalize(&candidate)?;
        if !canonical.starts_with(&self.canonical) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "path escapes storage root",
            ));
        }
        Ok(canonical)
    }

    pub fn resolve_for_write(&self, requested: &Path) -> io::Result<PathBuf> {
        let candidate = self.safe_join(requested)?;
        if candidate.exists() {
            self.reject_reparse_points(&candidate)?;
            let canonical = fs::canonicalize(&candidate)?;
            if !canonical.starts_with(&self.canonical) {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "path escapes storage root",
                ));
            }
            return Ok(candidate);
        }

        let mut ancestor = candidate.as_path();
        while !ancestor.exists() {
            ancestor = ancestor.parent().ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "path has no existing ancestor")
            })?;
            if !ancestor.starts_with(&self.canonical) {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "path escapes storage root",
                ));
            }
        }
        self.reject_reparse_points(ancestor)?;
        let canonical_ancestor = fs::canonicalize(ancestor)?;
        if !canonical_ancestor.starts_with(&self.canonical) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "path escapes storage root",
            ));
        }
        Ok(candidate)
    }

    /// Opens a file and verifies the final path from the open handle. This closes
    /// the path-check/open race for callers that consume the returned handle.
    pub fn open_read_file(&self, requested: &Path) -> io::Result<File> {
        let candidate = self.resolve_for_read(requested)?;
        let mut options = OpenOptions::new();
        options.read(true);
        Self::open_reparse_point_as_object(&mut options);
        Self::deny_delete_sharing(&mut options);
        let file = options.open(candidate)?;
        self.verify_open_handle(&file)?;
        Ok(file)
    }

    /// Returns a writable handle whose final resolved path was checked after open.
    /// Truncation happens only after that verification.
    pub fn open_write_file(&self, requested: &Path, create_new: bool) -> io::Result<File> {
        let candidate = self.safe_join(requested)?;
        #[cfg(windows)]
        let _parent_guards = {
            let relative = candidate.strip_prefix(&self.canonical).map_err(|_| {
                io::Error::new(io::ErrorKind::PermissionDenied, "path escapes storage root")
            })?;
            let parent = relative.parent().unwrap_or_else(|| Path::new(""));
            self.lock_directory_chain(parent)?
        };
        #[cfg(not(windows))]
        {
            self.resolve_for_write(requested)?;
            if let Some(parent) = candidate.parent() {
                fs::create_dir_all(parent)?;
            }
        }
        let mut options = OpenOptions::new();
        options.write(true);
        Self::open_reparse_point_as_object(&mut options);
        Self::deny_delete_sharing(&mut options);
        if create_new {
            options.create_new(true);
        } else {
            options.create(true);
        }
        let file = options.open(&candidate)?;
        self.verify_open_handle(&file)?;
        if !create_new {
            file.set_len(0)?;
        }
        Ok(file)
    }

    /// Opens or creates an append-only log through the same verified handle
    /// boundary used by other Core-owned files.
    pub fn open_append_file(&self, requested: &Path) -> io::Result<File> {
        let candidate = self.safe_join(requested)?;
        #[cfg(windows)]
        let _parent_guards = {
            let relative = candidate.strip_prefix(&self.canonical).map_err(|_| {
                io::Error::new(io::ErrorKind::PermissionDenied, "path escapes storage root")
            })?;
            let parent = relative.parent().unwrap_or_else(|| Path::new(""));
            self.lock_directory_chain(parent)?
        };
        #[cfg(not(windows))]
        {
            self.resolve_for_write(requested)?;
            if let Some(parent) = candidate.parent() {
                fs::create_dir_all(parent)?;
            }
        }
        let mut options = OpenOptions::new();
        options.append(true).create(true);
        Self::open_reparse_point_as_object(&mut options);
        Self::deny_delete_sharing(&mut options);
        let file = options.open(candidate)?;
        self.verify_open_handle(&file)?;
        Ok(file)
    }

    /// Creates a directory tree while holding handles to every verified parent.
    /// Existing reparse points, including junctions, are rejected before use.
    pub fn create_dir_all(&self, requested: &Path) -> io::Result<()> {
        let candidate = self.safe_join(requested)?;
        #[cfg(windows)]
        {
            let relative = candidate.strip_prefix(&self.canonical).map_err(|_| {
                io::Error::new(io::ErrorKind::PermissionDenied, "path escapes storage root")
            })?;
            drop(self.lock_directory_chain(relative)?);
            Ok(())
        }
        #[cfg(not(windows))]
        {
            self.resolve_for_write(requested)?;
            fs::create_dir_all(candidate)
        }
    }

    /// Deletes exactly the regular file represented by the verified handle.
    /// The path name is never reused for the delete operation.
    pub fn delete_file(&self, requested: &Path) -> io::Result<()> {
        #[cfg(windows)]
        {
            use std::mem::size_of;
            use std::os::windows::fs::OpenOptionsExt;
            use std::os::windows::io::AsRawHandle;
            use windows_sys::Win32::Storage::FileSystem::{
                FileDispositionInfo, SetFileInformationByHandle, FILE_DISPOSITION_INFO,
                FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
            };

            const DELETE: u32 = 0x0001_0000;
            const FILE_READ_ATTRIBUTES: u32 = 0x0000_0080;

            let candidate = self.resolve_for_read(requested)?;
            let file = OpenOptions::new()
                .access_mode(DELETE | FILE_READ_ATTRIBUTES)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                .open(candidate)?;
            self.verify_open_handle(&file)?;
            let metadata = file.metadata()?;
            if !metadata.is_file() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "only a single regular file may be deleted",
                ));
            }
            let disposition = FILE_DISPOSITION_INFO { DeleteFile: 1 };
            let result = unsafe {
                SetFileInformationByHandle(
                    file.as_raw_handle(),
                    FileDispositionInfo,
                    &disposition as *const _ as *const std::ffi::c_void,
                    size_of::<FILE_DISPOSITION_INFO>() as u32,
                )
            };
            if result == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }
        #[cfg(not(windows))]
        {
            let candidate = self.resolve_for_read(requested)?;
            let metadata = fs::symlink_metadata(&candidate)?;
            if !metadata.is_file() || is_reparse_point(&metadata) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "only a single regular file may be deleted",
                ));
            }
            fs::remove_file(candidate)
        }
    }

    #[cfg(windows)]
    fn open_reparse_point_as_object(options: &mut OpenOptions) {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;

        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }

    #[cfg(not(windows))]
    fn open_reparse_point_as_object(_options: &mut OpenOptions) {}

    #[cfg(windows)]
    fn deny_delete_sharing(options: &mut OpenOptions) {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};

        options.share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE);
    }

    #[cfg(not(windows))]
    fn deny_delete_sharing(_options: &mut OpenOptions) {}

    #[cfg(windows)]
    fn lock_directory_chain(&self, relative: &Path) -> io::Result<Vec<File>> {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Foundation::ERROR_ALREADY_EXISTS;
        use windows_sys::Win32::Storage::FileSystem::CreateDirectoryW;

        let mut guards = Vec::new();
        guards.push(self.open_verified_directory(&self.canonical)?);
        let mut current = self.canonical.clone();
        for component in relative.components() {
            let Component::Normal(name) = component else {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "unsafe path component",
                ));
            };
            current.push(name);
            let wide: Vec<u16> = current
                .as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            let created = unsafe { CreateDirectoryW(wide.as_ptr(), std::ptr::null()) };
            if created == 0 {
                let error = io::Error::last_os_error();
                if error.raw_os_error() != Some(ERROR_ALREADY_EXISTS as i32) {
                    return Err(error);
                }
            }
            guards.push(self.open_verified_directory(&current)?);
        }
        Ok(guards)
    }

    #[cfg(windows)]
    fn open_verified_directory(&self, path: &Path) -> io::Result<File> {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
            FILE_SHARE_WRITE,
        };

        let mut options = OpenOptions::new();
        // Omitting FILE_SHARE_DELETE prevents a verified ancestor from being
        // renamed or replaced while the child operation is in progress.
        options
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT);
        let directory = options.open(path)?;
        self.verify_open_handle(&directory)?;
        Ok(directory)
    }

    #[cfg(windows)]
    fn verify_open_handle(&self, file: &File) -> io::Result<()> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            GetFileInformationByHandle, GetFinalPathNameByHandleW, BY_HANDLE_FILE_INFORMATION,
            FILE_ATTRIBUTE_REPARSE_POINT,
        };

        let handle = file.as_raw_handle();
        let mut information = unsafe { std::mem::zeroed::<BY_HANDLE_FILE_INFORMATION>() };
        if unsafe { GetFileInformationByHandle(handle, &mut information) } == 0 {
            return Err(io::Error::last_os_error());
        }
        if information.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "reparse points are forbidden in P0",
            ));
        }
        let required = unsafe { GetFinalPathNameByHandleW(handle, std::ptr::null_mut(), 0, 0) };
        if required == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut buffer = vec![0u16; required as usize];
        let written = unsafe {
            GetFinalPathNameByHandleW(handle, buffer.as_mut_ptr(), buffer.len() as u32, 0)
        };
        if written == 0 || written as usize > buffer.len() {
            return Err(io::Error::last_os_error());
        }
        let final_path = PathBuf::from(String::from_utf16_lossy(&buffer[..written as usize]));
        let normalize = |value: &Path| {
            value
                .to_string_lossy()
                .trim_start_matches("\\\\?\\")
                .replace('/', "\\")
                .to_ascii_lowercase()
        };
        let root = normalize(&self.canonical);
        let actual = normalize(&final_path);
        let inside = actual == root || actual.starts_with(&(root + "\\"));
        if !inside {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "opened handle escaped storage root",
            ));
        }
        Ok(())
    }

    #[cfg(not(windows))]
    fn verify_open_handle(&self, _file: &File) -> io::Result<()> {
        Ok(())
    }

    fn safe_join(&self, requested: &Path) -> io::Result<PathBuf> {
        if requested.as_os_str().is_empty() || requested.is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "relative path required",
            ));
        }
        if requested.to_string_lossy().contains('\0') {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "NUL is forbidden",
            ));
        }
        for component in requested.components() {
            let Component::Normal(name) = component else {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "unsafe path component",
                ));
            };
            validate_path_component(name)?;
        }
        Ok(self.canonical.join(requested))
    }

    fn reject_reparse_points(&self, candidate: &Path) -> io::Result<()> {
        let relative = candidate.strip_prefix(&self.canonical).map_err(|_| {
            io::Error::new(io::ErrorKind::PermissionDenied, "path escapes storage root")
        })?;
        let mut current = self.canonical.clone();
        for component in relative.components() {
            current.push(component.as_os_str());
            if !current.exists() {
                break;
            }
            let metadata = fs::symlink_metadata(&current)?;
            if is_reparse_point(&metadata) {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "reparse points are forbidden in P0",
                ));
            }
        }
        Ok(())
    }
}

#[cfg(windows)]
fn validate_path_component(name: &std::ffi::OsStr) -> io::Result<()> {
    let name = name.to_str().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::PermissionDenied,
            "non-Unicode path component",
        )
    })?;
    if name.is_empty()
        || name.ends_with([' ', '.'])
        || name.chars().any(|character| {
            character.is_control() || matches!(character, '<' | '>' | ':' | '"' | '|' | '?' | '*')
        })
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "invalid Windows path component",
        ));
    }
    let stem = name.split('.').next().unwrap_or(name).to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit()
            && stem.as_bytes()[3] != b'0');
    if reserved {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "reserved Windows device name",
        ));
    }
    Ok(())
}

#[cfg(not(windows))]
fn validate_path_component(_name: &std::ffi::OsStr) -> io::Result<()> {
    Ok(())
}

#[cfg(windows)]
fn is_reparse_point(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    metadata.file_attributes() & 0x400 != 0
}

#[cfg(not(windows))]
fn is_reparse_point(metadata: &fs::Metadata) -> bool {
    metadata.file_type().is_symlink()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn deny_by_default_and_confirmation_cannot_bypass_policy() {
        let policy = PermissionPolicy::deny_all()
            .with("filesystem.write", PermissionDecision::RequireConfirmation);
        assert_eq!(
            policy.evaluate("network.request", true),
            PolicyOutcome::Deny
        );
        assert_eq!(
            policy.evaluate("filesystem.write", true),
            PolicyOutcome::ConfirmationRequired
        );
    }

    #[test]
    fn traversal_and_absolute_paths_are_rejected() {
        let directory = tempdir().unwrap();
        let root = StorageRoot::create(directory.path()).unwrap();
        assert!(root.resolve_for_read(Path::new("../outside.txt")).is_err());
        assert!(root
            .resolve_for_read(Path::new("C:\\Windows\\win.ini"))
            .is_err());
        fs::write(root.canonical().join("ok.txt"), "ok").unwrap();
        assert_eq!(
            root.resolve_for_read(Path::new("ok.txt")).unwrap(),
            root.canonical().join("ok.txt")
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_device_ads_and_normalization_names_are_rejected() {
        let directory = tempdir().unwrap();
        let root = StorageRoot::create(directory.path()).unwrap();

        for unsafe_name in [
            "file.txt:secret",
            "CON",
            "con.txt",
            "COM1",
            "LPT9.log",
            "trailing.",
            "trailing ",
            "bad?name",
        ] {
            assert!(
                root.resolve_for_write(Path::new(unsafe_name)).is_err(),
                "{unsafe_name}"
            );
        }
        assert!(root
            .resolve_for_write(Path::new("обычный файл.txt"))
            .is_ok());
    }

    #[cfg(windows)]
    #[test]
    fn junction_escape_is_rejected_by_effective_path_check() {
        let directory = tempdir().unwrap();
        let root = StorageRoot::create(&directory.path().join("root")).unwrap();
        let outside = directory.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("secret.txt"), "outside").unwrap();
        let link = root.canonical().join("link");
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(&outside)
            .status()
            .unwrap();
        assert!(status.success());
        let error = root
            .resolve_for_read(Path::new("link/secret.txt"))
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn hardened_directory_creation_and_file_deletion_stay_inside_root() {
        let directory = tempdir().unwrap();
        let root = StorageRoot::create(&directory.path().join("root")).unwrap();

        root.create_dir_all(Path::new("projects/nested/output"))
            .unwrap();
        assert!(root.canonical().join("projects/nested/output").is_dir());

        let file = root.canonical().join("projects/nested/output/result.txt");
        fs::write(&file, "result").unwrap();
        root.delete_file(Path::new("projects/nested/output/result.txt"))
            .unwrap();
        assert!(!file.exists());

        assert!(root
            .delete_file(Path::new("projects/nested/output"))
            .is_err());
        assert!(root.canonical().join("projects/nested/output").is_dir());
    }

    #[cfg(windows)]
    #[test]
    fn hardened_operations_do_not_follow_junctions() {
        let directory = tempdir().unwrap();
        let root = StorageRoot::create(&directory.path().join("root")).unwrap();
        let outside = directory.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("secret.txt"), "outside").unwrap();
        let link = root.canonical().join("link");
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(&outside)
            .status()
            .unwrap();
        assert!(status.success());

        assert!(root.create_dir_all(Path::new("link/created")).is_err());
        assert!(!outside.join("created").exists());
        assert!(root.delete_file(Path::new("link/secret.txt")).is_err());
        assert!(outside.join("secret.txt").exists());
    }
}
