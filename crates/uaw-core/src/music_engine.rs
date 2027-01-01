//! Lifecycle management for the optional local ACE-Step 1.5 engine.
//!
//! The renderer only asks UAW to start or stop the engine. The installation
//! directory, interpreter, arguments, loopback port and model profile are
//! chosen by Rust Core. The process runs with the restricted Low-integrity
//! helper token and receives no cloud credentials.

use crate::engine_supervisor::EngineLifecycle;
use crate::process::{
    external_path, prepare_sandbox_directory, sandboxed_environment, ManagedProcess, ProcessSpec,
    SandboxPolicy,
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

pub const ACE_STEP_ENGINE: &str = "ACE-Step 1.5";
pub const ACE_STEP_VERSION: &str = "1.5.0";
pub const ACE_STEP_COMMIT: &str = "2e59c9d00d62c86ddb3d3b779203a20663f001f7";
pub const ACE_STEP_MODEL_REPO: &str = "ACE-Music/Ace-Step1.5";
pub const ACE_STEP_MODEL_REVISION: &str = "19671f406d603126926c1b7e2adc169acbcade22";
pub const ACE_STEP_LM_REPO: &str = "ACE-Music/acestep-5Hz-lm-0.6B";
pub const ACE_STEP_LM_REVISION: &str = "148d8ea0225bdab342ee1ae3a354275ccd60ca80";
pub const ACE_STEP_PROFILE: &str = "acestep-v15-turbo + acestep-5Hz-lm-0.6B";
pub const ACE_STEP_LICENSE: &str = "MIT";

const LOG_LIMIT: usize = 140;
const LOG_TAIL: usize = 14;
const STARTUP_TIMEOUT: Duration = Duration::from_secs(300);
const HEALTH_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Serialize)]
pub struct MusicEngineStatus {
    pub id: String,
    pub lifecycle: EngineLifecycle,
    pub installed: bool,
    pub executable: Option<String>,
    pub endpoint: Option<String>,
    pub pid: Option<u32>,
    pub started_at_unix_ms: Option<u64>,
    pub detail: String,
    pub log_tail: Vec<String>,
    pub home: Option<String>,
    pub model_profile: String,
    pub model_license: String,
}

struct RuntimeState {
    process: Option<ManagedProcess>,
    status: MusicEngineStatus,
    generation: u64,
}

pub struct MusicEngine {
    root: StorageRoot,
    state: Mutex<RuntimeState>,
    logs: Arc<Mutex<VecDeque<String>>>,
    sandbox_temp: PathBuf,
    data_dir: PathBuf,
    health_client: Client,
}

impl MusicEngine {
    pub fn open(storage_root: &Path) -> Result<Self, String> {
        let root = StorageRoot::create(storage_root).map_err(|error| error.to_string())?;
        let sandbox_temp = root.canonical().join("sandbox-tmp");
        // An unavailable sandbox must not abort the whole desktop. The error
        // is shown in the engine status and `start` retries the preparation.
        let preparation_error = prepare_sandbox_directory(&sandbox_temp).err();
        let data_dir = root.canonical().join("engine-data").join("acestep");
        let mut status = initial_status(root.canonical());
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
            .map_err(|error| format!("build ACE-Step health client: {error}"))?;
        Ok(Self {
            root,
            state: Mutex::new(RuntimeState {
                process: None,
                status,
                generation: 0,
            }),
            logs: Arc::new(Mutex::new(VecDeque::new())),
            sandbox_temp,
            data_dir,
            health_client,
        })
    }

    pub fn status(&self) -> MusicEngineStatus {
        let _ = self.refresh();
        self.with_logs(
            self.state
                .lock()
                .map(|state| state.status.clone())
                .unwrap_or_else(|_| unavailable_status()),
        )
    }

    pub fn endpoint(&self) -> Option<String> {
        let _ = self.refresh();
        self.state
            .lock()
            .ok()
            .and_then(|state| state.status.endpoint.clone())
    }

