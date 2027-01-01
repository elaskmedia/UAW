//! Lifecycle management for locally installed helper engines.
//!
//! The frontend can only ask UAW to start or stop the managed ComfyUI
//! installation. Executable paths, command-line arguments, ports and working
//! directories are chosen by Rust Core and never supplied by the renderer.

use crate::comfy::ComfyService;
use crate::hardware::{find_in_path, find_managed_engine};
use crate::process::{
    external_path, mark_low_integrity_dir, prepare_sandbox_directory, run_bounded,
    sandboxed_environment, ManagedProcess, ProcessSpec, SandboxPolicy,
};
use crate::security::StorageRoot;
use reqwest::blocking::Client;
use serde::Serialize;
use std::collections::VecDeque;
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::net::{Ipv4Addr, TcpListener};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const VERSION_TIMEOUT: Duration = Duration::from_secs(8);
const OUTPUT_LIMIT: usize = 64 * 1024;
const HEALTH_TIMEOUT: Duration = Duration::from_secs(3);
const STARTUP_TIMEOUT: Duration = Duration::from_secs(180);
const LOG_LIMIT: usize = 120;
const LOG_TAIL: usize = 12;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EngineLifecycle {
    NotInstalled,
    Stopped,
    Starting,
    Running,
    Error,
}

