//! Обнаружение и запуск уже установленной Ollama.
//!
//! Модуль ничего не скачивает и не устанавливает: он только ищет
//! установленный исполняемый файл и, если сервер Ollama не отвечает,
//! пытается запустить его и дождаться готовности.

use serde::Serialize;
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub const OLLAMA_HOST: &str = "127.0.0.1";
pub const OLLAMA_PORT: u16 = 11434;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct OllamaEnsure {
    pub installed: bool,
    pub running: bool,
    pub started: bool,
    pub executable: Option<String>,
    pub detail: String,
}

fn user_install_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        dirs.push(PathBuf::from(local).join("Programs").join("Ollama"));
    }
    if let Ok(profile) = std::env::var("USERPROFILE") {
        dirs.push(
            PathBuf::from(profile)
                .join("AppData")
                .join("Local")
                .join("Programs")
                .join("Ollama"),
        );
    }
    dirs
}

fn path_dirs() -> Vec<PathBuf> {
    std::env::var_os("PATH")
        .map(|value| std::env::split_paths(&value).collect())
        .unwrap_or_default()
}

/// Ищет tray-приложение «ollama app.exe», затем CLI «ollama.exe» в заданных каталогах.
pub fn locate_in(dirs: &[PathBuf]) -> Option<PathBuf> {
    for dir in dirs {
        for name in ["ollama app.exe", "ollama.exe"] {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

pub fn locate_ollama() -> Option<PathBuf> {
    let mut dirs = user_install_dirs();
    dirs.extend(path_dirs());
    locate_in(&dirs)
}

/// Проверяет, что порт сервера Ollama принимает TCP-соединения.
pub fn is_listening() -> bool {
    let Ok(addrs) = (OLLAMA_HOST, OLLAMA_PORT).to_socket_addrs() else {
        return false;
    };
    for addr in addrs {
        if TcpStream::connect_timeout(&addr, Duration::from_millis(400)).is_ok() {
            return true;
        }
    }
    false
}

#[cfg(windows)]
fn spawn_detached(exe: &Path, serve: bool) -> std::io::Result<()> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut command = Command::new(exe);
    if serve {
        command.arg("serve");
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map(|_| ())
}

#[cfg(not(windows))]
fn spawn_detached(exe: &Path, serve: bool) -> std::io::Result<()> {
    let mut command = Command::new(exe);
    if serve {
        command.arg("serve");
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
}

/// Возвращает состояние Ollama; если она установлена, но не отвечает,
/// пытается запустить её и ждёт готовности до 15 секунд.
pub fn ensure_ollama() -> OllamaEnsure {
    if is_listening() {
        return OllamaEnsure {
            installed: true,
            running: true,
            started: false,
            executable: locate_ollama().map(|path| path.display().to_string()),
            detail: "Ollama is already listening on 127.0.0.1:11434".to_owned(),
        };
    }
    let Some(exe) = locate_ollama() else {
        return OllamaEnsure {
            installed: false,
            running: false,
            started: false,
            executable: None,
            detail: "Ollama executable was not found in PATH or %LOCALAPPDATA%\\Programs\\Ollama"
                .to_owned(),
        };
    };
    let exe_text = exe.display().to_string();
    let is_tray_app = exe
        .file_name()
        .map(|name| name.to_string_lossy().to_lowercase().contains("app"))
        .unwrap_or(false);
    if let Err(error) = spawn_detached(&exe, !is_tray_app) {
        return OllamaEnsure {
            installed: true,
            running: false,
            started: false,
            executable: Some(exe_text),
            detail: format!("failed to start Ollama: {error}"),
        };
    }
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(300));
        if is_listening() {
            return OllamaEnsure {
                installed: true,
                running: true,
                started: true,
                executable: Some(exe_text),
                detail: "Ollama was started and is listening on 127.0.0.1:11434".to_owned(),
            };
        }
    }
    OllamaEnsure {
        installed: true,
        running: false,
        started: true,
        executable: Some(exe_text),
        detail: "Ollama was launched but did not start listening within 15 seconds".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locate_prefers_tray_app_then_cli() {
        let dir = std::env::temp_dir().join(format!("uaw-ollama-locate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        assert_eq!(locate_in(std::slice::from_ref(&dir)), None);
        std::fs::write(dir.join("ollama.exe"), b"stub").expect("write stub");
        assert_eq!(
            locate_in(std::slice::from_ref(&dir)),
            Some(dir.join("ollama.exe"))
        );
        std::fs::write(dir.join("ollama app.exe"), b"stub").expect("write stub");
        assert_eq!(
            locate_in(std::slice::from_ref(&dir)),
            Some(dir.join("ollama app.exe"))
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
