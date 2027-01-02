use crate::config::{PythonConfig, ValidatedConfig};
use crate::logging::StructuredLogger;
use crate::process::{ManagedProcess, ProcessSpec, ProcessState, SandboxPolicy};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

pub const CONTRACT_VERSION: &str = "1.0";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectionState {
    Starting,
    Ready,
    Failed(String),
    Shutdown,
}

#[derive(Debug)]
pub enum IpcError {
    NotRunning,
    InvalidRequest(String),
    MessageTooLarge,
    Timeout,
    UnexpectedEof,
    ProtocolViolation(String),
    Remote { code: i64, message: String },
    Io(String),
}

impl std::fmt::Display for IpcError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotRunning => write!(formatter, "IPC connection is not running"),
            Self::InvalidRequest(message) => write!(formatter, "invalid IPC request: {message}"),
            Self::MessageTooLarge => write!(formatter, "IPC message exceeds the P0 limit"),
            Self::Timeout => write!(formatter, "IPC request timed out"),
            Self::UnexpectedEof => write!(formatter, "Python protocol stream reached EOF"),
            Self::ProtocolViolation(message) => {
                write!(formatter, "IPC protocol violation: {message}")
            }
            Self::Remote { code, message } => write!(
                formatter,
                "Python returned JSON-RPC error {code}: {message}"
            ),
            Self::Io(message) => write!(formatter, "IPC I/O error: {message}"),
        }
    }
}

impl std::error::Error for IpcError {}

#[derive(Debug)]
pub enum BoundedLine {
    Line(Vec<u8>),
    TooLarge,
    Eof,
    Unterminated(Vec<u8>),
}

pub fn read_bounded_line<R: BufRead>(reader: &mut R, max_bytes: usize) -> io::Result<BoundedLine> {
    let mut buffer = Vec::new();
    let mut overflow = false;
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            if overflow {
                return Ok(BoundedLine::TooLarge);
            }
            return Ok(if buffer.is_empty() {
                BoundedLine::Eof
            } else {
                BoundedLine::Unterminated(buffer)
            });
        }
        if let Some(newline) = available.iter().position(|byte| *byte == b'\n') {
            let content = &available[..newline];
            if overflow || buffer.len() + content.len() > max_bytes {
                reader.consume(newline + 1);
                return Ok(BoundedLine::TooLarge);
            }
            buffer.extend_from_slice(content);
            reader.consume(newline + 1);
            return Ok(BoundedLine::Line(buffer));
        }
        let length = available.len();
        if !overflow {
            if buffer.len() + length > max_bytes {
                overflow = true;
                buffer.clear();
            } else {
                buffer.extend_from_slice(available);
            }
        }
        reader.consume(length);
    }
}

pub struct PythonRuntime {
    process: Arc<ManagedProcess>,
    stdin: Arc<Mutex<File>>,
    events: Receiver<StreamEvent>,
    stderr_lines: Arc<Mutex<Vec<String>>>,
    state: ConnectionState,
    config: PythonConfig,
    logger: StructuredLogger,
    next_id: AtomicU64,
}

enum StreamEvent {
    Line(Vec<u8>),
    TooLarge,
    Eof,
    Io(String),
}

struct RuntimePaths {
    python: PathBuf,
    source_dir: PathBuf,
}

