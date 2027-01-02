use crate::hardware::{GpuKind, HardwareReport};
use crate::ollama_setup::{ensure_ollama, OLLAMA_HOST, OLLAMA_PORT};
use crate::runtime::{read_bounded_line, BoundedLine};
use reqwest::blocking::{Client, Response};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufReader, Read};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const GIB: u64 = 1_073_741_824;
const MAX_PULL_LINE_BYTES: usize = 1024 * 1024;
const MAX_ERROR_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Copy)]
struct OllamaModelSpec {
    id: &'static str,
    display_name: &'static str,
    parameters: &'static str,
    size_bytes: u64,
    min_ram_bytes: u64,
    recommended_vram_bytes: u64,
}

const MODEL_CATALOG: &[OllamaModelSpec] = &[
    OllamaModelSpec {
        id: "qwen2.5:1.5b",
        display_name: "Qwen2.5 1.5B",
        parameters: "1.5B",
        size_bytes: 986_048_512,
        min_ram_bytes: 4 * GIB,
        recommended_vram_bytes: 2 * GIB,
    },
    OllamaModelSpec {
        id: "qwen2.5:3b",
        display_name: "Qwen2.5 3B",
        parameters: "3B",
        size_bytes: 1_929_903_008,
        min_ram_bytes: 8 * GIB,
        recommended_vram_bytes: 4 * GIB,
    },
    OllamaModelSpec {
        id: "qwen2.5:7b",
        display_name: "Qwen2.5 7B",
        parameters: "7B",
        size_bytes: 4_683_073_952,
        min_ram_bytes: 12 * GIB,
        recommended_vram_bytes: 6 * GIB,
    },
    OllamaModelSpec {
        id: "qwen2.5:14b",
        display_name: "Qwen2.5 14B",
        parameters: "14B",
        size_bytes: 8_988_110_688,
        min_ram_bytes: 16 * GIB,
        recommended_vram_bytes: 10 * GIB,
    },
];

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct OllamaModelCatalogEntry {
    pub id: String,
    pub display_name: String,
    pub parameters: String,
    pub size_bytes: u64,
    pub min_ram_bytes: u64,
    pub recommended_vram_bytes: u64,
    pub source_url: String,
    pub recommended: bool,
    pub installed: bool,
    /// Своя уже скачанная модель, подключённая из папки UAW.
    #[serde(default)]
    pub custom: bool,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub sha256: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct OllamaModelCatalogView {
    pub recommended_id: String,
    pub ollama_running: bool,
    pub installed_models: Vec<String>,
    pub entries: Vec<OllamaModelCatalogEntry>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct OllamaModelPullProgress {
    pub model: String,
    pub phase: String,
    pub completed_bytes: Option<u64>,
    pub total_bytes: Option<u64>,
    pub percent: Option<f64>,
    pub done: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct OllamaModelPullResult {
    pub model: String,
    pub installed: bool,
    pub total_bytes: u64,
}

#[derive(Default)]
pub struct ModelPullRegistry {
    cancellations: Mutex<HashMap<String, Arc<AtomicBool>>>,
}

impl ModelPullRegistry {
    pub fn register(&self, model: &str) -> Result<Arc<AtomicBool>, String> {
        catalog_spec(model)?;
        let mut cancellations = self
            .cancellations
            .lock()
            .map_err(|_| "model pull registry lock poisoned".to_owned())?;
        if cancellations.contains_key(model) {
            return Err("model download is already active".to_owned());
        }
        let token = Arc::new(AtomicBool::new(false));
        cancellations.insert(model.to_owned(), Arc::clone(&token));
        Ok(token)
    }

    pub fn cancel(&self, model: &str) -> bool {
        let Ok(cancellations) = self.cancellations.lock() else {
            return false;
        };
        let Some(token) = cancellations.get(model) else {
            return false;
        };
        token.store(true, Ordering::SeqCst);
        true
    }

    pub fn release(&self, model: &str, token: &Arc<AtomicBool>) -> bool {
        let Ok(mut cancellations) = self.cancellations.lock() else {
            return false;
        };
        let matches = cancellations
            .get(model)
            .is_some_and(|registered| Arc::ptr_eq(registered, token));
        if matches {
            cancellations.remove(model);
        }
        matches
    }
}

pub fn catalog_view(
    hardware: Option<&HardwareReport>,
    ollama_running: bool,
    installed_models: &[String],
) -> OllamaModelCatalogView {
    let ram_bytes = hardware.and_then(|report| report.ram_bytes);
    let vram_bytes = hardware.and_then(dedicated_vram_bytes);
    let recommended_id = recommend_model_id(ram_bytes, vram_bytes).to_owned();
    let entries = MODEL_CATALOG
        .iter()
        .map(|spec| OllamaModelCatalogEntry {
            id: spec.id.to_owned(),
            display_name: spec.display_name.to_owned(),
            parameters: spec.parameters.to_owned(),
            size_bytes: spec.size_bytes,
            min_ram_bytes: spec.min_ram_bytes,
            recommended_vram_bytes: spec.recommended_vram_bytes,
            source_url: "https://ollama.com/library/qwen2.5".to_owned(),
            recommended: spec.id == recommended_id,
            installed: installed_models.iter().any(|name| name == spec.id),
            custom: false,
            path: None,
            sha256: None,
        })
        .collect();
    OllamaModelCatalogView {
        recommended_id,
        ollama_running,
        installed_models: installed_models.to_vec(),
        entries,
    }
}

pub fn list_installed_models() -> Result<Vec<String>, String> {
    let client = local_client(Some(Duration::from_secs(5)))?;
    let response = client
        .get(format!("http://{OLLAMA_HOST}:{OLLAMA_PORT}/api/tags"))
        .send()
        .map_err(|error| format!("Ollama model list request failed: {error}"))?;
    let value = parse_json_response(response)?;
    let mut models = Vec::new();
    if let Some(items) = value.get("models").and_then(Value::as_array) {
        for item in items {
            if let Some(name) = item.get("name").and_then(Value::as_str) {
                models.push(name.to_owned());
            }
        }
    }
    models.sort();
    Ok(models)
}

pub fn pull_model<F>(
    model: &str,
    cancel: Arc<AtomicBool>,
    on_progress: F,
) -> Result<OllamaModelPullResult, String>
where
    F: FnMut(&OllamaModelPullProgress) -> Result<(), String>,
{
    let ensure = ensure_ollama();
    if !ensure.running {
        return Err(format!("Ollama is not ready: {}", ensure.detail));
    }
    let base_url = format!("http://{OLLAMA_HOST}:{OLLAMA_PORT}");
    pull_with_retry_from(&base_url, model, cancel, on_progress)
}

const PULL_ATTEMPTS: u32 = 5;

fn is_permanent_pull_error(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    [
        "cancelled",
        "not in the uaw catalog",
        "not enough disk space",
        "progress line is too large",
        "invalid progress",
        "non-utf-8",
        "http 400",
        "http 401",
        "http 403",
        "http 404",
        "http 405",
        "http 413",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn is_transient_pull_error(error: &str) -> bool {
    if is_permanent_pull_error(error) {
        return false;
    }
    let lower = error.to_ascii_lowercase();
    [
        "timed out",
        "timeout",
        "connection",
        "no such host",
        "lookup ",
        "name resolution",
        "server misbehaving",
        "network is unreachable",
        "i/o timeout",
        "context deadline exceeded",
        "tls handshake",
        "stream failed",
        "closed the stream",
        "unexpected eof",
        "broken pipe",
        "reset by peer",
        "error sending request",
        "http 429",
        "http 500",
        "http 502",
        "http 503",
        "http 504",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

/// Загружает модель с автоматическими повторами после сетевых сбоев.
/// Ollama хранит уже полученные части в своих blob-файлах, поэтому повторная
/// попытка продолжает загрузку с места обрыва, а не начинает её заново.
fn pull_with_retry_from<F>(
    base_url: &str,
    model: &str,
    cancel: Arc<AtomicBool>,
    mut on_progress: F,
) -> Result<OllamaModelPullResult, String>
where
    F: FnMut(&OllamaModelPullProgress) -> Result<(), String>,
{
    let mut attempt = 0_u32;
    loop {
        attempt += 1;
        match pull_stream_from(base_url, model, Arc::clone(&cancel), &mut on_progress) {
            Ok(result) => return Ok(result),
            Err(error) => {
                if attempt >= PULL_ATTEMPTS
                    || cancel.load(Ordering::SeqCst)
                    || !is_transient_pull_error(&error)
                {
                    return Err(error);
                }
                let shift = (attempt - 1).min(3);
                let retry_until = Instant::now() + Duration::from_secs(1_u64 << shift);
                while Instant::now() < retry_until {
                    if cancel.load(Ordering::SeqCst) {
                        return Err("model pull cancelled".to_owned());
                    }
                    std::thread::sleep(Duration::from_millis(150));
                }
            }
        }
    }
}

fn pull_stream_from<F>(
    base_url: &str,
    model: &str,
    cancel: Arc<AtomicBool>,
    mut on_progress: F,
) -> Result<OllamaModelPullResult, String>
where
    F: FnMut(&OllamaModelPullProgress) -> Result<(), String>,
{
    let spec = catalog_spec(model)?;
    if cancel.load(Ordering::SeqCst) {
        return Err("model pull cancelled".to_owned());
    }
    let client = local_client(None)?;
    let response = client
        .post(format!("{}/api/pull", base_url.trim_end_matches('/')))
        .json(&json!({"model": spec.id, "stream": true}))
        .send()
        .map_err(|error| format!("Ollama model download request failed: {error}"))?;
    if !response.status().is_success() {
        return Err(response_error(response));
    }
    let mut reader = BufReader::new(response);
    let mut last_status = String::new();
    let mut last_completed = 0_u64;
    let mut last_emit = Instant::now() - Duration::from_secs(1);
    let mut total_bytes = spec.size_bytes;

    loop {
        if cancel.load(Ordering::SeqCst) {
            return Err("model pull cancelled".to_owned());
        }
        let line = match read_bounded_line(&mut reader, MAX_PULL_LINE_BYTES)
            .map_err(|error| format!("Ollama download stream failed: {error}"))?
        {
            BoundedLine::Line(bytes) | BoundedLine::Unterminated(bytes) => String::from_utf8(bytes)
                .map_err(|_| "Ollama returned non-UTF-8 progress".to_owned())?,
            BoundedLine::TooLarge => return Err("Ollama progress line is too large".to_owned()),
            BoundedLine::Eof => break,
        };
        if line.trim().is_empty() {
            continue;
        }
        let value: Value = serde_json::from_str(&line)
            .map_err(|error| format!("Ollama returned invalid progress JSON: {error}"))?;
        if let Some(error) = value.get("error").and_then(Value::as_str) {
            return Err(format!("Ollama download failed: {error}"));
        }
        let status = value.get("status").and_then(Value::as_str).unwrap_or("");
        let completed = value.get("completed").and_then(Value::as_u64);
        let total = value.get("total").and_then(Value::as_u64);
        if let Some(total) = total.filter(|value| *value > 0) {
            total_bytes = total;
        }
        let done = value.get("done").and_then(Value::as_bool) == Some(true)
            || status.eq_ignore_ascii_case("success");
        let progress = OllamaModelPullProgress {
            model: spec.id.to_owned(),
            phase: pull_phase(status, done).to_owned(),
            completed_bytes: completed,
            total_bytes: total.or(Some(total_bytes)),
            percent: if done {
                Some(100.0)
            } else {
                progress_percent(completed, total.or(Some(total_bytes)))
            },
            done,
        };
        let status_changed = status != last_status;
        let bytes_changed =
            completed.unwrap_or_default().saturating_sub(last_completed) >= 8 * 1024 * 1024;
        if status_changed
            || bytes_changed
            || last_emit.elapsed() >= Duration::from_millis(200)
            || done
        {
            on_progress(&progress)?;
            last_status.clear();
            last_status.push_str(status);
            last_completed = completed.unwrap_or(last_completed);
            last_emit = Instant::now();
        }
        if done {
            return Ok(OllamaModelPullResult {
                model: spec.id.to_owned(),
                installed: true,
                total_bytes,
            });
        }
    }

    // Ollama can omit a final success line when a connection closes cleanly. Confirm through tags.
    if cancel.load(Ordering::SeqCst) {
        return Err("model pull cancelled".to_owned());
    }
    let client = local_client(Some(Duration::from_secs(5)))?;
    let tags = client
        .get(format!("{}/api/tags", base_url.trim_end_matches('/')))
        .send()
        .map_err(|error| format!("Ollama model verification failed: {error}"))?;
    let value = parse_json_response(tags)?;
    let installed = value
        .get("models")
        .and_then(Value::as_array)
        .is_some_and(|items| {
            items
                .iter()
                .any(|item| item.get("name").and_then(Value::as_str) == Some(spec.id))
        });
    if !installed {
        return Err("Ollama closed the stream before the model was installed".to_owned());
    }
    let done = OllamaModelPullProgress {
        model: spec.id.to_owned(),
        phase: "done".to_owned(),
        completed_bytes: Some(total_bytes),
        total_bytes: Some(total_bytes),
        percent: Some(100.0),
        done: true,
    };
    on_progress(&done)?;
    Ok(OllamaModelPullResult {
        model: spec.id.to_owned(),
        installed: true,
        total_bytes,
    })
}

fn catalog_spec(model: &str) -> Result<&'static OllamaModelSpec, String> {
    MODEL_CATALOG
        .iter()
        .find(|spec| spec.id == model)
        .ok_or_else(|| "model is not in the UAW catalog".to_owned())
}

fn recommend_model_id(ram_bytes: Option<u64>, vram_bytes: Option<u64>) -> &'static str {
    match (ram_bytes, vram_bytes) {
        (Some(ram), Some(vram)) if ram >= 16 * GIB && vram >= 10 * GIB => "qwen2.5:14b",
        (Some(ram), Some(vram)) if ram >= 12 * GIB && vram >= 6 * GIB => "qwen2.5:7b",
        (Some(ram), _) if ram >= 8 * GIB => "qwen2.5:3b",
        _ => "qwen2.5:1.5b",
    }
}

fn dedicated_vram_bytes(report: &HardwareReport) -> Option<u64> {
    report
        .gpus
        .iter()
        .filter(|gpu| matches!(gpu.kind, GpuKind::Discrete | GpuKind::Unknown))
        .filter_map(|gpu| gpu.adapter_ram_bytes)
        .max()
}

fn pull_phase(status: &str, done: bool) -> &'static str {
    if done {
        return "done";
    }
    let lower = status.to_ascii_lowercase();
    if lower.starts_with("verifying") {
        "verifying"
    } else if lower.contains("writing manifest")
        || lower.contains("removing any unused")
        || lower.contains("success")
    {
        "finalizing"
    } else if lower.starts_with("pulling") && !lower.contains("manifest") {
        "downloading"
    } else {
        "preparing"
    }
}

fn progress_percent(completed: Option<u64>, total: Option<u64>) -> Option<f64> {
    let completed = completed?;
    let total = total.filter(|value| *value > 0)?;
    Some(((completed as f64 / total as f64) * 100.0).clamp(0.0, 100.0))
}

fn local_client(timeout: Option<Duration>) -> Result<Client, String> {
    let mut builder = Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .user_agent("UAW/0.1");
    if let Some(timeout) = timeout {
        builder = builder.timeout(timeout);
    }
    builder
        .build()
        .map_err(|error| format!("Ollama HTTP client error: {error}"))
}

fn parse_json_response(mut response: Response) -> Result<Value, String> {
    if !response.status().is_success() {
        return Err(response_error(response));
    }
    let mut bytes = Vec::new();
    (&mut response)
        .take(2 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("Ollama response read failed: {error}"))?;
    if bytes.len() > 2 * 1024 * 1024 {
        return Err("Ollama response is too large".to_owned());
    }
    serde_json::from_slice(&bytes).map_err(|error| format!("Ollama returned invalid JSON: {error}"))
}

fn response_error(mut response: Response) -> String {
    let status = response.status();
    let mut bytes = Vec::new();
    let _ = (&mut response)
        .take(MAX_ERROR_BYTES as u64)
        .read_to_end(&mut bytes);
    let body = String::from_utf8_lossy(&bytes);
    let body = body.trim();
    if body.is_empty() {
        format!("Ollama returned HTTP {status}")
    } else {
        format!("Ollama returned HTTP {status}: {body}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    #[test]
    fn catalog_is_unique_sorted_and_uses_verified_sizes() {
        let mut ids = std::collections::HashSet::new();
        for (index, spec) in MODEL_CATALOG.iter().enumerate() {
            assert!(ids.insert(spec.id));
            assert!(spec.id.starts_with("qwen2.5:"));
            assert!(spec.size_bytes > 500_000_000);
            assert!(spec.min_ram_bytes >= spec.size_bytes);
            if index > 0 {
                assert!(spec.size_bytes > MODEL_CATALOG[index - 1].size_bytes);
            }
        }
    }

    #[test]
    fn recommendation_uses_ram_and_dedicated_vram_conservatively() {
        assert_eq!(recommend_model_id(Some(4 * GIB), None), "qwen2.5:1.5b");
        assert_eq!(
            recommend_model_id(Some(8 * GIB), Some(4 * GIB)),
            "qwen2.5:3b"
        );
        assert_eq!(recommend_model_id(Some(32 * GIB), None), "qwen2.5:3b");
        assert_eq!(
            recommend_model_id(Some(16 * GIB), Some(6 * GIB)),
            "qwen2.5:7b"
        );
        assert_eq!(
            recommend_model_id(Some(32 * GIB), Some(10 * GIB)),
            "qwen2.5:14b"
        );
    }

    #[test]
    fn catalog_marks_recommended_and_installed_entries() {
        let view = catalog_view(None, true, &["qwen2.5:3b".to_owned()]);
        assert_eq!(view.recommended_id, "qwen2.5:1.5b");
        assert!(view
            .entries
            .iter()
            .any(|entry| entry.id == "qwen2.5:3b" && entry.installed));
        assert!(view
            .entries
            .iter()
            .any(|entry| entry.id == "qwen2.5:1.5b" && entry.recommended));
    }

    #[test]
    fn pull_rejects_models_outside_catalog_and_honors_cancellation() {
        assert!(catalog_spec("arbitrary:latest").is_err());
        let cancel = Arc::new(AtomicBool::new(true));
        let result = pull_stream_from("http://127.0.0.1:1", "qwen2.5:1.5b", cancel, |_| Ok(()));
        assert_eq!(result.unwrap_err(), "model pull cancelled");
        assert!(catalog_spec("qwen2.5:3b").is_ok());
    }

    #[test]
    fn pull_stream_reports_progress_and_completion() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock Ollama");
        let address = listener.local_addr().expect("mock address");
        let server = thread::spawn(move || {
            let (mut socket, _) = listener.accept().expect("accept pull request");
            let mut request = [0_u8; 4096];
            let _ = socket.read(&mut request);
            let body = concat!(
                "{\"status\":\"pulling manifest\"}\n",
                "{\"status\":\"pulling digest\",\"completed\":100,\"total\":1000}\n",
                "{\"status\":\"verifying sha256 digest\"}\n",
                "{\"status\":\"writing manifest\"}\n",
                "{\"status\":\"success\",\"done\":true}\n"
            );
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            )
            .expect("write mock response");
        });
        let mut phases = Vec::new();
        let result = pull_stream_from(
            &format!("http://{address}"),
            "qwen2.5:1.5b",
            Arc::new(AtomicBool::new(false)),
            |progress| {
                phases.push(progress.phase.clone());
                Ok(())
            },
        );
        server.join().expect("mock server joined");
        let result = result.expect("mock pull should succeed");
        assert!(result.installed);
        assert_eq!(phases.last().map(String::as_str), Some("done"));
    }

    #[test]
    fn pull_stream_stops_when_cancelled_between_progress_lines() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock Ollama");
        let address = listener.local_addr().expect("mock address");
        let server = thread::spawn(move || {
            let (mut socket, _) = listener.accept().expect("accept pull request");
            let mut request = [0_u8; 4096];
            let _ = socket.read(&mut request);
            let body = concat!(
                "{\"status\":\"pulling manifest\"}\n",
                "{\"status\":\"pulling digest\",\"completed\":10,\"total\":100}\n",
                "{\"status\":\"success\",\"done\":true}\n"
            );
            let _ = write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
        });
        let cancel = Arc::new(AtomicBool::new(false));
        let callback_cancel = Arc::clone(&cancel);
        let mut updates = 0;
        let result = pull_stream_from(&format!("http://{address}"), "qwen2.5:1.5b", cancel, |_| {
            updates += 1;
            callback_cancel.store(true, Ordering::SeqCst);
            Ok(())
        });
        server.join().expect("mock server joined");
        assert_eq!(result.unwrap_err(), "model pull cancelled");
        assert_eq!(updates, 1);
    }

    #[test]
    fn pull_stream_surfaces_http_errors() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock Ollama");
        let address = listener.local_addr().expect("mock address");
        let server = thread::spawn(move || {
            let (mut socket, _) = listener.accept().expect("accept pull request");
            let mut request = [0_u8; 4096];
            let _ = socket.read(&mut request);
            let body = "{\"error\":\"not enough disk space\"}";
            let _ = write!(
                socket,
                "HTTP/1.1 500 Internal Server Error\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
        });
        let result = pull_stream_from(
            &format!("http://{address}"),
            "qwen2.5:1.5b",
            Arc::new(AtomicBool::new(false)),
            |_| Ok(()),
        );
        server.join().expect("mock server joined");
        let error = result.unwrap_err();
        assert!(error.contains("HTTP 500"));
        assert!(error.contains("not enough disk space"));
    }

    #[test]
    fn pull_retries_after_transient_failure_and_resumes_same_model() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock Ollama");
        let address = listener.local_addr().expect("mock address");
        let server = thread::spawn(move || {
            let (mut first, _) = listener.accept().expect("accept first pull request");
            let mut request = [0_u8; 4096];
            let _ = first.read(&mut request);
            let _ = write!(
                first,
                "HTTP/1.1 503 Service Unavailable\r\nContent-Type: text/plain\r\nContent-Length: 8\r\nConnection: close\r\n\r\noverload"
            );
            drop(first);

            let (mut second, _) = listener.accept().expect("accept retry request");
            let _ = second.read(&mut request);
            let body = concat!(
                "{\"status\":\"pulling digest\",\"completed\":50,\"total\":100}\n",
                "{\"status\":\"success\",\"done\":true}\n"
            );
            let _ = write!(
                second,
                "HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
        });
        let mut phases = Vec::new();
        let result = pull_with_retry_from(
            &format!("http://{address}"),
            "qwen2.5:1.5b",
            Arc::new(AtomicBool::new(false)),
            |progress| {
                phases.push(progress.phase.clone());
                Ok(())
            },
        );
        server.join().expect("mock server joined");
        let result = result.expect("retry should succeed");
        assert!(result.installed);
        assert_eq!(phases.last().map(String::as_str), Some("done"));
        assert!(is_transient_pull_error(
            "Ollama download failed: pull model manifest: net/http: TLS handshake timeout"
        ));
        assert!(is_transient_pull_error(
            "Ollama download failed: dial tcp: lookup registry.ollama.ai: no such host"
        ));
        assert!(!is_transient_pull_error(
            "Ollama returned HTTP 500 Internal Server Error: {\"error\":\"not enough disk space\"}"
        ));
    }

    #[test]
    fn registry_allows_only_one_pull_per_model_and_releases_its_token() {
        let registry = ModelPullRegistry::default();
        let token = registry.register("qwen2.5:1.5b").expect("first pull");
        assert!(registry.register("qwen2.5:1.5b").is_err());
        assert!(registry.cancel("qwen2.5:1.5b"));
        assert!(token.load(Ordering::SeqCst));
        assert!(!registry.release("qwen2.5:1.5b", &Arc::new(AtomicBool::new(false))));
        assert!(registry.release("qwen2.5:1.5b", &token));
        assert!(registry.register("qwen2.5:1.5b").is_ok());
    }

    #[test]
    fn progress_percent_is_clamped() {
        assert_eq!(progress_percent(Some(50), Some(100)), Some(50.0));
        assert_eq!(progress_percent(Some(200), Some(100)), Some(100.0));
        assert_eq!(progress_percent(Some(1), Some(0)), None);
    }

    #[test]
    #[ignore = "requires installed Ollama and network; downloads the recommended model (1–9 GB)"]
    fn real_model_pull_and_chat_persist_smoke() {
        let ensure = ensure_ollama();
        assert!(ensure.running, "{ensure:?}");

        let hardware = crate::hardware::detect_hardware();
        let installed = list_installed_models().unwrap_or_default();
        let view = catalog_view(Some(&hardware), true, &installed);
        let model = std::env::var("UAW_REAL_MODEL").unwrap_or_else(|_| view.recommended_id.clone());
        eprintln!(
            "[models] recommended={} testing={} already_installed={:?}",
            view.recommended_id, model, installed
        );
        assert!(
            view.entries.iter().any(|entry| entry.id == model),
            "model must belong to the UAW catalog"
        );

        let mut last_bucket = u64::MAX;
        let result = pull_model(&model, Arc::new(AtomicBool::new(false)), |progress| {
            let bucket = if progress.done {
                u64::MAX
            } else {
                (progress.percent.unwrap_or(0.0) / 10.0) as u64
            };
            if bucket != last_bucket || progress.done {
                eprintln!(
                    "[models] {} {} {:?}/{:?} ({:?}%)",
                    progress.phase,
                    progress.model,
                    progress.completed_bytes,
                    progress.total_bytes,
                    progress.percent.map(|value| value.round())
                );
                last_bucket = bucket;
            }
            Ok(())
        })
        .expect("pull recommended model");
        assert!(result.installed);
        let installed = list_installed_models().expect("installed models after pull");
        assert!(installed.iter().any(|name| name == &model), "{installed:?}");

        let directory = tempfile::tempdir().expect("tempdir");
        crate::db::Database::open(&directory.path().join("metadata").join("uaw.db"))
            .expect("initialize database schema");
        let service = crate::p1::P1Service::open(directory.path()).expect("open chat service");
        let provider = service
            .save_provider(crate::p1::SaveProviderInput {
                id: None,
                name: "Ollama".into(),
                mode: crate::p1::ChatMode::Local,
                kind: crate::p1::ProviderKind::Ollama,
                base_url: "http://127.0.0.1:11434".into(),
                default_model: model.clone(),
                api_key: None,
                enabled: Some(true),
            })
            .expect("save local provider");
        assert!(provider.enabled);
        assert_eq!(
            service.test_provider(provider.id).expect("provider test"),
            format!(
                "Соединение установлено; доступно моделей: {}",
                installed.len()
            )
        );
        let conversation = service
            .create_conversation(crate::p1::CreateConversationInput {
                title: Some("Реальная проверка".into()),
                mode: crate::p1::ChatMode::Local,
                provider_id: Some(provider.id),
                model: Some(model.clone()),
                system_prompt: Some("Отвечай очень кратко, одним предложением.".into()),
                temperature: Some(0.2),
                max_tokens: Some(96),
                context_tokens: None,
            })
            .expect("create conversation");
        let question = "Назови столицу Франции и одно слово о ней.";
        let mut streamed = String::new();
        let response = service
            .send_message(
                crate::p1::SendMessageInput {
                    conversation_id: conversation.id,
                    content: question.into(),
                    attachments: Vec::new(),
                },
                |delta| {
                    streamed.push_str(delta);
                    Ok(())
                },
            )
            .expect("real local chat response");
        eprintln!("[chat] answer: {}", response.assistant_message.content);
        assert_eq!(response.assistant_message.status, "complete");
        assert!(
            !response.assistant_message.content.trim().is_empty(),
            "assistant answer must not be empty"
        );
        assert_eq!(streamed.trim(), response.assistant_message.content.trim());
        let rate = service
            .last_generation_rate()
            .expect("generation rate sample");
        assert!(rate.output_tokens > 0, "{rate:?}");
        assert!(rate.tokens_per_second > 0.0, "{rate:?}");
        eprintln!(
            "[chat] {} tokens at {:.1} tok/s in {} ms",
            rate.output_tokens, rate.tokens_per_second, rate.duration_ms
        );

        drop(service);
        let reopened = crate::p1::P1Service::open(directory.path()).expect("reopen chat service");
        let providers = reopened.list_providers().expect("providers after reopen");
        assert!(providers
            .iter()
            .any(|item| item.id == provider.id && item.enabled && item.default_model == model));
        let conversations = reopened
            .list_conversations()
            .expect("conversations after reopen");
        assert!(conversations.iter().any(|item| item.id == conversation.id));
        let messages = reopened
            .messages(conversation.id)
            .expect("messages after reopen");
        assert_eq!(messages.len(), 2, "{messages:?}");
        assert_eq!(messages[0].role, "user");
        assert_eq!(messages[1].role, "assistant");
        assert_eq!(messages[1].content, response.assistant_message.content);
    }
}