    pub fn start(self: &Arc<Self>) -> Result<MusicEngineStatus, String> {
        let _ = self.status();
        {
            let state = self
                .state
                .lock()
                .map_err(|_| "ACE-Step state lock poisoned".to_owned())?;
            if state.process.is_some() || state.status.lifecycle == EngineLifecycle::Starting {
                return Ok(self.with_logs(state.status.clone()));
            }
        }
        let Some(install) = locate_acestep_home(self.root.canonical()) else {
            return Err(
                "ACE-Step 1.5 не установлен. Нажмите «Установить» на экране музыки или в разделе «Оборудование и движки»."
                    .to_owned(),
            );
        };
        prepare_sandbox_directory(&self.sandbox_temp)?;
        self.prepare_directories(&install)?;
        let port = choose_loopback_port()?;
        let endpoint = format!("http://127.0.0.1:{port}");
        let environment = self.engine_environment(&install, port);
        let script = external_path(&install.join("acestep").join("api_server.py"));
        let spec = ProcessSpec {
            program: external_path(&install.join("python_embeded").join("python.exe")),
            args: vec![
                "-X".to_owned(),
                "utf8".to_owned(),
                script.to_string_lossy().into_owned(),
                "--host".to_owned(),
                "127.0.0.1".to_owned(),
                "--port".to_owned(),
                port.to_string(),
                "--lm-model-path".to_owned(),
                "acestep-5Hz-lm-0.6B".to_owned(),
            ],
            cwd: external_path(&install),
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
                .map_err(|_| "ACE-Step state lock poisoned".to_owned())?;
            if state.process.is_some() || state.status.lifecycle == EngineLifecycle::Starting {
                return Ok(self.with_logs(state.status.clone()));
            }
            state.generation = state.generation.wrapping_add(1);
            state.status.lifecycle = EngineLifecycle::Starting;
            state.status.installed = true;
            state.status.executable = Some(spec.program.to_string_lossy().into_owned());
            state.status.home = Some(install.to_string_lossy().into_owned());
            state.status.endpoint = Some(endpoint.clone());
            state.status.pid = None;
            state.status.started_at_unix_ms = Some(now_ms());
            state.status.detail = "Запуск ACE-Step 1.5 и загрузка локальных моделей…".to_owned();
            state.generation
        };
        let mut process = match ManagedProcess::spawn(&spec) {
            Ok(process) => process,
            Err(error) => {
                let detail = format!("Не удалось запустить ACE-Step: {error}");
                self.fail_start(generation, detail.clone())?;
                return Err(detail);
            }
        };
        let stdout = process.take_stdout();
        let stderr = process.take_stderr();
        if stdout.is_none() || stderr.is_none() {
            let _ = process.terminate_tree();
            let detail = "Не удалось подключить журнал ACE-Step".to_owned();
            self.fail_start(generation, detail.clone())?;
            return Err(detail);
        }
        let pid = process.pid();
        {
            let mut state = self
                .state
                .lock()
                .map_err(|_| "ACE-Step state lock poisoned".to_owned())?;
            if state.generation != generation || state.status.lifecycle != EngineLifecycle::Starting
            {
                drop(state);
                let _ = process.terminate_tree();
                return Ok(self.status());
            }
            state.process = Some(process);
            state.status.pid = Some(pid);
            state.status.detail = "Ожидание ответа локального API ACE-Step…".to_owned();
        }
        if let Some(reader) = stdout {
            spawn_log_reader(reader, Arc::clone(&self.logs));
        }
        if let Some(reader) = stderr {
            spawn_log_reader(reader, Arc::clone(&self.logs));
        }
        let engine = Arc::clone(self);
        thread::spawn(move || engine.watch_startup(generation, endpoint));
        Ok(self.status())
    }

    pub fn stop(&self) -> Result<MusicEngineStatus, String> {
        self.stop_with_detail("ACE-Step остановлен")
    }

    /// Stops the managed server because a running generation was cancelled or
    /// exceeded its time limit. ACE-Step 1.5 has no public cancel endpoint, so
    /// stopping the process is the only way to release the GPU immediately.
    pub fn interrupt(&self) -> Result<MusicEngineStatus, String> {
        self.stop_with_detail("ACE-Step остановлен для прерывания задания")
    }