impl EngineLifecycle {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotInstalled => "not_installed",
            Self::Stopped => "stopped",
            Self::Starting => "starting",
            Self::Running => "running",
            Self::Error => "error",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct EngineRuntimeStatus {
    pub id: String,
    pub lifecycle: EngineLifecycle,
    pub installed: bool,
    pub executable: Option<String>,
    pub endpoint: Option<String>,
    pub pid: Option<u32>,
    pub started_at_unix_ms: Option<u64>,
    pub detail: String,
    pub log_tail: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct EngineCheck {
    pub id: String,
    pub installed: bool,
    pub executable: Option<String>,
    pub version: Option<String>,
    pub detail: String,
}

struct RuntimeState {
    process: Option<ManagedProcess>,
    status: EngineRuntimeStatus,
    generation: u64,
}

#[derive(Debug, Clone)]
struct ComfyInstall {
    python: PathBuf,
    main_script: PathBuf,
    portable_root: PathBuf,
}

pub struct EngineSupervisor {
    root: StorageRoot,
    comfy: Arc<ComfyService>,
    state: Mutex<RuntimeState>,
    logs: Arc<Mutex<VecDeque<String>>>,
    sandbox_temp: PathBuf,
    comfy_data: PathBuf,
    health_client: Client,
}

impl EngineSupervisor {
    pub fn open(storage_root: &Path, comfy: Arc<ComfyService>) -> Result<Self, String> {
        let root = StorageRoot::create(storage_root).map_err(|error| error.to_string())?;
        let sandbox_temp = root.canonical().join("sandbox-tmp");
        let mut preparation_error = prepare_sandbox_directory(&sandbox_temp).err();
        // ComfyUI removes and recreates its temp directory on startup. Keep all
        // mutable runtime folders outside the read-only engine installation so
        // a sandboxed Low-integrity process can manage them safely.
        let comfy_data = root.canonical().join("engine-data").join("comfyui");
        if preparation_error.is_none() {
            preparation_error = prepare_sandbox_directory(&comfy_data).err();
        }
        let mut status = initial_comfy_status(root.canonical());
        if status.installed {
            if let Some(error) = preparation_error {
                status.lifecycle = EngineLifecycle::Error;
                status.detail = error;
            }
        }
        let health_client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_millis(800))
            .timeout(HEALTH_TIMEOUT)
            .build()
            .map_err(|error| format!("build engine health client: {error}"))?;
        Ok(Self {
            root,
            comfy,
            state: Mutex::new(RuntimeState {
                process: None,
                status,
                generation: 0,
            }),
            logs: Arc::new(Mutex::new(VecDeque::new())),
            sandbox_temp,
            comfy_data,
            health_client,
        })
    }

    /// Starts the UAW-managed ComfyUI portable installation. Calling this for
    /// an already running server is idempotent.
    pub fn start_comfyui(self: &Arc<Self>) -> Result<EngineRuntimeStatus, String> {
        let current = self.refresh_comfy_status();
        {
            let state = self
                .state
                .lock()
                .map_err(|_| "engine state lock poisoned".to_owned())?;
            if state.process.is_some() || state.status.lifecycle == EngineLifecycle::Starting {
                return Ok(with_log(current, self.log_tail()));
            }
        }

        let Some(install) = locate_comfyui(self.root.canonical()) else {
            self.set_status(|status| {
                status.lifecycle = EngineLifecycle::NotInstalled;
                status.installed = false;
                status.executable = None;
                status.endpoint = None;
                status.pid = None;
                status.started_at_unix_ms = None;
                status.detail = "ComfyUI не установлен. Установите портативную сборку.".to_owned();
            })?;
            return Err("ComfyUI не установлен".to_owned());
        };

        self.prepare_comfy_directories()?;
        let port = choose_loopback_port()?;
        let endpoint = format!("http://127.0.0.1:{port}");
        let environment = self.comfy_environment();
        let temp_base = external_path(&self.comfy_data)
            .to_string_lossy()
            .into_owned();
        let output_dir = external_path(&self.comfy_data.join("output"))
            .to_string_lossy()
            .into_owned();
        let input_dir = external_path(&self.comfy_data.join("input"))
            .to_string_lossy()
            .into_owned();
        let user_dir = external_path(&self.comfy_data.join("user"))
            .to_string_lossy()
            .into_owned();
        let previews_dir = external_path(&self.comfy_data.join("previews"))
            .to_string_lossy()
            .into_owned();
        let spec = ProcessSpec {
            program: external_path(&install.python),
            args: vec![
                "-s".to_owned(),
                external_path(&install.main_script)
                    .to_string_lossy()
                    .into_owned(),
                "--windows-standalone-build".to_owned(),
                "--listen".to_owned(),
                "127.0.0.1".to_owned(),
                "--port".to_owned(),
                port.to_string(),
                "--disable-auto-launch".to_owned(),
                "--base-directory".to_owned(),
                temp_base.clone(),
                "--temp-directory".to_owned(),
                temp_base,
                "--output-directory".to_owned(),
                output_dir,
                "--input-directory".to_owned(),
                input_dir,
                "--user-directory".to_owned(),
                user_dir,
                "--previews-directory".to_owned(),
                previews_dir,
            ],
            cwd: external_path(&install.portable_root),
            env: environment,
            sandbox: SandboxPolicy::Restricted,
        };

        if let Ok(mut logs) = self.logs.lock() {
            logs.clear();
        }
        let generation = {
            let mut state = self
                .state
                .lock()
                .map_err(|_| "engine state lock poisoned".to_owned())?;
            if state.process.is_some() || state.status.lifecycle == EngineLifecycle::Starting {
                return Ok(with_log(state.status.clone(), self.log_tail()));
            }
            state.generation = state.generation.wrapping_add(1);
            state.status.lifecycle = EngineLifecycle::Starting;
            state.status.installed = true;
            state.status.executable = Some(install.python.to_string_lossy().into_owned());
            state.status.endpoint = Some(endpoint.clone());
            state.status.pid = None;
            state.status.started_at_unix_ms = Some(now_ms());
            state.status.detail = "Запуск ComfyUI…".to_owned();
            state.generation
        };

        let mut process = match ManagedProcess::spawn(&spec) {
            Ok(process) => process,
            Err(error) => {
                self.fail_start(generation, format!("Не удалось запустить ComfyUI: {error}"))?;
                return Err(format!("Не удалось запустить ComfyUI: {error}"));
            }
        };
        let stdout = process.take_stdout();
        let stderr = process.take_stderr();
        if stdout.is_none() || stderr.is_none() {
            let _ = process.terminate_tree();
            self.fail_start(
                generation,
                "Не удалось подключить журнал ComfyUI".to_owned(),
            )?;
            return Err("Не удалось подключить журнал ComfyUI".to_owned());
        }
        let pid = process.pid();
        {
            let mut state = self
                .state
                .lock()
                .map_err(|_| "engine state lock poisoned".to_owned())?;
            if state.generation != generation || state.status.lifecycle != EngineLifecycle::Starting
            {
                drop(state);
                let _ = process.terminate_tree();
                return Ok(with_log(self.refresh_comfy_status(), self.log_tail()));
            }
            state.process = Some(process);
            state.status.pid = Some(pid);
            state.status.detail = "Ожидание ответа локального сервера…".to_owned();
        }

        if let Err(error) = self.comfy.set_managed_endpoint(Some(&endpoint)) {
            let _ = self.stop_comfyui();
            self.fail_start(generation, error.clone())?;
            return Err(error);
        }
        if let Some(reader) = stdout {
            spawn_log_reader(reader, Arc::clone(&self.logs));
        }
        if let Some(reader) = stderr {
            spawn_log_reader(reader, Arc::clone(&self.logs));
        }

        let supervisor = Arc::clone(self);
        thread::spawn(move || supervisor.watch_comfy_startup(generation, pid, endpoint));
        Ok(with_log(self.refresh_comfy_status(), self.log_tail()))
    }

    pub fn stop_comfyui(&self) -> Result<EngineRuntimeStatus, String> {
        let (process, status) = {
            let mut state = self
                .state
                .lock()
                .map_err(|_| "engine state lock poisoned".to_owned())?;
            state.generation = state.generation.wrapping_add(1);
            let process = state.process.take();
            state.status.lifecycle = if state.status.installed {
                EngineLifecycle::Stopped
            } else {
                EngineLifecycle::NotInstalled
            };
            state.status.endpoint = None;
            state.status.pid = None;
            state.status.started_at_unix_ms = None;
            state.status.detail = if state.status.installed {
                "ComfyUI остановлен".to_owned()
            } else {
                "ComfyUI не установлен".to_owned()
            };
            (process, state.status.clone())
        };
        self.comfy.reset_managed_endpoint();
        if let Some(process) = process {
            process
                .terminate_tree()
                .map_err(|error| format!("Не удалось остановить ComfyUI: {error}"))?;
        }
        Ok(with_log(status, self.log_tail()))
    }

    /// Performs one immediate health request and updates the lifecycle. This is
    /// used by the explicit "Проверить" action in Setup Center.
    pub fn check_comfyui(&self) -> Result<EngineRuntimeStatus, String> {
        let status = self.refresh_comfy_status();
        let endpoint = status
            .endpoint
            .as_deref()
            .ok_or_else(|| "ComfyUI ещё не запущен".to_owned())?;
        self.probe_comfy(endpoint)?;
        let updated = self.set_status(|current| {
            if current.pid.is_some() {
                current.lifecycle = EngineLifecycle::Running;
                current.detail = "Сервер запущен и отвечает.".to_owned();
            }
        })?;
        Ok(with_log(updated, self.log_tail()))
    }

    /// Reconciles the child process without making a network request.
    pub fn refresh_comfy_status(&self) -> EngineRuntimeStatus {
        let status = {
            let Ok(mut state) = self.state.lock() else {
                return EngineRuntimeStatus {
                    id: "comfyui".to_owned(),
                    lifecycle: EngineLifecycle::Error,
                    installed: false,
                    executable: None,
                    endpoint: None,
                    pid: None,
                    started_at_unix_ms: None,
                    detail: "Состояние движка недоступно".to_owned(),
                    log_tail: Vec::new(),
                };
            };
            if let Some(process) = state.process.as_ref() {
                match process.try_wait() {
                    Ok(Some(exit)) => {
                        state.process.take();
                        state.generation = state.generation.wrapping_add(1);
                        state.status.lifecycle = EngineLifecycle::Error;
                        state.status.endpoint = None;
                        state.status.pid = None;
                        state.status.started_at_unix_ms = None;
                        state.status.detail = format!(
                            "ComfyUI завершился с кодом {}. Откройте журнал запуска.",
                            exit.code().unwrap_or(-1)
                        );
                        self.comfy.reset_managed_endpoint();
                    }
                    Ok(None) => {}
                    Err(error) => {
                        state.status.lifecycle = EngineLifecycle::Error;
                        state.status.detail =
                            format!("Не удалось проверить состояние ComfyUI: {error}");
                    }
                }
            }
            state.status.clone()
        };
        with_log(status, self.log_tail())
    }

    /// Checks managed and PATH-installed engines and captures concise version
    /// strings. Each probe is bounded and runs in the restricted sandbox.
    pub fn check_installed_engines(&self) -> Vec<EngineCheck> {
        let mut checks = vec![
            self.check_executable("ffmpeg", &["ffmpeg.exe", "ffmpeg"], &["-version"]),
            self.check_executable("blender", &["blender.exe", "blender"], &["--version"]),
            self.check_executable(
                "freecad",
                &["FreeCADCmd.exe", "freecadcmd.exe", "freecadcmd"],
                &["--version"],
            ),
        ];
        checks.push(match locate_comfyui(self.root.canonical()) {
            Some(install) => EngineCheck {
                id: "comfyui".to_owned(),
                installed: true,
                executable: Some(install.python.to_string_lossy().into_owned()),
                version: None,
                detail: "Найдены python.exe и ComfyUI/main.py".to_owned(),
            },
            None => EngineCheck {
                id: "comfyui".to_owned(),
                installed: false,
                executable: None,
                version: None,
                detail: "Портативная сборка ComfyUI не установлена".to_owned(),
            },
        });
        checks
    }

    pub fn shutdown(&self) {
        let _ = self.stop_comfyui();
    }

    fn watch_comfy_startup(self: Arc<Self>, generation: u64, pid: u32, endpoint: String) {
        let started = Instant::now();
        let mut delay = Duration::from_millis(350);
        loop {
            thread::sleep(delay);
            let status = self.refresh_comfy_status();
            let still_current = self.state.lock().ok().is_some_and(|state| {
                state.generation == generation
                    && state.status.pid == Some(pid)
                    && matches!(
                        state.status.lifecycle,
                        EngineLifecycle::Starting | EngineLifecycle::Running
                    )
            });
            if !still_current {
                return;
            }
            if status.endpoint.is_some() && self.probe_comfy(&endpoint).is_ok() {
                if let Ok(mut state) = self.state.lock() {
                    if state.generation == generation && state.status.pid == Some(pid) {
                        state.status.lifecycle = EngineLifecycle::Running;
                        state.status.detail = "Сервер запущен и отвечает.".to_owned();
                    }
                }
                return;
            }
            if started.elapsed() >= STARTUP_TIMEOUT {
                if let Ok(mut state) = self.state.lock() {
                    if state.generation == generation && state.status.pid == Some(pid) {
                        state.status.lifecycle = EngineLifecycle::Error;
                        state.status.detail =
                            "ComfyUI не ответил за три минуты. Проверьте журнал запуска."
                                .to_owned();
                    }
                }
                return;
            }
            delay = Duration::from_millis(1200);
        }
    }

    fn probe_comfy(&self, endpoint: &str) -> Result<(), String> {
        let url = format!("{}/system_stats", endpoint.trim_end_matches('/'));
        let response = self
            .health_client
            .get(url)
            .send()
            .map_err(|error| format!("ComfyUI не отвечает: {error}"))?;
        if !response.status().is_success() {
            return Err(format!(
                "ComfyUI вернул HTTP {}",
                response.status().as_u16()
            ));
        }
        let mut body = Vec::new();
        response
            .take(64 * 1024 + 1)
            .read_to_end(&mut body)
            .map_err(|error| format!("Не удалось прочитать ответ ComfyUI: {error}"))?;
        if body.len() > 64 * 1024 {
            return Err("Ответ проверки ComfyUI слишком большой".to_owned());
        }
        serde_json::from_slice::<serde_json::Value>(&body)
            .map_err(|error| format!("Некорректный ответ ComfyUI: {error}"))?;
        Ok(())
    }

    fn prepare_comfy_directories(&self) -> Result<(), String> {
        prepare_sandbox_directory(&self.sandbox_temp)?;
        prepare_sandbox_directory(&self.comfy_data)?;
        for name in [
            "output",
            "input",
            "user",
            "previews",
            "temp",
            "models/checkpoints",
        ] {
            let directory = self.comfy_data.join(name);
            fs::create_dir_all(&directory)
                .map_err(|error| format!("Не удалось создать каталог {name}: {error}"))?;
            mark_writable_tree(&directory)?;
        }
        Ok(())
    }

    fn comfy_environment(&self) -> std::collections::BTreeMap<String, String> {
        let mut environment = sandboxed_environment(&self.sandbox_temp);
        environment.insert("PYTHONUNBUFFERED".to_owned(), "1".to_owned());
        environment.insert("PYTHONUTF8".to_owned(), "1".to_owned());
        environment.insert("PYTHONDONTWRITEBYTECODE".to_owned(), "1".to_owned());
        environment
    }

    fn check_executable(&self, id: &str, names: &[&str], args: &[&str]) -> EngineCheck {
        let executable =
            find_managed_engine(self.root.canonical(), id, names).or_else(|| find_in_path(names));
        let Some(executable) = executable else {
            return EngineCheck {
                id: id.to_owned(),
                installed: false,
                executable: None,
                version: None,
                detail: "Исполняемый файл не найден".to_owned(),
            };
        };
        let spec = ProcessSpec {
            program: external_path(&executable),
            args: args.iter().map(|value| (*value).to_owned()).collect(),
            cwd: external_path(executable.parent().unwrap_or_else(|| self.root.canonical())),
            env: sandboxed_environment(&self.sandbox_temp),
            sandbox: SandboxPolicy::Restricted,
        };
        let output = run_bounded(&spec, VERSION_TIMEOUT, OUTPUT_LIMIT);
        let (version, detail) = match output {
            Ok(output) if output.timed_out => {
                (None, "Проверка версии превысила 8 секунд".to_owned())
            }
            Ok(output) if output.status.is_some_and(|status| status.success()) => {
                let text = if output.stdout.iter().any(|byte| !byte.is_ascii_whitespace()) {
                    String::from_utf8_lossy(&output.stdout).into_owned()
                } else {
                    String::from_utf8_lossy(&output.stderr).into_owned()
                };
                let line = text
                    .lines()
                    .map(str::trim)
                    .find(|line| !line.is_empty())
                    .unwrap_or("")
                    .chars()
                    .take(160)
                    .collect::<String>();
                (
                    (!line.is_empty()).then_some(line),
                    "Проверка запуска прошла успешно".to_owned(),
                )
            }
            Ok(output) => (
                None,
                format!(
                    "Файл найден, но проверка завершилась с кодом {}",
                    output.status.and_then(|status| status.code()).unwrap_or(-1)
                ),
            ),
            Err(error) => (None, format!("Не удалось запустить проверку: {error}")),
        };
        EngineCheck {
            id: id.to_owned(),
            installed: true,
            executable: Some(executable.to_string_lossy().into_owned()),
            version,
            detail,
        }
    }

    fn fail_start(&self, generation: u64, detail: String) -> Result<(), String> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| "engine state lock poisoned".to_owned())?;
        if state.generation == generation {
            state.status.lifecycle = EngineLifecycle::Error;
            state.status.endpoint = None;
            state.status.pid = None;
            state.status.started_at_unix_ms = None;
            state.status.detail = detail;
            self.comfy.reset_managed_endpoint();
        }
        Ok(())
    }

    fn set_status<F>(&self, update: F) -> Result<EngineRuntimeStatus, String>
    where
        F: FnOnce(&mut EngineRuntimeStatus),
    {
        let mut state = self
            .state
            .lock()
            .map_err(|_| "engine state lock poisoned".to_owned())?;
        update(&mut state.status);
        Ok(state.status.clone())
    }

    fn log_tail(&self) -> Vec<String> {
        self.logs
            .lock()
            .map(|logs| logs.iter().rev().take(LOG_TAIL).rev().cloned().collect())
            .unwrap_or_default()
    }
}