impl PythonRuntime {
    pub fn start(config: &ValidatedConfig, logger: StructuredLogger) -> Result<Self, IpcError> {
        let paths = resolve_paths(&config.python).map_err(IpcError::Io)?;
        let spec = build_process_spec(&paths, &config.python);
        logger.log(
            "info",
            "rust-core",
            "python.spawn_requested",
            json!({"module": config.python.module}),
        );
        let mut process =
            ManagedProcess::spawn(&spec).map_err(|error| IpcError::Io(error.to_string()))?;
        let stdin = process_take_stdin(&mut process)?;
        let stdout = process_take_stdout(&mut process)?;
        let stderr = process_take_stderr(&mut process)?;
        let process = Arc::new(process);
        let max_message_bytes = config.python.max_message_bytes;

        // Bounded transport queue: a noisy child must apply backpressure rather
        // than grow Rust Core memory without limit while no request is active.
        let (event_sender, events) = mpsc::sync_channel(64);
        thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                match read_bounded_line(&mut reader, max_message_bytes) {
                    Ok(BoundedLine::Line(line)) => {
                        if event_sender.send(StreamEvent::Line(line)).is_err() {
                            break;
                        }
                    }
                    Ok(BoundedLine::TooLarge) => {
                        let _ = event_sender.send(StreamEvent::TooLarge);
                        break;
                    }
                    Ok(BoundedLine::Eof | BoundedLine::Unterminated(_)) => {
                        let _ = event_sender.send(StreamEvent::Eof);
                        break;
                    }
                    Err(error) => {
                        let _ = event_sender.send(StreamEvent::Io(error.to_string()));
                        break;
                    }
                }
            }
        });

        let stderr_lines = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&stderr_lines);
        let stderr_logger = logger.clone();
        let stderr_limit = max_message_bytes;
        thread::spawn(move || {
            let mut reader = BufReader::new(stderr);
            loop {
                match read_bounded_line(&mut reader, stderr_limit) {
                    Ok(BoundedLine::Line(line)) => {
                        let text = String::from_utf8_lossy(strip_cr(&line)).into_owned();
                        if let Ok(mut captured) = captured.lock() {
                            if captured.len() < 256 {
                                captured.push(text.clone());
                            }
                        }
                        let (level, event, fields) = safe_stderr_record(&text);
                        stderr_logger.log(level, "python-orchestrator", event, fields);
                    }
                    Ok(BoundedLine::TooLarge) => {
                        stderr_logger.log(
                            "error",
                            "python-orchestrator",
                            "python.stderr_too_large",
                            json!({}),
                        );
                        break;
                    }
                    Ok(BoundedLine::Eof | BoundedLine::Unterminated(_)) => break,
                    Err(_) => break,
                }
            }
        });

        let mut runtime = Self {
            process,
            stdin: Arc::new(Mutex::new(stdin)),
            events,
            stderr_lines,
            state: ConnectionState::Starting,
            config: config.python.clone(),
            logger,
            next_id: AtomicU64::new(1),
        };
        let started = Instant::now();
        let hello = runtime.request_with_timeout(
            "uaw.hello",
            json!({"contract_version": CONTRACT_VERSION}),
            config.python.hello_timeout_ms,
        );
        match hello {
            Ok(Value::Object(result))
                if result.get("contract_version").and_then(Value::as_str)
                    == Some(CONTRACT_VERSION)
                    && result.get("runtime").and_then(Value::as_str)
                        == Some("uaw-orchestrator")
                    && result
                        .get("python_version")
                        .and_then(Value::as_str)
                        .is_some_and(|version| version.starts_with("3.13.")) =>
            {
                runtime.state = ConnectionState::Ready;
                runtime.logger.log(
                    "info",
                    "rust-core",
                    "python.ready",
                    json!({"pid": runtime.pid(), "startup_ms": started.elapsed().as_millis() as u64}),
                );
                Ok(runtime)
            }
            Ok(_) => Err(runtime.fail("hello result did not match the P0 contract")),
            Err(error) => Err(runtime.fail_with(error)),
        }
    }

    pub fn pid(&self) -> u32 {
        self.process.pid()
    }

    pub fn state(&self) -> &ConnectionState {
        &self.state
    }

    pub fn refresh_state(&mut self) {
        if matches!(self.state, ConnectionState::Ready) {
            if let Ok(Some(status)) = self.process.try_wait() {
                self.state = ConnectionState::Failed(format!(
                    "Python process exited with code {:?}",
                    status.code()
                ));
            }
        }
    }

    pub fn health(&mut self) -> Result<Value, IpcError> {
        let result = self.request("uaw.health", json!({"contract_version": CONTRACT_VERSION}))?;
        match &result {
            Value::Object(map)
                if map.get("contract_version").and_then(Value::as_str)
                    == Some(CONTRACT_VERSION)
                    && map.get("status").and_then(Value::as_str) == Some("ok") =>
            {
                Ok(result)
            }
            _ => Err(self.fail("health result did not match the P0 contract")),
        }
    }

    pub fn request(&mut self, method: &str, params: Value) -> Result<Value, IpcError> {
        self.request_with_timeout(method, params, self.config.request_timeout_ms)
    }

    fn request_with_timeout(
        &mut self,
        method: &str,
        params: Value,
        timeout_ms: u64,
    ) -> Result<Value, IpcError> {
        if !matches!(
            self.state,
            ConnectionState::Starting | ConnectionState::Ready
        ) {
            return Err(IpcError::NotRunning);
        }
        let id = format!("p0-{}", self.next_id.fetch_add(1, Ordering::Relaxed));
        let request = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        let request_started = Instant::now();
        let timeout = Duration::from_millis(timeout_ms);
        let mut bytes = serde_json::to_vec(&request)
            .map_err(|error| IpcError::InvalidRequest(error.to_string()))?;
        if bytes.len() > self.config.max_message_bytes {
            return Err(self.fail_with(IpcError::MessageTooLarge));
        }
        bytes.push(b'\n');
        let writer = Arc::clone(&self.stdin);
        let (write_sender, write_receiver) = mpsc::channel();
        thread::spawn(move || {
            let result = match writer.lock() {
                Ok(mut stdin) => stdin
                    .write_all(&bytes)
                    .and_then(|_| stdin.flush())
                    .map_err(|error| error.to_string()),
                Err(_) => Err("stdin lock poisoned".to_owned()),
            };
            let _ = write_sender.send(result);
        });
        match write_receiver.recv_timeout(timeout) {
            Ok(Ok(())) => {}
            Ok(Err(message)) => return Err(self.fail_with(IpcError::Io(message))),
            Err(RecvTimeoutError::Timeout) => return Err(self.fail_with(IpcError::Timeout)),
            Err(RecvTimeoutError::Disconnected) => {
                return Err(self.fail_with(IpcError::Io("writer channel disconnected".to_owned())))
            }
        }

        let remaining = timeout.saturating_sub(request_started.elapsed());
        if remaining.is_zero() {
            return Err(self.fail_with(IpcError::Timeout));
        }
        let response = self.await_response(&id, remaining, method)?;
        self.logger.log(
            "info",
            "rust-core",
            "ipc.request.completed",
            json!({"method": method, "id": id}),
        );
        response
    }

    fn await_response(
        &mut self,
        id: &str,
        timeout: Duration,
        method: &str,
    ) -> Result<Result<Value, IpcError>, IpcError> {
        let started = Instant::now();
        loop {
            let remaining = timeout.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                return Err(self.fail_with(IpcError::Timeout));
            }
            match self.events.recv_timeout(remaining) {
                Ok(StreamEvent::Line(bytes)) => {
                    let value: Value = match serde_json::from_slice(strip_cr(&bytes)) {
                        Ok(value) => value,
                        Err(_) => {
                            return Err(self.fail_with(IpcError::ProtocolViolation(
                                "stdout line is not JSON".to_owned(),
                            )))
                        }
                    };
                    let object = match value.as_object() {
                        Some(object) => object,
                        None => {
                            return Err(self.fail_with(IpcError::ProtocolViolation(
                                "protocol message is not an object".to_owned(),
                            )))
                        }
                    };
                    if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
                        return Err(self.fail_with(IpcError::ProtocolViolation(
                            "jsonrpc must be 2.0".to_owned(),
                        )));
                    }
                    if object.get("method").is_some() && object.get("id").is_none() {
                        let valid = object.len() == 3
                            && object.get("method").and_then(Value::as_str).is_some()
                            && object.get("params").and_then(Value::as_object).is_some();
                        if valid {
                            continue;
                        }
                        return Err(self.fail_with(IpcError::ProtocolViolation(
                            "invalid notification envelope".to_owned(),
                        )));
                    }
                    if object.get("id").and_then(Value::as_str) != Some(id) {
                        return Err(self.fail_with(IpcError::ProtocolViolation(
                            "response id is unknown".to_owned(),
                        )));
                    }
                    if let Some(error) = object.get("error") {
                        if object.contains_key("result")
                            || object.len() != 3
                            || error.as_object().is_some_and(|value| value.len() != 2)
                        {
                            return Err(self.fail_with(IpcError::ProtocolViolation(
                                "invalid error response envelope".to_owned(),
                            )));
                        }
                        let code = error.get("code").and_then(Value::as_i64).ok_or_else(|| {
                            self.fail_with(IpcError::ProtocolViolation(
                                "error code is missing".to_owned(),
                            ))
                        })?;
                        let message =
                            error
                                .get("message")
                                .and_then(Value::as_str)
                                .ok_or_else(|| {
                                    self.fail_with(IpcError::ProtocolViolation(
                                        "error message is missing".to_owned(),
                                    ))
                                })?;
                        return Ok(Err(IpcError::Remote {
                            code,
                            message: message.to_owned(),
                        }));
                    }
                    if object.len() != 3 {
                        return Err(self.fail_with(IpcError::ProtocolViolation(
                            "response contains undeclared fields".to_owned(),
                        )));
                    }
                    let result = object.get("result").cloned().ok_or_else(|| {
                        self.fail_with(IpcError::ProtocolViolation(
                            "response has neither result nor error".to_owned(),
                        ))
                    })?;
                    if !valid_method_result(method, &result) {
                        return Err(self.fail_with(IpcError::ProtocolViolation(
                            "result does not match the P0 contract".to_owned(),
                        )));
                    }
                    return Ok(Ok(result));
                }
                Ok(StreamEvent::TooLarge) => {
                    return Err(self.fail_with(IpcError::MessageTooLarge));
                }
                Ok(StreamEvent::Eof) => return Err(self.fail_with(IpcError::UnexpectedEof)),
                Ok(StreamEvent::Io(message)) => {
                    return Err(self.fail_with(IpcError::Io(message)));
                }
                Err(RecvTimeoutError::Timeout) => {
                    return Err(self.fail_with(IpcError::Timeout));
                }
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(self.fail_with(IpcError::UnexpectedEof));
                }
            }
        }
    }

    pub fn shutdown(&mut self) -> Result<(), IpcError> {
        if matches!(self.state, ConnectionState::Shutdown) {
            return Ok(());
        }
        if !matches!(self.state, ConnectionState::Ready) {
            return Err(IpcError::NotRunning);
        }
        let response = self.request_with_timeout(
            "uaw.shutdown",
            json!({"contract_version": CONTRACT_VERSION}),
            self.config.shutdown_timeout_ms,
        )?;
        if response.get("accepted").and_then(Value::as_bool) != Some(true) {
            return Err(self.fail("shutdown result did not match the P0 contract"));
        }
        let exited = self
            .process
            .wait_timeout(Duration::from_millis(self.config.shutdown_timeout_ms))
            .map_err(|error| IpcError::Io(error.to_string()))?
            .is_some();
        // Even after a graceful parent exit, terminate any residual descendants
        // that remained in the Core-owned Job Object.
        let _ = self.process.terminate_tree();
        if !exited {
            self.logger.log(
                "warn",
                "rust-core",
                "python.shutdown_forced",
                json!({"pid": self.pid()}),
            );
        }
        self.state = ConnectionState::Shutdown;
        self.logger.log(
            "info",
            "rust-core",
            "python.stopped",
            json!({"pid": self.pid()}),
        );
        Ok(())
    }

    pub fn process_state(&self) -> ProcessState {
        match self.process.try_wait() {
            Ok(Some(status)) => ProcessState::Exited(status.code()),
            Ok(None) => ProcessState::Running,
            Err(error) => ProcessState::Failed(error.to_string()),
        }
    }

    pub fn stderr_lines(&self) -> Vec<String> {
        self.stderr_lines
            .lock()
            .expect("stderr lock poisoned")
            .clone()
    }

    fn fail(&mut self, message: &str) -> IpcError {
        self.fail_with(IpcError::ProtocolViolation(message.to_owned()))
    }

    fn fail_with(&mut self, error: IpcError) -> IpcError {
        let message = error.to_string();
        self.state = ConnectionState::Failed(message.clone());
        let _ = self.process.terminate_tree();
        self.logger.log(
            "error",
            "rust-core",
            "ipc.failed",
            json!({"reason": message}),
        );
        error
    }
}

