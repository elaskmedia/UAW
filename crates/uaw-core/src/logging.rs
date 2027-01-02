use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone)]
pub struct StructuredLogger {
    file: Arc<Mutex<File>>,
    secrets: Arc<Mutex<Vec<String>>>,
    minimum_level: u8,
    error_sink_root: Arc<Mutex<Option<PathBuf>>>,
}

impl StructuredLogger {
    pub fn new(path: &Path) -> io::Result<Self> {
        Self::with_level(path, "info")
    }

    pub fn with_level(path: &Path, minimum_level: &str) -> io::Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        Ok(Self::from_file(file, minimum_level))
    }

    /// Creates a logger from a Core-owned, already verified file handle.
    pub fn from_file(file: File, minimum_level: &str) -> Self {
        Self {
            file: Arc::new(Mutex::new(file)),
            secrets: Arc::new(Mutex::new(Vec::new())),
            minimum_level: level_rank(minimum_level),
            error_sink_root: Arc::new(Mutex::new(None)),
        }
    }

    pub fn register_secret(&self, secret: &str) {
        if secret.len() >= 4 {
            self.secrets
                .lock()
                .expect("secret registry poisoned")
                .push(secret.to_owned());
        }
    }

    /// Enables local error reports for records written at level=error.
    pub fn enable_error_capture(&self, root: &Path) {
        *self
            .error_sink_root
            .lock()
            .expect("error sink lock poisoned") = Some(root.to_path_buf());
    }

    pub fn secrets_snapshot(&self) -> Vec<String> {
        self.secrets
            .lock()
            .expect("secret registry poisoned")
            .clone()
    }

    pub fn log(&self, level: &str, component: &str, event: &str, fields: Value) {
        if level_rank(level) < self.minimum_level {
            return;
        }
        let secrets = self
            .secrets
            .lock()
            .expect("secret registry poisoned")
            .clone();
        let sanitized = redact_value(fields, &secrets);
        let mut record = Map::new();
        record.insert("ts_unix_ms".to_owned(), json!(timestamp_ms()));
        record.insert("level".to_owned(), json!(level));
        record.insert("component".to_owned(), json!(component));
        record.insert("event".to_owned(), json!(event));
        if let Value::Object(fields) = sanitized {
            for (key, value) in fields {
                if !matches!(key.as_str(), "ts_unix_ms" | "level" | "component" | "event") {
                    record.insert(key, value);
                }
            }
        }
        let record = Value::Object(record);
        let line = record.to_string();
        {
            let mut file = self.file.lock().expect("log file lock poisoned");
            let _ = writeln!(file, "{line}");
            let _ = file.flush();
        }
        if level == "error" {
            let root = self
                .error_sink_root
                .lock()
                .expect("error sink lock poisoned")
                .clone();
            if let Some(root) = root {
                crate::diagnostics::capture_log_error(&root, &record);
            }
        }
    }
}

fn level_rank(level: &str) -> u8 {
    match level {
        "trace" => 0,
        "debug" => 1,
        "info" => 2,
        "warn" => 3,
        "error" => 4,
        _ => 4,
    }
}

pub fn redact_value(value: Value, secrets: &[String]) -> Value {
    match value {
        Value::String(text) => Value::String(redact_text(&text, secrets)),
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|item| redact_value(item, secrets))
                .collect(),
        ),
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(key, item)| (key, redact_value(item, secrets)))
                .collect::<BTreeMap<_, _>>()
                .into_iter()
                .collect(),
        ),
        other => other,
    }
}

pub fn redact_text(text: &str, secrets: &[String]) -> String {
    let mut output = text.to_owned();
    for secret in secrets {
        if !secret.is_empty() {
            output = output.replace(secret, "[REDACTED]");
        }
    }
    output
}

fn timestamp_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn structured_record_has_required_fields_and_redacts_secret() {
        let directory = tempdir().unwrap();
        let path = directory.path().join("core.jsonl");
        let logger = StructuredLogger::new(&path).unwrap();
        logger.register_secret("TEST_SECRET_5481");
        logger.log(
            "error",
            "rust-core",
            "security.test",
            json!({"message": "failed with TEST_SECRET_5481", "correlation_id": "req-1"}),
        );
        let raw = fs::read_to_string(path).unwrap();
        let record: Value = serde_json::from_str(raw.trim()).unwrap();
        assert_eq!(record["level"], "error");
        assert_eq!(record["component"], "rust-core");
        assert_eq!(record["event"], "security.test");
        assert_eq!(record["correlation_id"], "req-1");
        assert!(record["ts_unix_ms"].as_u64().is_some());
        assert!(!raw.contains("TEST_SECRET_5481"));
        assert!(raw.contains("[REDACTED]"));
    }

    #[test]
    fn error_record_is_captured_locally_without_secret_or_arbitrary_fields() {
        let directory = tempdir().unwrap();
        let path = directory.path().join("logs/core.jsonl");
        let logger = StructuredLogger::new(&path).unwrap();
        logger.enable_error_capture(directory.path());
        logger.register_secret("TEST_ERROR_SECRET_9182");
        logger.log(
            "error",
            "provider",
            "provider.example_failed",
            json!({"reason":"failed TEST_ERROR_SECRET_9182", "content":"private chat text", "path":"C:\\Users\\Alice\\file.txt"}),
        );
        let reports = fs::read_dir(directory.path().join("diagnostics/errors")).unwrap();
        let files: Vec<_> = reports.map(Result::unwrap).collect();
        assert_eq!(files.len(), 1);
        let raw = fs::read_to_string(files[0].path()).unwrap();
        assert!(raw.contains("provider.example_failed"));
        assert!(!raw.contains("TEST_ERROR_SECRET_9182"));
        assert!(!raw.contains("private chat text"));
        assert!(!raw.contains("Alice"));
    }
}