fn initial_comfy_status(root: &Path) -> EngineRuntimeStatus {
    match locate_comfyui(root) {
        Some(install) => EngineRuntimeStatus {
            id: "comfyui".to_owned(),
            lifecycle: EngineLifecycle::Stopped,
            installed: true,
            executable: Some(install.python.to_string_lossy().into_owned()),
            endpoint: None,
            pid: None,
            started_at_unix_ms: None,
            detail: "ComfyUI установлен и готов к запуску".to_owned(),
            log_tail: Vec::new(),
        },
        None => EngineRuntimeStatus {
            id: "comfyui".to_owned(),
            lifecycle: EngineLifecycle::NotInstalled,
            installed: false,
            executable: None,
            endpoint: None,
            pid: None,
            started_at_unix_ms: None,
            detail: "ComfyUI не установлен".to_owned(),
            log_tail: Vec::new(),
        },
    }
}

fn locate_comfyui(root: &Path) -> Option<ComfyInstall> {
    let python = find_managed_engine(root, "comfyui", &["python.exe", "python"])?;
    let main_script = find_managed_engine(root, "comfyui", &["main.py"])?;
    let comfy_dir = main_script.parent()?;
    let mut portable_root = comfy_dir.parent()?.to_path_buf();
    if !python.starts_with(&portable_root) {
        portable_root = python.parent()?.parent()?.to_path_buf();
    }
    Some(ComfyInstall {
        python,
        main_script,
        portable_root,
    })
}