fn valid_method_result(method: &str, result: &Value) -> bool {
    let Some(object) = result.as_object() else {
        return false;
    };
    match method {
        "uaw.hello" => {
            object.len() == 3
                && object.get("contract_version").and_then(Value::as_str) == Some(CONTRACT_VERSION)
                && object.get("runtime").and_then(Value::as_str) == Some("uaw-orchestrator")
                && object
                    .get("python_version")
                    .and_then(Value::as_str)
                    .is_some_and(|version| version.starts_with("3.13."))
        }
        "uaw.health" => {
            object.len() == 2
                && object.get("contract_version").and_then(Value::as_str) == Some(CONTRACT_VERSION)
                && object.get("status").and_then(Value::as_str) == Some("ok")
        }
        "uaw.shutdown" => {
            object.len() == 1 && object.get("accepted").and_then(Value::as_bool) == Some(true)
        }
        _ => false,
    }
}

fn safe_stderr_record(text: &str) -> (&'static str, &'static str, Value) {
    let Ok(value) = serde_json::from_str::<Value>(text) else {
        return ("warn", "python.stderr.unstructured", json!({}));
    };
    let level = match value.get("level").and_then(Value::as_str) {
        Some("trace") => "trace",
        Some("debug") => "debug",
        Some("info") => "info",
        Some("warn") => "warn",
        Some("error") => "error",
        _ => "warn",
    };
    let event = match value.get("event").and_then(Value::as_str) {
        Some("runtime.started") => "runtime.started",
        Some("runtime.stopped") => "runtime.stopped",
        Some("ipc.eof") => "ipc.eof",
        Some("ipc.invalid_json") => "ipc.invalid_json",
        Some("ipc.message_too_large") => "ipc.message_too_large",
        Some("ipc.internal_error") => "ipc.internal_error",
        Some("runtime.unhandled_exception") => "runtime.unhandled_exception",
        Some("ipc.notification.ignored") => "ipc.notification.ignored",
        _ => "python.diagnostic",
    };
    let mut fields = serde_json::Map::new();
    if let Some(version) = value.get("contract_version").and_then(Value::as_str) {
        if version.len() <= 32 {
            fields.insert("contract_version".to_owned(), json!(version));
        }
    }
    if let Some(traceback) = value.get("traceback").and_then(Value::as_str) {
        fields.insert(
            "traceback".to_owned(),
            json!(traceback.chars().take(8_000).collect::<String>()),
        );
    }
    (level, event, Value::Object(fields))
}