    fn stop_with_detail(&self, detail: &str) -> Result<MusicEngineStatus, String> {
        let process = {
            let mut state = self
                .state
                .lock()
                .map_err(|_| "ACE-Step state lock poisoned".to_owned())?;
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
                detail.to_owned()
            } else {
                "ACE-Step 1.5 не установлен".to_owned()
            };
            process
        };
        if let Some(process) = process {
            process
                .terminate_tree()
                .map_err(|error| format!("Не удалось остановить ACE-Step: {error}"))?;
        }
        Ok(self.status())
    }

    pub fn shutdown(&self) {
        let _ = self.stop();
    }

    fn refresh(&self) -> Result<(), String> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| "ACE-Step state lock poisoned".to_owned())?;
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
                        "ACE-Step завершился с кодом {}. Откройте журнал запуска.",
                        exit.code().unwrap_or(-1)
                    );
                }
                Ok(None) => {}
                Err(error) => {
                    state.status.lifecycle = EngineLifecycle::Error;
                    state.status.detail =
                        format!("Не удалось проверить состояние ACE-Step: {error}");
                }
            }
        }
        Ok(())
    }

    fn watch_startup(self: Arc<Self>, generation: u64, endpoint: String) {
        let started = Instant::now();
        loop {
            thread::sleep(Duration::from_secs(2));
            let still_starting = self
                .state
                .lock()
                .map(|state| {
                    state.generation == generation
                        && state.status.lifecycle == EngineLifecycle::Starting
                })
                .unwrap_or(false);
            if !still_starting {
                return;
            }
            if let Ok(response) = self.health_client.get(format!("{endpoint}/health")).send() {
                let ok = response.status().is_success()
                    && response
                        .json::<serde_json::Value>()
                        .ok()
                        .and_then(|value| {
                            value
                                .pointer("/data/status")
                                .and_then(serde_json::Value::as_str)
                                .map(|status| status == "ok")
                        })
                        .unwrap_or(false);
                if ok {
                    if let Ok(mut state) = self.state.lock() {
                        if state.generation == generation {
                            state.status.lifecycle = EngineLifecycle::Running;
                            state.status.detail =
                                "ACE-Step 1.5 готов. Генерация идёт только на этом компьютере."
                                    .to_owned();
                        }
                    }
                    return;
                }
            }
            if started.elapsed() >= STARTUP_TIMEOUT {
                let _ = self.fail_start(
                    generation,
                    "ACE-Step не ответил за 5 минут. Проверьте журнал запуска и свободную память."
                        .to_owned(),
                );
                return;
            }
        }
    }

    fn fail_start(&self, generation: u64, detail: String) -> Result<(), String> {
        let process = {
            let mut state = self
                .state
                .lock()
                .map_err(|_| "ACE-Step state lock poisoned".to_owned())?;
            if state.generation != generation {
                return Ok(());
            }
            state.generation = state.generation.wrapping_add(1);
            state.status.lifecycle = EngineLifecycle::Error;
            state.status.endpoint = None;
            state.status.pid = None;
            state.status.started_at_unix_ms = None;
            state.status.detail = detail;
            state.process.take()
        };
        if let Some(process) = process {
            let _ = process.terminate_tree();
        }
        Ok(())
    }

    fn prepare_directories(&self, install: &Path) -> Result<(), String> {
        prepare_sandbox_directory(&self.data_dir)?;
        for child in [
            "tmp",
            "triton",
            "torchinductor",
            "api_audio",
            "hf-home",
            "hf-modules",
        ] {
            let directory = self.data_dir.join(child);
            prepare_sandbox_directory(&directory)?;
        }
        // The pinned API server hard-codes its dispatcher cache under
        // <install>/.cache/acestep and does not expose an override. Prepare
        // only that cache subtree for the Low-integrity worker so the rest of
        // the installation keeps its normal write protection.
        let cache_root = install.join(".cache").join("acestep");
        prepare_sandbox_directory(&cache_root)?;
        // ACE-Step refreshes its Python model definition in this directory
        // on startup. Only the pinned DiT directory is writable by the worker.
        let dit_dir = install.join("checkpoints").join("acestep-v15-turbo");
        if dit_dir.is_dir() {
            prepare_sandbox_directory(&dit_dir)?;
        }
        Ok(())
    }

    fn engine_environment(
        &self,
        install: &Path,
        port: u16,
    ) -> std::collections::BTreeMap<String, String> {
        let mut env = sandboxed_environment(&self.sandbox_temp);
        let py = install.join("python_embeded");
        let path_separator = ";";
        let path_parts = [
            py.clone(),
            py.join("Scripts"),
            py.join("Lib")
                .join("site-packages")
                .join("torch")
                .join("lib"),
            std::env::var_os("SystemRoot")
                .map(PathBuf::from)
                .map(|root| root.join("System32"))
                .unwrap_or_else(|| PathBuf::from(r"C:\Windows\System32")),
        ];
        let path = path_parts
            .iter()
            .map(|part| external_path(part).to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join(path_separator);
        let tmp = external_path(&self.data_dir.join("tmp"))
            .to_string_lossy()
            .into_owned();
        let insert =
            |env: &mut std::collections::BTreeMap<String, String>, key: &str, value: String| {
                env.insert(key.to_owned(), value);
            };
        insert(&mut env, "PATH", path);
        insert(&mut env, "ACESTEP_API_HOST", "127.0.0.1".to_owned());
        insert(&mut env, "ACESTEP_API_PORT", port.to_string());
        insert(
            &mut env,
            "ACESTEP_CONFIG_PATH",
            "acestep-v15-turbo".to_owned(),
        );
        insert(
            &mut env,
            "ACESTEP_LM_MODEL_PATH",
            "acestep-5Hz-lm-0.6B".to_owned(),
        );
        insert(&mut env, "ACESTEP_LM_BACKEND", "pt".to_owned());
        insert(&mut env, "ACESTEP_INIT_LLM", "true".to_owned());
        insert(&mut env, "ACESTEP_OFFLOAD_TO_CPU", "true".to_owned());
        insert(&mut env, "ACESTEP_LM_OFFLOAD_TO_CPU", "true".to_owned());
        insert(&mut env, "ACESTEP_USE_FLASH_ATTENTION", "false".to_owned());
        insert(&mut env, "ACESTEP_TMPDIR", tmp.clone());
        insert(&mut env, "TEMP", tmp.clone());
        insert(&mut env, "TMP", tmp);
        insert(
            &mut env,
            "TRITON_CACHE_DIR",
            external_path(&self.data_dir.join("triton"))
                .to_string_lossy()
                .into_owned(),
        );
        insert(
            &mut env,
            "TORCHINDUCTOR_CACHE_DIR",
            external_path(&self.data_dir.join("torchinductor"))
                .to_string_lossy()
                .into_owned(),
        );
        insert(
            &mut env,
            "HF_HOME",
            external_path(&self.data_dir.join("hf-home"))
                .to_string_lossy()
                .into_owned(),
        );
        insert(
            &mut env,
            "HF_MODULES_CACHE",
            external_path(&self.data_dir.join("hf-modules"))
                .to_string_lossy()
                .into_owned(),
        );
        // Local Mode must not contact Hugging Face or send telemetry. Models
        // are placed into the managed checkpoints directory beforehand.
        insert(&mut env, "HF_HUB_OFFLINE", "1".to_owned());
        insert(&mut env, "TRANSFORMERS_OFFLINE", "1".to_owned());
        insert(&mut env, "HF_HUB_DISABLE_TELEMETRY", "1".to_owned());
        insert(&mut env, "TOKENIZERS_PARALLELISM", "false".to_owned());
        insert(&mut env, "PYTHONUNBUFFERED", "1".to_owned());
        insert(&mut env, "PYTHONIOENCODING", "utf-8".to_owned());
        env
    }

    fn with_logs(&self, mut status: MusicEngineStatus) -> MusicEngineStatus {
        status.log_tail = self
            .logs
            .lock()
            .map(|logs| logs.iter().rev().take(LOG_TAIL).rev().cloned().collect())
            .unwrap_or_default();
        status
    }
}