fn choose_loopback_port() -> Result<u16, String> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .map_err(|error| format!("Не удалось выбрать локальный порт: {error}"))?;
    let port = listener
        .local_addr()
        .map_err(|error| format!("Не удалось определить локальный порт: {error}"))?
        .port();
    drop(listener);
    (port != 0)
        .then_some(port)
        .ok_or_else(|| "Операционная система вернула нулевой порт".to_owned())
}

fn mark_writable_tree(directory: &Path) -> Result<(), String> {
    mark_low_integrity_dir(directory).map_err(|error| {
        format!(
            "Не удалось подготовить каталог {}: {error}",
            directory.display()
        )
    })?;
    let entries = fs::read_dir(directory)
        .map_err(|error| format!("Не удалось прочитать {}: {error}", directory.display()))?;
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_symlink() {
            continue;
        }
        let path = entry.path();
        if kind.is_dir() {
            mark_writable_tree(&path)?;
        } else if kind.is_file() {
            mark_low_integrity_dir(&path).map_err(|error| {
                format!("Не удалось подготовить файл {}: {error}", path.display())
            })?;
        }
    }
    Ok(())
}

fn spawn_log_reader<R: Read + Send + 'static>(reader: R, logs: Arc<Mutex<VecDeque<String>>>) {
    thread::spawn(move || {
        for line in BufReader::new(reader).lines().map_while(Result::ok) {
            let clean = line
                .chars()
                .filter(|character| !character.is_control() || *character == '\t')
                .take(260)
                .collect::<String>();
            let clean = clean.trim();
            if clean.is_empty() {
                continue;
            }
            if let Ok(mut buffer) = logs.lock() {
                if buffer.len() >= LOG_LIMIT {
                    buffer.pop_front();
                }
                buffer.push_back(clean.to_owned());
            }
        }
    });
}