fn strip_cr(bytes: &[u8]) -> &[u8] {
    bytes.strip_suffix(b"\r").unwrap_or(bytes)
}

fn process_take_stdin(process: &mut ManagedProcess) -> Result<File, IpcError> {
    process
        .take_stdin()
        .ok_or_else(|| IpcError::Io("child stdin is unavailable".to_owned()))
}

fn process_take_stdout(process: &mut ManagedProcess) -> Result<File, IpcError> {
    process
        .take_stdout()
        .ok_or_else(|| IpcError::Io("child stdout is unavailable".to_owned()))
}

fn process_take_stderr(process: &mut ManagedProcess) -> Result<File, IpcError> {
    process
        .take_stderr()
        .ok_or_else(|| IpcError::Io("child stderr is unavailable".to_owned()))
}

fn resolve_paths(config: &PythonConfig) -> Result<RuntimePaths, String> {
    let python = config
        .executable
        .clone()
        .or_else(|| std::env::var_os("UAW_PYTHON_EXECUTABLE").map(PathBuf::from))
        .or_else(|| find_repo_file(".venv/Scripts/python.exe"))
        .ok_or_else(|| {
            "Python 3.13 from .venv was not found; set UAW_PYTHON_EXECUTABLE".to_owned()
        })?;
    if !python.is_file() {
        return Err(format!(
            "Python executable does not exist: {}",
            python.display()
        ));
    }
    let source_dir = config
        .source_dir
        .clone()
        .or_else(|| std::env::var_os("UAW_ORCHESTRATOR_SOURCE").map(PathBuf::from))
        .or_else(|| find_repo_dir("apps/orchestrator"))
        .ok_or_else(|| "Python Orchestrator source directory was not found".to_owned())?;
    let module_root = config.module.split('.').next().unwrap_or_default();
    if !source_dir.join(module_root).is_dir() {
        return Err(format!(
            "Python module root '{module_root}' is missing in {}",
            source_dir.display()
        ));
    }
    Ok(RuntimePaths { python, source_dir })
}