fn contains_install(path: &Path) -> bool {
    path.join("python_embeded").join("python.exe").is_file()
        && path.join("acestep").join("api_server.py").is_file()
}

/// Находит установленный портативный ACE-Step 1.5 (без запуска процесса).
pub fn locate_acestep_home(root: &Path) -> Option<PathBuf> {
    if let Some(home) = std::env::var_os("UAW_ACESTEP_HOME") {
        let candidate = PathBuf::from(home);
        if contains_install(&candidate) {
            return Some(candidate);
        }
    }
    let engines = root.join("engines");
    for child in ["acestep", "ace-step", "ACE-Step-1.5"] {
        let candidate = engines.join(child);
        if contains_install(&candidate) {
            return Some(candidate);
        }
    }
    if let Ok(entries) = fs::read_dir(&engines) {
        for entry in entries.flatten() {
            let path = entry.path();
            if contains_install(&path) {
                return Some(path);
            }
            if let Ok(children) = fs::read_dir(&path) {
                for child in children.flatten() {
                    if contains_install(&child.path()) {
                        return Some(child.path());
                    }
                }
            }
        }
    }
    None
}

fn initial_status(root: &Path) -> MusicEngineStatus {
    let home = locate_acestep_home(root);
    let installed = home.is_some();
    MusicEngineStatus {
        id: "acestep".to_owned(),
        lifecycle: if installed {
            EngineLifecycle::Stopped
        } else {
            EngineLifecycle::NotInstalled
        },
        installed,
        executable: home.as_ref().map(|path| {
            path.join("python_embeded")
                .join("python.exe")
                .to_string_lossy()
                .into_owned()
        }),
        endpoint: None,
        pid: None,
        started_at_unix_ms: None,
        detail: if installed {
            "ACE-Step 1.5 установлен и остановлен".to_owned()
        } else {
            "ACE-Step 1.5 не установлен. Нажмите «Установить» на экране музыки или в разделе «Оборудование и движки».".to_owned()
        },
        log_tail: Vec::new(),
        home: home.map(|path| path.to_string_lossy().into_owned()),
        model_profile: ACE_STEP_PROFILE.to_owned(),
        model_license: ACE_STEP_LICENSE.to_owned(),
    }
}

