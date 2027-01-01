//! Общие примитивы установки локальных сред из интерфейса UAW.
//!
//! Модуль не знает, что именно ставится. Он даёт единый формат прогресса,
//! отменяемый расчёт SHA-256, атомарную запись JSON и запуск дочерних
//! процессов с отменой и ограничением времени.

use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const RUNTIME_INSTALL_CANCELLED: &str = "runtime-install-cancelled: operation was cancelled";

#[derive(Debug, Clone, Serialize)]
pub struct RuntimeInstallProgress {
    pub kind: String,
    pub phase: String,
    pub downloaded: u64,
    pub total: Option<u64>,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct RuntimeSetupPart {
    pub id: String,
    pub label: String,
    pub installed: bool,
    pub integrity: String,
    pub bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct RuntimeSetupStatus {
    pub kind: String,
    pub state: String,
    pub installed: bool,
    pub integrity: String,
    pub removable: bool,
    pub detail: String,
    pub license: String,
    pub version: String,
    pub path: Option<String>,
    pub total_files: u32,
    pub ready_files: u32,
    pub download_total_bytes: u64,
    pub download_remaining_bytes: u64,
    pub min_free_bytes: u64,
    pub min_ram_bytes: u64,
    pub min_vram_bytes: u64,
    pub parts: Vec<RuntimeSetupPart>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RuntimeSetupResult {
    pub kind: String,
    pub installed: bool,
    pub already_installed: bool,
    pub path: String,
    pub bytes_downloaded: u64,
}

pub(crate) fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_millis().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0)
}

pub(crate) fn cancelled_message() -> String {
    RUNTIME_INSTALL_CANCELLED.to_owned()
}

pub(crate) fn is_cancelled(error: &str) -> bool {
    error == RUNTIME_INSTALL_CANCELLED || error == "download cancelled"
}

pub(crate) fn check_cancel(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::SeqCst) {
        Err(cancelled_message())
    } else {
        Ok(())
    }
}

pub(crate) fn sha256_file_cancellable(path: &Path, cancel: &AtomicBool) -> Result<String, String> {
    let mut file =
        File::open(path).map_err(|error| format!("cannot open file for checksum: {error}"))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    loop {
        check_cancel(cancel)?;
        let read = file
            .read(&mut buffer)
            .map_err(|error| format!("checksum read failed: {error}"))?;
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

pub(crate) fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| "state file has no parent directory".to_owned())?;
    fs::create_dir_all(parent)
        .map_err(|error| format!("cannot create state directory: {error}"))?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("state.json");
    let temporary = parent.join(format!(
        ".{file_name}.tmp-{}-{}",
        std::process::id(),
        now_unix_ms()
    ));
    let bytes = serde_json::to_vec_pretty(value).map_err(|error| error.to_string())?;
    fs::write(&temporary, bytes).map_err(|error| format!("cannot write state file: {error}"))?;
    if path.exists() {
        if let Err(error) = fs::remove_file(path) {
            let _ = fs::remove_file(&temporary);
            return Err(format!("cannot replace state file: {error}"));
        }
    }
    if let Err(error) = fs::rename(&temporary, path) {
        let _ = fs::remove_file(&temporary);
        return Err(format!("cannot finalize state file: {error}"));
    }
    Ok(())
}

pub(crate) struct CommandOutcome {
    pub success: bool,
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub cancelled: bool,
    pub timed_out: bool,
}

/// Запускает дочерний процесс с перехватом вывода, отменой и таймаутом.
/// Отмена убивает непосредственно запущенный процесс: pip и tar.exe не
/// создают долгоживущих потомков, которых нужно было бы добивать отдельно.
pub(crate) fn run_command_cancellable(
    program: &Path,
    args: &[String],
    env: &BTreeMap<String, String>,
    cwd: Option<&Path>,
    cancel: &AtomicBool,
    timeout: Duration,
) -> Result<CommandOutcome, String> {
    check_cancel(cancel)?;
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .envs(env);
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command
        .spawn()
        .map_err(|error| format!("cannot start {}: {error}", program.display()))?;
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let stdout_reader = thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut pipe) = stdout_pipe {
            let _ = pipe.read_to_end(&mut bytes);
        }
        bytes
    });
    let stderr_reader = thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut pipe) = stderr_pipe {
            let _ = pipe.read_to_end(&mut bytes);
        }
        bytes
    });
    let started = Instant::now();
    let mut cancelled = false;
    let mut timed_out = false;
    let status = loop {
        if cancel.load(Ordering::SeqCst) {
            cancelled = true;
            let _ = child.kill();
            break child.wait().ok();
        }
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {}
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("cannot wait for {}: {error}", program.display()));
            }
        }
        if started.elapsed() >= timeout {
            timed_out = true;
            let _ = child.kill();
            break child.wait().ok();
        }
        thread::sleep(Duration::from_millis(100));
    };
    let stdout = stdout_reader.join().unwrap_or_default();
    let stderr = stderr_reader.join().unwrap_or_default();
    let code = status.as_ref().and_then(std::process::ExitStatus::code);
    let success = status.is_some_and(|status| status.success());
    Ok(CommandOutcome {
        success,
        code,
        stdout: String::from_utf8_lossy(&stdout).into_owned(),
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
        cancelled,
        timed_out,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancelled_helpers_recognize_both_messages() {
        assert!(is_cancelled(RUNTIME_INSTALL_CANCELLED));
        assert!(is_cancelled("download cancelled"));
        assert!(!is_cancelled("download failed with HTTP status 500"));
    }

    #[test]
    fn checksum_is_cancellable_before_reading() {
        let directory =
            std::env::temp_dir().join(format!("uaw-runtime-install-test-{}", std::process::id()));
        fs::create_dir_all(&directory).expect("temp directory");
        let file = directory.join("data.bin");
        fs::write(&file, b"uaw").expect("fixture");
        let cancel = AtomicBool::new(false);
        assert_eq!(
            sha256_file_cancellable(&file, &cancel).expect("checksum"),
            "0faeb527df070e548277911743e40ba1f4cbf77cbd981c76b1fc8b085b8f756c"
        );
        cancel.store(true, Ordering::SeqCst);
        assert_eq!(
            sha256_file_cancellable(&file, &cancel).unwrap_err(),
            RUNTIME_INSTALL_CANCELLED
        );
        let _ = fs::remove_dir_all(&directory);
    }
}