fn find_repo_file(relative: &str) -> Option<PathBuf> {
    search_roots()
        .into_iter()
        .map(|root| root.join(relative))
        .find(|path| path.is_file())
}

fn find_repo_dir(relative: &str) -> Option<PathBuf> {
    search_roots()
        .into_iter()
        .map(|root| root.join(relative))
        .find(|path| path.is_dir())
}

fn search_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Ok(mut current) = std::env::current_dir() {
        loop {
            roots.push(current.clone());
            if !current.pop() {
                break;
            }
        }
    }
    if let Ok(executable) = std::env::current_exe() {
        let mut current = executable.parent().map(Path::to_path_buf);
        while let Some(path) = current {
            roots.push(path.clone());
            current = path.parent().map(Path::to_path_buf);
        }
    }
    let manifest_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    if let Some(workspace) = manifest_root.parent().and_then(Path::parent) {
        roots.push(workspace.to_path_buf());
    }
    roots
}

fn build_process_spec(paths: &RuntimePaths, config: &PythonConfig) -> ProcessSpec {
    let mut env = BTreeMap::new();
    for key in ["SYSTEMROOT", "WINDIR", "TEMP", "TMP", "COMSPEC", "PATHEXT"] {
        if let Some(value) = std::env::var_os(key) {
            env.insert(key.to_owned(), value.to_string_lossy().into_owned());
        }
    }
    let system_root = env
        .get("SYSTEMROOT")
        .cloned()
        .unwrap_or_else(|| "C:\\Windows".to_owned());
    let python_dir = paths.python.parent().unwrap_or(Path::new("C:\\Windows"));
    env.insert(
        "PATH".to_owned(),
        format!("{};{system_root}\\System32", python_dir.display()),
    );
    env.insert("PYTHONUTF8".to_owned(), "1".to_owned());
    env.insert("PYTHONIOENCODING".to_owned(), "utf-8".to_owned());
    env.insert("PYTHONDONTWRITEBYTECODE".to_owned(), "1".to_owned());
    env.insert(
        "PYTHONPATH".to_owned(),
        paths.source_dir.to_string_lossy().into_owned(),
    );
    ProcessSpec {
        program: paths.python.clone(),
        args: vec!["-B".to_owned(), "-m".to_owned(), config.module.clone()],
        cwd: paths.source_dir.clone(),
        env,
        sandbox: SandboxPolicy::Inherit,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn bounded_line_rejects_oversized_input_without_unbounded_buffer() {
        let mut cursor = Cursor::new(b"123456789\n".to_vec());
        assert!(matches!(
            read_bounded_line(&mut cursor, 4).unwrap(),
            BoundedLine::TooLarge
        ));
    }

    #[test]
    fn bounded_line_reports_eof_and_incomplete_line() {
        let mut empty = Cursor::new(Vec::<u8>::new());
        assert!(matches!(
            read_bounded_line(&mut empty, 8).unwrap(),
            BoundedLine::Eof
        ));
        let mut partial = Cursor::new(b"abc".to_vec());
        assert!(matches!(
            read_bounded_line(&mut partial, 8).unwrap(),
            BoundedLine::Unterminated(_)
        ));
    }
}