fn unavailable_status() -> MusicEngineStatus {
    MusicEngineStatus {
        id: "acestep".to_owned(),
        lifecycle: EngineLifecycle::Error,
        installed: false,
        executable: None,
        endpoint: None,
        pid: None,
        started_at_unix_ms: None,
        detail: "Состояние ACE-Step недоступно".to_owned(),
        log_tail: Vec::new(),
        home: None,
        model_profile: ACE_STEP_PROFILE.to_owned(),
        model_license: ACE_STEP_LICENSE.to_owned(),
    }
}

fn choose_loopback_port() -> Result<u16, String> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .map_err(|error| format!("cannot choose loopback port: {error}"))?;
    listener
        .local_addr()
        .map(|address| address.port())
        .map_err(|error| format!("cannot read loopback port: {error}"))
}

fn spawn_log_reader<R: Read + Send + 'static>(reader: R, logs: Arc<Mutex<VecDeque<String>>>) {
    thread::spawn(move || {
        for line in BufReader::new(reader).lines().map_while(Result::ok) {
            let clean = line
                .chars()
                .filter(|character| !character.is_control() || *character == '\t')
                .take(320)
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
    fn unavailable_sandbox_does_not_abort_music_engine_startup() {
        let directory = tempfile::tempdir().expect("tempdir");
        // A regular file where the sandbox directory belongs makes preparation
        // fail without changing ACLs on the test machine.
        fs::write(directory.path().join("sandbox-tmp"), b"not a directory")
            .expect("block sandbox directory");
        let install = directory.path().join("engines").join("acestep");
        fs::create_dir_all(install.join("python_embeded")).expect("python dir");
        fs::create_dir_all(install.join("acestep")).expect("acestep dir");
        fs::write(install.join("python_embeded").join("python.exe"), b"test")
            .expect("python placeholder");
        fs::write(install.join("acestep").join("api_server.py"), b"test")
            .expect("server placeholder");

        let engine = Arc::new(MusicEngine::open(directory.path()).expect("engine opens"));
        let status = engine.status();
        assert_eq!(status.lifecycle, EngineLifecycle::Error);
        assert!(status.detail.contains("Не удалось подготовить каталог"));

        let error = engine
            .start()
            .expect_err("start must explain the unavailable sandbox");
        assert!(error.contains("Не удалось подготовить каталог"));
        assert!(error.contains("песочниц") || error.contains("изолированного движка"));
    }
}
