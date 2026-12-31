//! Обнаружение и запуск уже установленной Ollama.
//!
//! Модуль ничего не скачивает и не устанавливает: он только ищет
//! установленный исполняемый файл и, если сервер Ollama не отвечает,
//! пытается запустить его и дождаться готовности.

use serde::Serialize;
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

pub const OLLAMA_HOST: &str = "127.0.0.1";
pub const OLLAMA_PORT: u16 = 11434;

/// Каталог моделей, который UAW передаёт запускаемому ей серверу Ollama
/// через переменную OLLAMA_MODELS. None — каталог Ollama по умолчанию.
static MODELS_DIR: OnceLock<Mutex<Option<PathBuf>>> = OnceLock::new();

/// Запоминает каталог моделей Ollama внутри папки данных UAW.
pub fn set_models_dir(directory: Option<PathBuf>) {
    let lock = MODELS_DIR.get_or_init(|| Mutex::new(None));
    if let Ok(mut guard) = lock.lock() {
        *guard = directory;
    }
}

/// Каталог моделей Ollama, настроенный для запускаемых UAW серверов.
pub fn configured_models_dir() -> Option<PathBuf> {
    let lock = MODELS_DIR.get()?;
    lock.lock().ok().and_then(|guard| guard.clone())
}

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

/// Ищет именно серверный исполняемый файл `ollama.exe`. Панель
/// `ollama app.exe` может открыть окно, но не поднять сервер, если её
/// запустили не из интерактивного сеанса, поэтому для автозапуска нужен CLI.
pub fn locate_ollama_server() -> Option<PathBuf> {
    let mut dirs = user_install_dirs();
    dirs.extend(path_dirs());
    locate_cli_in(&dirs)
}

fn locate_cli_in(dirs: &[PathBuf]) -> Option<PathBuf> {
    for dir in dirs {
        let candidate = dir.join("ollama.exe");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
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

/// Проверяет, что локальный HTTP API Ollama уже отвечает на `/api/version`.
/// Порт может открыться заметно раньше: при первом старте Ollama несколько
/// секунд ищет видеокарты, и до этого запросы к API завершаются таймаутом.
fn version_endpoint_responds(base_url: &str) -> bool {
    let Ok(client) = reqwest::blocking::Client::builder()
        .no_proxy()
        .connect_timeout(Duration::from_millis(700))
        .timeout(Duration::from_secs(2))
        .redirect(reqwest::redirect::Policy::none())
        .build()
    else {
        return false;
    };
    match client
        .get(format!("{}/api/version", base_url.trim_end_matches('/')))
        .send()
    {
        Ok(response) if response.status().is_success() => response
            .json::<serde_json::Value>()
            .ok()
            .and_then(|value| {
                value
                    .get("version")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
            })
            .is_some_and(|version| !version.is_empty()),
        _ => false,
    }
}

/// Признак полной готовности Ollama: порт слушает и API отвечает.
pub fn is_ready() -> bool {
    version_endpoint_responds(&format!("http://{OLLAMA_HOST}:{OLLAMA_PORT}"))
}

fn wait_until_ready(deadline: Instant) -> bool {
    loop {
        if is_listening() && is_ready() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(400));
    }
}

#[cfg(windows)]
fn spawn_detached(exe: &Path, serve: bool) -> std::io::Result<()> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut command = Command::new(exe);
    if serve {
        command.arg("serve");
    }
    apply_models_dir(&mut command);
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
    apply_models_dir(&mut command);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
}

/// Передаёт серверу Ollama каталог моделей UAW, если он уже существует:
/// до переноса моделей и без него Ollama использует свой каталог по умолчанию.
fn apply_models_dir(command: &mut Command) {
    if let Some(directory) = configured_models_dir() {
        if directory.is_dir() {
            command.env("OLLAMA_MODELS", directory);
        }
    }
}

/// Возвращает состояние Ollama; если она установлена, но не отвечает,
/// пытается запустить её и ждёт готовности до 15 секунд.
pub fn ensure_ollama() -> OllamaEnsure {
    if is_listening() {
        // Сервер мог открыть порт раньше, чем закончил поиск GPU.
        if wait_until_ready(Instant::now() + Duration::from_secs(60)) {
            return OllamaEnsure {
                installed: true,
                running: true,
                started: false,
                executable: locate_ollama().map(|path| path.display().to_string()),
                detail: "Ollama is already listening on 127.0.0.1:11434".to_owned(),
            };
        }
        return OllamaEnsure {
            installed: true,
            running: false,
            started: false,
            executable: locate_ollama().map(|path| path.display().to_string()),
            detail:
                "Ollama opened its port but the HTTP API did not become ready within 60 seconds"
                    .to_owned(),
        };
    }
    let Some(exe) = locate_ollama_server().or_else(locate_ollama) else {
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
    // После установки Ollama запускает себя сама. Даём этому экземпляру шанс
    // подняться, чтобы не создавать второй процесс приложения.
    let grace_deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < grace_deadline {
        if is_listening() {
            if wait_until_ready(Instant::now() + Duration::from_secs(60)) {
                return OllamaEnsure {
                    installed: true,
                    running: true,
                    started: false,
                    executable: Some(exe_text),
                    detail: "Ollama was already starting and is ready".to_owned(),
                };
            }
            return OllamaEnsure {
                installed: true,
                running: false,
                started: false,
                executable: Some(exe_text),
                detail:
                    "Ollama opened its port but the HTTP API did not become ready within 60 seconds"
                        .to_owned(),
            };
        }
        std::thread::sleep(Duration::from_millis(300));
    }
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
    if wait_until_ready(Instant::now() + Duration::from_secs(60)) {
        return OllamaEnsure {
            installed: true,
            running: true,
            started: true,
            executable: Some(exe_text),
            detail: "Ollama was started and is ready on 127.0.0.1:11434".to_owned(),
        };
    }
    OllamaEnsure {
        installed: true,
        running: false,
        started: true,
        executable: Some(exe_text),
        detail: "Ollama was launched but the HTTP API did not become ready within 60 seconds"
            .to_owned(),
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
        assert_eq!(
            locate_cli_in(std::slice::from_ref(&dir)),
            Some(dir.join("ollama.exe"))
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn readiness_requires_a_successful_version_response() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock server");
        let address = listener.local_addr().expect("mock address");
        let server = std::thread::spawn(move || {
            for response_body in ["{\"version\":\"9.9.9\"}", "not json"] {
                let (mut stream, _) = listener.accept().expect("accept readiness probe");
                let mut request = [0u8; 1024];
                let _ = stream.read(&mut request);
                let body = response_body.as_bytes();
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(body);
            }
        });
        let base = format!("http://{address}");
        assert!(version_endpoint_responds(&base));
        assert!(!version_endpoint_responds(&base));
        server.join().expect("mock server completed");
    }
}