fn with_log(mut status: EngineRuntimeStatus, log_tail: Vec<String>) -> EngineRuntimeStatus {
    status.log_tail = log_tail;
    status
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_standard_comfyui_portable_layout() {
        let dir = tempfile::tempdir().expect("tempdir");
        let portable = dir
            .path()
            .join("engines")
            .join("comfyui")
            .join("ComfyUI_windows_portable");
        fs::create_dir_all(portable.join("python_embeded")).expect("python dir");
        fs::create_dir_all(portable.join("ComfyUI")).expect("comfy dir");
        fs::write(portable.join("python_embeded").join("python.exe"), b"test").expect("python");
        fs::write(portable.join("ComfyUI").join("main.py"), b"test").expect("main");
        let install = locate_comfyui(dir.path()).expect("install");
        assert_eq!(install.portable_root, portable);
        assert!(install.main_script.ends_with("ComfyUI/main.py"));
    }

    #[test]
    fn allocates_a_nonzero_loopback_port() {
        assert_ne!(choose_loopback_port().expect("port"), 0);
    }

    #[test]
    fn missing_comfyui_is_reported_as_not_installed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let comfy = Arc::new(ComfyService::new(None).expect("service"));
        let supervisor = EngineSupervisor::open(dir.path(), comfy).expect("supervisor");
        let status = supervisor.refresh_comfy_status();
        assert_eq!(status.lifecycle, EngineLifecycle::NotInstalled);
        assert!(!status.installed);
        assert!(status.endpoint.is_none());
    }

    #[test]
    fn comfy_runtime_data_stays_outside_engine_installation() {
        let dir = tempfile::tempdir().expect("tempdir");
        let comfy = Arc::new(ComfyService::new(None).expect("service"));
        let supervisor = EngineSupervisor::open(dir.path(), comfy).expect("supervisor");
        supervisor
            .prepare_comfy_directories()
            .expect("runtime directories");
        let root = dir.path().canonicalize().expect("canonical root");
        assert_eq!(
            supervisor.comfy_data,
            root.join("engine-data").join("comfyui")
        );
        assert!(!supervisor.comfy_data.starts_with(root.join("engines")));
        for name in ["output", "input", "user", "previews", "temp"] {
            assert!(supervisor.comfy_data.join(name).is_dir(), "{name}");
        }
    }

    #[test]
    fn unavailable_sandbox_does_not_abort_comfyui_supervisor_startup() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(dir.path().join("sandbox-tmp"), b"not a directory")
            .expect("block sandbox directory");
        let portable = dir
            .path()
            .join("engines")
            .join("comfyui")
            .join("ComfyUI_windows_portable");
        fs::create_dir_all(portable.join("python_embeded")).expect("python dir");
        fs::create_dir_all(portable.join("ComfyUI")).expect("comfy dir");
        fs::write(portable.join("python_embeded").join("python.exe"), b"test")
            .expect("python placeholder");
        fs::write(portable.join("ComfyUI").join("main.py"), b"test").expect("main placeholder");

        let comfy = Arc::new(ComfyService::new(None).expect("service"));
        let supervisor =
            Arc::new(EngineSupervisor::open(dir.path(), comfy).expect("supervisor still opens"));
        let status = supervisor.refresh_comfy_status();
        assert_eq!(status.lifecycle, EngineLifecycle::Error);
        assert!(status.detail.contains("Не удалось подготовить каталог"));

        let error = supervisor
            .start_comfyui()
            .expect_err("start must explain the unavailable sandbox");
        assert!(error.contains("Не удалось подготовить каталог"));
    }
}
