use crate::hardware::{detect_hardware, HardwareReport};
use crate::logging::{redact_text, StructuredLogger};
use crate::setup_center::{SetupHealthCheck, SetupPlan};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const DIAGNOSTIC_SCHEMA_VERSION: u32 = 1;
pub const MAX_REPORT_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_REPORTS: usize = 20;
const MAX_EVENTS: usize = 24;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DiagnosticInput {
    pub code: String,
    pub message: String,
    pub stack: Option<String>,
    pub component: Option<String>,
    pub task_stage: Option<String>,
    pub mode: Option<String>,
    pub engine_name: Option<String>,
    pub engine_version: Option<String>,
    pub engine_status: Option<String>,
    pub what_did: Option<String>,
    pub expected: Option<String>,
    pub happened: Option<String>,
    pub repeats: Option<String>,
    pub include_logs: Option<bool>,
    pub include_hardware: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticApp {
    pub version: String,
    pub build: String,
    pub operating_system: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticError {
    pub code: String,
    pub message: String,
    pub stack: Option<String>,
    pub component: String,
    pub task_stage: Option<String>,
    pub mode: Option<String>,
    pub engine: Option<DiagnosticEngine>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticEngine {
    pub name: String,
    pub version: Option<String>,
    pub status: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticUser {
    pub what_did: String,
    pub expected: String,
    pub happened: String,
    pub repeats: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticGpu {
    pub name: String,
    pub adapter_ram_bytes: Option<u64>,
    pub driver_version: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticDisk {
    pub free_bytes: Option<u64>,
    pub total_bytes: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticSystem {
    pub os: String,
    pub architecture: String,
    pub cpu: Option<String>,
    pub cpu_cores: Option<u64>,
    pub cpu_logical_threads: Option<u64>,
    pub ram_bytes: Option<u64>,
    pub ram_available_bytes: Option<u64>,
    pub gpus: Vec<DiagnosticGpu>,
    pub disks: Vec<DiagnosticDisk>,
}

impl DiagnosticSystem {
    fn from_hardware(report: &HardwareReport, secrets: &[String]) -> Self {
        let clean = |text: &str| clean_text(text, 240, secrets);
        Self {
            os: clean(&report.os_name),
            architecture: clean(&report.architecture),
            cpu: report.cpu.as_deref().map(clean),
            cpu_cores: report.cpu_cores,
            cpu_logical_threads: report.cpu_logical_threads,
            ram_bytes: report.ram_bytes,
            ram_available_bytes: report.ram_available_bytes,
            gpus: report
                .gpus
                .iter()
                .map(|gpu| DiagnosticGpu {
                    name: gpu
                        .name
                        .as_deref()
                        .map(clean)
                        .unwrap_or_else(|| "не определено".to_owned()),
                    adapter_ram_bytes: gpu.adapter_ram_bytes,
                    driver_version: gpu.driver_version.as_deref().map(clean),
                })
                .collect(),
            disks: report
                .disks
                .iter()
                .map(|disk| DiagnosticDisk {
                    free_bytes: disk.free_bytes,
                    total_bytes: disk.total_bytes,
                })
                .collect(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticReport {
    pub schema_version: u32,
    pub generated_at_unix_ms: u64,
    pub timezone_utc_offset_minutes: i32,
    pub app: DiagnosticApp,
    pub error: DiagnosticError,
    pub user: DiagnosticUser,
    pub system: Option<DiagnosticSystem>,
    pub events: Option<Vec<Value>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticBundle {
    pub report: DiagnosticReport,
    pub markdown: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticSaved {
    pub bundle: DiagnosticBundle,
    pub file_name: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct SystemCheckItem {
    pub id: String,
    pub label: String,
    /// `ok`, `warning` or `blocked`.
    pub status: String,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct SystemCheck {
    pub schema_version: u32,
    pub generated_at_unix_ms: u64,
    /// `ready`, `attention` or `blocked`.
    pub status: String,
    pub checks: Vec<SystemCheckItem>,
    pub blockers: Vec<String>,
}

fn check_item(id: &str, label: &str, status: &str, detail: impl Into<String>) -> SystemCheckItem {
    SystemCheckItem {
        id: id.to_owned(),
        label: label.to_owned(),
        status: status.to_owned(),
        detail: detail.into(),
    }
}

/// Summarises the existing hardware, free-space and setup probes. This does
/// not start or install anything: one click only produces an actionable
/// readiness report, while the setup screen remains responsible for fixes.
pub fn system_readiness(
    hardware: &HardwareReport,
    storage_root: &Path,
    setup: &SetupPlan,
    health: &[SetupHealthCheck],
) -> SystemCheck {
    const GIB: f64 = 1_073_741_824.0;
    let mut checks = Vec::new();
    let windows = hardware.os_name.to_ascii_lowercase().contains("windows");
    let x64 = hardware.architecture.eq_ignore_ascii_case("x64")
        || hardware.architecture.eq_ignore_ascii_case("amd64");
    checks.push(check_item(
        "windows",
        "Windows",
        if windows && x64 { "ok" } else { "blocked" },
        if windows && x64 {
            format!("{} · {}", hardware.os_name, hardware.architecture)
        } else {
            format!(
                "Обнаружено: {} · {}. UAW 1.1 поддерживает Windows 11 x64.",
                hardware.os_name, hardware.architecture
            )
        },
    ));

    let physical: Vec<_> = hardware
        .gpus
        .iter()
        .filter(|gpu| gpu.kind != crate::hardware::GpuKind::Software)
        .collect();
    if physical.is_empty() {
        checks.push(check_item(
            "driver",
            "Видеодрайвер",
            "warning",
            "Физическая видеокарта не найдена. Локальный чат может работать на CPU; генерация изображений и видео недоступна.",
        ));
    } else {
        let drivers: Vec<String> = physical
            .iter()
            .filter_map(|gpu| {
                let driver = gpu.driver_version.as_deref()?.trim();
                (!driver.is_empty()).then(|| {
                    format!(
                        "{}: {}",
                        gpu.name.as_deref().unwrap_or("видеокарта"),
                        driver
                    )
                })
            })
            .collect();
        if drivers.is_empty() {
            checks.push(check_item(
                "driver",
                "Видеодрайвер",
                "warning",
                "Видеокарта найдена, но Windows не вернула версию драйвера. Обновите драйвер производителя.",
            ));
        } else {
            checks.push(check_item(
                "driver",
                "Видеодрайвер",
                "ok",
                drivers.join("; "),
            ));
        }
    }

    let memory_status = match (hardware.ram_bytes, hardware.ram_available_bytes) {
        (Some(total), _) if total < 4 * 1024 * 1024 * 1024 => "blocked",
        (Some(total), Some(available))
            if total < 8 * 1024 * 1024 * 1024 || available < 512 * 1024 * 1024 =>
        {
            "warning"
        }
        (Some(_), _) => "ok",
        _ => "warning",
    };
    let memory_detail = match (hardware.ram_bytes, hardware.ram_available_bytes) {
        (Some(total), Some(available)) => format!(
            "Всего {:.1} ГиБ, доступно сейчас {:.1} ГиБ.",
            total as f64 / GIB,
            available as f64 / GIB
        ),
        (Some(total), None) => format!(
            "Всего {:.1} ГиБ; доступная память не определена.",
            total as f64 / GIB
        ),
        _ => "Windows не вернула объём оперативной памяти. Проверьте диспетчер задач.".to_owned(),
    };
    checks.push(check_item(
        "memory",
        "Оперативная память",
        memory_status,
        memory_detail,
    ));

    let drive = storage_root.components().next().map(|part| {
        part.as_os_str()
            .to_string_lossy()
            .trim_end_matches(['\\', '/'])
            .to_ascii_lowercase()
    });
    let disk = drive.as_deref().and_then(|drive| {
        hardware.disks.iter().find(|disk| {
            disk.device_id
                .trim()
                .trim_end_matches(['\\', '/'])
                .eq_ignore_ascii_case(drive)
        })
    });
    let (disk_status, disk_detail) = match disk.and_then(|disk| disk.free_bytes) {
        Some(free) if free < 1024 * 1024 * 1024 => (
            "blocked",
            format!(
                "На диске хранилища осталось {:.1} ГиБ. Освободите место для установки и работы моделей.",
                free as f64 / GIB
            ),
        ),
        Some(free) if free < 5 * 1024 * 1024 * 1024 => (
            "warning",
            format!(
                "На диске хранилища свободно {:.1} ГиБ. Этого может не хватить для больших моделей.",
                free as f64 / GIB
            ),
        ),
        Some(free) => (
            "ok",
            format!("Свободно {:.1} ГиБ на диске хранилища.", free as f64 / GIB),
        ),
        None => (
            "warning",
            "Свободное место на диске хранилища не определено. Обновите сведения о системе".to_owned(),
        ),
    };
    checks.push(check_item(
        "storage",
        "Свободное место",
        disk_status,
        disk_detail,
    ));

    for item in &setup.items {
        let matching = health.iter().find(|check| check.id == item.id);
        let healthy = matching.is_none_or(|check| check.ok);
        if item.installed && healthy {
            checks.push(check_item(
                &format!("engine-{}", item.id),
                &item.name,
                "ok",
                matching
                    .map(|check| check.detail.clone())
                    .unwrap_or_else(|| format!("Установлен и готов: {}", item.reason)),
            ));
        } else {
            let detail = matching
                .filter(|check| !check.ok)
                .map(|check| check.detail.clone())
                .unwrap_or_else(|| format!("Не установлен. Нужен для работы: {}.", item.reason));
            checks.push(check_item(
                &format!("engine-{}", item.id),
                &item.name,
                "blocked",
                detail,
            ));
        }
    }
    for check in health {
        if setup.items.iter().any(|item| item.id == check.id) {
            continue;
        }
        checks.push(check_item(
            &format!("engine-{}", check.id),
            &check.label,
            if check.ok { "ok" } else { "blocked" },
            check.detail.clone(),
        ));
    }

    let blockers: Vec<String> = checks
        .iter()
        .filter(|check| check.status == "blocked")
        .map(|check| format!("{}: {}", check.label, check.detail))
        .collect();
    let status = if !blockers.is_empty() {
        "blocked"
    } else if checks.iter().any(|check| check.status == "warning") {
        "attention"
    } else {
        "ready"
    };
    SystemCheck {
        schema_version: 1,
        generated_at_unix_ms: now_ms(),
        status: status.to_owned(),
        checks,
        blockers,
    }
}

pub fn build_bundle(
    root: &Path,
    input: &DiagnosticInput,
    secrets: &[String],
    hardware: Option<&HardwareReport>,
) -> DiagnosticBundle {
    let generated_at_unix_ms = now_ms();
    let timezone_utc_offset_minutes = local_utc_offset_minutes();
    let code = stable_code(&input.code).unwrap_or_else(|| "unspecified".to_owned());
    let component = stable_code(input.component.as_deref().unwrap_or("ui"));
    let message = clean_text(
        if input.message.trim().is_empty() {
            "Ошибка без описания"
        } else {
            &input.message
        },
        4_000,
        secrets,
    );
    let stack = input
        .stack
        .as_deref()
        .map(|value| clean_text(value, 12_000, secrets))
        .filter(|value| !value.is_empty());
    let engine = input.engine_name.as_deref().map(|name| {
        let version = input
            .engine_version
            .as_deref()
            .map(|value| clean_text(value, 120, secrets))
            .filter(|value| !value.is_empty());
        let status = input
            .engine_status
            .as_deref()
            .map(|value| clean_text(value, 500, secrets))
            .filter(|value| !value.is_empty());
        DiagnosticEngine {
            name: clean_text(name, 80, secrets),
            version,
            status,
        }
    });
    let mode = input.mode.as_deref().and_then(|value| match value.trim() {
        "local" | "Local" => Some("local".to_owned()),
        "cloud" | "Cloud" => Some("cloud".to_owned()),
        _ => None,
    });
    let stage = input
        .task_stage
        .as_deref()
        .map(|value| clean_text(value, 120, secrets))
        .filter(|value| !value.is_empty());
    let events = if input.include_logs.unwrap_or(true) {
        Some(recent_events(root, &code, component.as_deref(), secrets))
    } else {
        None
    };
    let system = if input.include_hardware.unwrap_or(true) {
        hardware.map(|report| DiagnosticSystem::from_hardware(report, secrets))
    } else {
        None
    };
    let user = DiagnosticUser {
        what_did: clean_text(input.what_did.as_deref().unwrap_or(""), 4_000, secrets),
        expected: clean_text(input.expected.as_deref().unwrap_or(""), 4_000, secrets),
        happened: clean_text(input.happened.as_deref().unwrap_or(""), 4_000, secrets),
        repeats: clean_text(input.repeats.as_deref().unwrap_or(""), 500, secrets),
    };
    let report = DiagnosticReport {
        schema_version: DIAGNOSTIC_SCHEMA_VERSION,
        generated_at_unix_ms,
        timezone_utc_offset_minutes,
        app: DiagnosticApp {
            version: env!("CARGO_PKG_VERSION").to_owned(),
            build: option_env!("UAW_BUILD_ID").unwrap_or("local").to_owned(),
            operating_system: "Windows".to_owned(),
        },
        error: DiagnosticError {
            code: code.clone(),
            message,
            stack,
            component: component.unwrap_or_else(|| "ui".to_owned()),
            task_stage: stage,
            mode,
            engine,
        },
        user,
        system,
        events,
    };
    let markdown = format_markdown(&report);
    DiagnosticBundle { report, markdown }
}

/// Called by the shared logger for every level=error record. The logger has
/// already replaced registered secrets; the diagnostics allowlist removes
/// arbitrary fields before anything is written to disk.
pub fn capture_log_error(root: &Path, record: &Value) {
    if record.get("level").and_then(Value::as_str) != Some("error") {
        return;
    }
    let event = record
        .get("event")
        .and_then(Value::as_str)
        .unwrap_or("log.error");
    let component = record.get("component").and_then(Value::as_str);
    let message = record
        .get("reason")
        .or_else(|| record.get("error"))
        .or_else(|| record.get("message"))
        .and_then(Value::as_str)
        .unwrap_or("Запись журнала уровня error");
    let input = DiagnosticInput {
        code: event.to_owned(),
        message: message.to_owned(),
        component: component.map(str::to_owned),
        include_logs: Some(true),
        include_hardware: Some(false),
        ..DiagnosticInput::default()
    };
    let bundle = build_bundle(root, &input, &[], None);
    let _ = persist_recent_duplicate(root, &bundle.report);
}

pub fn capture_panic(root: &Path, payload: &str, location: Option<&str>) {
    let input = DiagnosticInput {
        code: "rust.panic".to_owned(),
        message: payload.to_owned(),
        stack: location.map(str::to_owned),
        component: Some("rust-core".to_owned()),
        include_logs: Some(true),
        include_hardware: Some(false),
        ..DiagnosticInput::default()
    };
    let bundle = build_bundle(root, &input, &[], None);
    let _ = persist_recent_duplicate(root, &bundle.report);
}

pub fn capture_visible_error(
    root: &Path,
    input: &DiagnosticInput,
    logger: &StructuredLogger,
    hardware: Option<&HardwareReport>,
) -> Result<DiagnosticSaved, String> {
    save_visible_error(root, input, logger, hardware)
}

pub fn save_visible_error(
    root: &Path,
    input: &DiagnosticInput,
    logger: &StructuredLogger,
    hardware: Option<&HardwareReport>,
) -> Result<DiagnosticSaved, String> {
    let secrets = logger.secrets_snapshot();
    let bundle = build_bundle(root, input, &secrets, hardware);
    let file_name = persist_recent_duplicate(root, &bundle.report)?;
    Ok(DiagnosticSaved { bundle, file_name })
}

/// A visible error can also be emitted by the logger in the same handler.
/// Reuse an automatic report for the same event for a few seconds so the
/// rotation window is not filled with copies. Explicit rotation tests and
/// the lower-level `persist` API keep their unconditional write behaviour.
fn persist_recent_duplicate(root: &Path, report: &DiagnosticReport) -> Result<String, String> {
    let directory = root.join("diagnostics").join("errors");
    if let Ok(entries) = fs::read_dir(&directory) {
        let mut reports: Vec<(String, PathBuf)> = entries
            .filter_map(Result::ok)
            .filter_map(|entry| {
                let name = entry.file_name().into_string().ok()?;
                (name.starts_with("report-") && name.ends_with(".json"))
                    .then(|| (name, entry.path()))
            })
            .collect();
        reports.sort_by(|left, right| right.0.cmp(&left.0));
        for (name, path) in reports.into_iter().take(8) {
            let Ok(raw) = fs::read(&path) else {
                continue;
            };
            let Ok(previous) = serde_json::from_slice::<DiagnosticReport>(&raw) else {
                continue;
            };
            let recent = report
                .generated_at_unix_ms
                .abs_diff(previous.generated_at_unix_ms)
                <= 5_000;
            if recent
                && previous.error.code == report.error.code
                && previous.error.component == report.error.component
            {
                return Ok(name);
            }
        }
    }
    persist(root, report)
}

pub fn persist(root: &Path, report: &DiagnosticReport) -> Result<String, String> {
    if report.schema_version != DIAGNOSTIC_SCHEMA_VERSION {
        return Err("unsupported diagnostic schema version".to_owned());
    }
    let bytes = serde_json::to_vec_pretty(report).map_err(|error| error.to_string())?;
    if bytes.len() > MAX_REPORT_BYTES {
        return Err(format!(
            "diagnostic report exceeds {} bytes",
            MAX_REPORT_BYTES
        ));
    }
    let directory = root.join("diagnostics").join("errors");
    fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
    let file_name = format!("report-{:013}-{:08x}.json", now_ms(), random_u32()?);
    let final_path = directory.join(&file_name);
    let temp_path = directory.join(format!("{file_name}.tmp"));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    let mut file = options
        .open(&temp_path)
        .map_err(|error| error.to_string())?;
    file.write_all(&bytes).map_err(|error| error.to_string())?;
    file.sync_all().map_err(|error| error.to_string())?;
    drop(file);
    fs::rename(&temp_path, &final_path).map_err(|error| {
        let _ = fs::remove_file(&temp_path);
        error.to_string()
    })?;
    prune_reports(&directory)?;
    Ok(file_name)
}

fn prune_reports(directory: &Path) -> Result<(), String> {
    let mut reports: Vec<PathBuf> = fs::read_dir(directory)
        .map_err(|error| error.to_string())?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("report-") && name.ends_with(".json"))
        })
        .collect();
    reports.sort();
    while reports.len() > MAX_REPORTS {
        let oldest = reports.remove(0);
        fs::remove_file(oldest).map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn recent_events(
    root: &Path,
    code: &str,
    component: Option<&str>,
    secrets: &[String],
) -> Vec<Value> {
    let log_path = root.join("logs").join("core.jsonl");
    let Ok(metadata) = fs::metadata(&log_path) else {
        return Vec::new();
    };
    if metadata.len() > 16 * 1024 * 1024 {
        return Vec::new();
    }
    let Ok(raw) = fs::read_to_string(log_path) else {
        return Vec::new();
    };
    let records: Vec<Value> = raw
        .lines()
        .rev()
        .take(512)
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter_map(|record| sanitize_record(&record, secrets))
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let anchor = records.iter().rposition(|record| {
        record.get("event").and_then(Value::as_str) == Some(code)
            && component.is_none_or(|wanted| {
                record.get("component").and_then(Value::as_str) == Some(wanted)
            })
    });
    let Some(index) = anchor else {
        return records
            .iter()
            .rev()
            .take(12)
            .cloned()
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
    };
    let start = index.saturating_sub(10);
    let end = (index + 14).min(records.len());
    records[start..end]
        .iter()
        .take(MAX_EVENTS)
        .cloned()
        .collect()
}

fn sanitize_record(record: &Value, secrets: &[String]) -> Option<Value> {
    let object = record.as_object()?;
    let mut clean = Map::new();
    for key in [
        "ts_unix_ms",
        "level",
        "component",
        "event",
        "code",
        "error",
        "reason",
        "detail",
        "status",
        "state",
        "stage",
        "mode",
        "engine",
        "provider",
        "model",
        "version",
        "available",
        "installed",
        "port",
        "attempt",
        "exit_code",
        "duration_ms",
        "size_bytes",
        "kind",
        "operation",
        "ok",
        "connected",
        "message",
        "traceback",
    ] {
        let Some(value) = object.get(key) else {
            continue;
        };
        let value = match value {
            Value::Bool(_) | Value::Number(_) | Value::Null => value.clone(),
            Value::String(text) if matches!(key, "event" | "component" | "level" | "code") => {
                Value::String(stable_code(text).unwrap_or_else(|| "other".to_owned()))
            }
            Value::String(text) => Value::String(clean_text(text, 8_000, secrets)),
            _ => continue,
        };
        clean.insert(key.to_owned(), value);
    }
    if !clean.contains_key("event") || !clean.contains_key("level") {
        return None;
    }
    Some(Value::Object(clean))
}

pub fn sanitize_text(text: &str, secrets: &[String]) -> String {
    let filtered = redact_text(text, secrets);
    let chars: Vec<char> = filtered.chars().collect();
    let mut output = String::new();
    let mut index = 0;
    while index < chars.len() {
        let rest = &chars[index..];
        if starts_with_ci(rest, "https://") || starts_with_ci(rest, "http://") {
            index += 1;
            while index < chars.len()
                && !chars[index].is_whitespace()
                && !matches!(chars[index], '\"' | '\'' | '<' | '>' | ')')
            {
                index += 1;
            }
            output.push_str("<url>");
            continue;
        }
        if is_windows_path_start(rest) {
            index += 2;
            while index < chars.len()
                && !matches!(chars[index], '\n' | '\r' | '\"' | '\'' | '<' | '>' | '|')
            {
                index += 1;
            }
            output.push_str("<path>");
            continue;
        }
        if chars[index].is_whitespace() || chars[index].is_control() {
            output.push(' ');
            index += 1;
            continue;
        }
        if is_token_char(chars[index]) {
            let start = index;
            while index < chars.len() && is_token_char(chars[index]) {
                index += 1;
            }
            let token: String = chars[start..index].iter().collect();
            output.push_str(&sanitize_token(&token));
            continue;
        }
        output.push(chars[index]);
        index += 1;
    }
    output
}

fn sanitize_token(token: &str) -> String {
    let lower = token.to_ascii_lowercase();
    if token.contains('@')
        && token
            .split_once('@')
            .is_some_and(|(local, host)| !local.is_empty() && host.contains('.'))
    {
        return "<email>".to_owned();
    }
    if let Some((key, _)) = token.split_once('=') {
        let key = key.to_ascii_lowercase();
        if [
            "password",
            "passwd",
            "token",
            "secret",
            "api_key",
            "apikey",
            "authorization",
            "key",
        ]
        .iter()
        .any(|sensitive| key.contains(sensitive))
        {
            return format!("{}[REDACTED]", &token[..=key.len()]);
        }
    }
    let known_prefix = ["sk-", "ghp_", "github_pat_", "xoxb-", "xoxp-", "eyjh"]
        .iter()
        .any(|prefix| lower.starts_with(prefix));
    let long_mixed = token.len() >= 24
        && token.is_ascii()
        && token.chars().any(|value| value.is_ascii_digit())
        && token.chars().any(|value| value.is_ascii_alphabetic())
        && !token.contains("[REDACTED]");
    if known_prefix || long_mixed {
        "[REDACTED]".to_owned()
    } else {
        token.to_owned()
    }
}

fn is_token_char(value: char) -> bool {
    value.is_alphanumeric() || matches!(value, '_' | '-' | '.' | '~' | '+' | '=' | '@' | '/')
}

fn starts_with_ci(chars: &[char], prefix: &str) -> bool {
    prefix.len() <= chars.len()
        && chars
            .iter()
            .zip(prefix.chars())
            .all(|(value, expected)| value.eq_ignore_ascii_case(&expected))
}

fn is_windows_path_start(chars: &[char]) -> bool {
    (chars.len() >= 3
        && chars[0].is_ascii_alphabetic()
        && chars[1] == ':'
        && matches!(chars[2], '\\' | '/'))
        || (chars.len() >= 2 && chars[0] == '\\' && chars[1] == '\\')
}

fn clean_text(text: &str, max_chars: usize, secrets: &[String]) -> String {
    truncate_chars(&sanitize_text(text, secrets), max_chars)
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        text.to_owned()
    } else {
        let mut value: String = text.chars().take(max_chars).collect();
        value.push('…');
        value
    }
}

fn stable_code(value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty() || value.len() > 100 {
        return None;
    }
    if value
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b':' | b'-'))
    {
        Some(value.to_owned())
    } else {
        None
    }
}

fn format_markdown(report: &DiagnosticReport) -> String {
    let mut out = String::new();
    out.push_str("# Отчёт об ошибке UAW\n\n");
    out.push_str(&format!("Схема: {}\n\n", report.schema_version));
    out.push_str(&format!(
        "Версия: {} (сборка {})\n\n",
        report.app.version, report.app.build
    ));
    out.push_str(&format!(
        "Время: {} UTC{:+}\n\n",
        iso_utc(report.generated_at_unix_ms),
        report.timezone_utc_offset_minutes / 60
    ));
    out.push_str("## Ошибка\n\n");
    out.push_str(&format!(
        "- Код: {}\n- Компонент: {}\n- Описание: {}\n",
        report.error.code, report.error.component, report.error.message
    ));
    if let Some(mode) = &report.error.mode {
        out.push_str(&format!("- Режим: {mode}\n"));
    }
    if let Some(stage) = &report.error.task_stage {
        out.push_str(&format!("- Этап: {stage}\n"));
    }
    if let Some(engine) = &report.error.engine {
        out.push_str(&format!(
            "- Компонент: {} {}\n",
            engine.name,
            engine.version.as_deref().unwrap_or("")
        ));
        if let Some(status) = &engine.status {
            out.push_str(&format!("  Состояние: {status}\n"));
        }
    }
    if let Some(stack) = &report.error.stack {
        out.push_str("\nСтек:\n\n");
        for line in stack.lines() {
            out.push_str(&format!("    {line}\n"));
        }
    }
    out.push_str("\n## Что делал пользователь\n\n");
    out.push_str(&format!(
        "- Что делали: {}\n- Ожидалось: {}\n- Получилось: {}\n- Повторяется: {}\n",
        report.user.what_did, report.user.expected, report.user.happened, report.user.repeats
    ));
    if let Some(system) = &report.system {
        out.push_str("\n## Система\n\n");
        out.push_str(&format!(
            "- ОС: {} ({})\n- Процессор: {}; ядер: {}, потоков: {}\n",
            system.os,
            system.architecture,
            system.cpu.as_deref().unwrap_or("не определено"),
            optional_number(system.cpu_cores),
            optional_number(system.cpu_logical_threads)
        ));
        out.push_str(&format!(
            "- Память: {} ГиБ, свободно {} ГиБ\n",
            optional_gib(system.ram_bytes),
            optional_gib(system.ram_available_bytes)
        ));
        for gpu in &system.gpus {
            out.push_str(&format!(
                "- Видеокарта: {}; память {} ГиБ; драйвер {}\n",
                gpu.name,
                optional_gib(gpu.adapter_ram_bytes),
                gpu.driver_version.as_deref().unwrap_or("не определён")
            ));
        }
        for disk in &system.disks {
            out.push_str(&format!(
                "- Диск: свободно {} из {} ГиБ\n",
                optional_gib(disk.free_bytes),
                optional_gib(disk.total_bytes)
            ));
        }
    }
    if let Some(events) = &report.events {
        out.push_str("\n## Последние события\n\n");
        if events.is_empty() {
            out.push_str("События не найдены.\n");
        }
        for event in events {
            out.push_str(&format!(
                "- {}\n",
                serde_json::to_string(event).unwrap_or_default()
            ));
        }
    }
    out.push_str("\n## Машиночитаемая часть (JSON)\n\n    ");
    out.push_str(
        &serde_json::to_string_pretty(report)
            .unwrap_or_else(|_| "{}".to_owned())
            .replace('\n', "\n    "),
    );
    out.push('\n');
    out
}

fn bytes_gib(bytes: u64) -> f64 {
    bytes as f64 / 1024.0 / 1024.0 / 1024.0
}
fn optional_gib(bytes: Option<u64>) -> String {
    bytes
        .map(|value| format!("{:.1}", bytes_gib(value)))
        .unwrap_or_else(|| "неизвестно".to_owned())
}
fn optional_number(value: Option<u64>) -> String {
    value
        .map(|number| number.to_string())
        .unwrap_or_else(|| "неизвестно".to_owned())
}

fn iso_utc(unix_ms: u64) -> String {
    let seconds = (unix_ms / 1000) as i64;
    let days = seconds.div_euclid(86_400);
    let rem = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    if month <= 2 {
        year += 1;
    }
    (year, month as u32, day as u32)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_millis() as u64)
        .unwrap_or(0)
}

fn random_u32() -> Result<u32, String> {
    let mut bytes = [0_u8; 4];
    getrandom::fill(&mut bytes).map_err(|error| error.to_string())?;
    Ok(u32::from_le_bytes(bytes))
}

fn local_utc_offset_minutes() -> i32 {
    #[cfg(windows)]
    {
        use std::mem::MaybeUninit;
        use windows_sys::Win32::System::SystemServices::TIME_ZONE_ID_DAYLIGHT;
        use windows_sys::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};
        let mut info = MaybeUninit::<TIME_ZONE_INFORMATION>::uninit();
        // SAFETY: the API fills a plain TIME_ZONE_INFORMATION value or returns TIME_ZONE_ID_INVALID.
        let kind = unsafe { GetTimeZoneInformation(info.as_mut_ptr()) };
        if kind != u32::MAX {
            // SAFETY: a successful GetTimeZoneInformation initialized the structure.
            let info = unsafe { info.assume_init() };
            let bias = if kind == TIME_ZONE_ID_DAYLIGHT {
                info.Bias + info.DaylightBias
            } else {
                info.Bias + info.StandardBias
            };
            return -bias;
        }
    }
    0
}

pub fn hardware_snapshot() -> HardwareReport {
    detect_hardware()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn report_redacts_secrets_paths_email_and_arbitrary_log_fields() {
        let directory = tempdir().unwrap();
        fs::create_dir_all(directory.path().join("logs")).unwrap();
        fs::write(
            directory.path().join("logs/core.jsonl"),
            concat!(
                "{\"ts_unix_ms\":1,\"level\":\"info\",\"component\":\"chat\",\"event\":\"chat.saved\",\"content\":\"Мой личный документ\",\"filename\":\"C:\\\\Users\\\\Alice\\\\secret.docx\",\"prompt\":\"секретный запрос\"}\n",
                "{\"ts_unix_ms\":2,\"level\":\"error\",\"component\":\"provider\",\"event\":\"provider.connection_failed\",\"reason\":\"Bearer sk-live-123456789012345678901234 for alice@example.com at C:\\\\Users\\\\Alice\\\\secret.docx SECRET_VALUE_77\",\"content\":\"Мой личный документ\"}\n"
            ),
        ).unwrap();
        let input = DiagnosticInput {
            code: "provider.connection_failed".to_owned(),
            message: "Ключ SECRET_VALUE_77, C:\\Users\\Alice\\secret.docx, alice@example.com"
                .to_owned(),
            stack: Some("at C:\\Users\\Alice\\project\\main.rs password=hunter2".to_owned()),
            component: Some("provider".to_owned()),
            include_hardware: Some(false),
            what_did: Some("Открыл свой личный документ".to_owned()),
            ..DiagnosticInput::default()
        };
        let bundle = build_bundle(
            directory.path(),
            &input,
            &["SECRET_VALUE_77".to_owned()],
            None,
        );
        let serialized = serde_json::to_string(&bundle.report).unwrap();
        for leaked in [
            "SECRET_VALUE_77",
            "sk-live-123456789012345678901234",
            "Alice",
            "alice@example.com",
            "secret.docx",
            "пароль=hunter2",
            "password=hunter2",
            "Мой личный документ",
            "секретный запрос",
        ] {
            assert!(!serialized.contains(leaked), "leaked {leaked}");
            assert!(
                !bundle.markdown.contains(leaked),
                "markdown leaked {leaked}"
            );
        }
        assert!(serialized.contains("<path>"));
        assert_eq!(bundle.report.events.as_ref().unwrap().len(), 2);
        assert!(bundle.report.events.as_ref().unwrap()[0]
            .get("content")
            .is_none());
    }

    #[test]
    fn report_schema_is_stable_and_size_and_rotation_are_bounded() {
        let directory = tempdir().unwrap();
        let input = DiagnosticInput {
            code: "ui.example".to_owned(),
            message: "x".repeat(9_000),
            include_hardware: Some(false),
            ..DiagnosticInput::default()
        };
        let bundle = build_bundle(directory.path(), &input, &[], None);
        let value = serde_json::to_value(&bundle.report).unwrap();
        assert_eq!(value["schema_version"], 1);
        assert!(value["error"]["message"].as_str().unwrap().chars().count() <= 4_001);
        for _ in 0..24 {
            persist(directory.path(), &bundle.report).unwrap();
        }
        let count = fs::read_dir(directory.path().join("diagnostics/errors"))
            .unwrap()
            .count();
        assert_eq!(count, MAX_REPORTS);
    }

    #[test]
    fn event_selection_keeps_neighbors_and_honours_opt_out() {
        let directory = tempdir().unwrap();
        fs::create_dir_all(directory.path().join("logs")).unwrap();
        let mut log = String::new();
        for index in 0..40 {
            log.push_str(&format!("{{\"ts_unix_ms\":{index},\"level\":\"info\",\"component\":\"ui\",\"event\":\"step\",\"status\":\"ok\"}}\n"));
            if index == 20 {
                log.push_str("{\"ts_unix_ms\":21,\"level\":\"error\",\"component\":\"ui\",\"event\":\"ui.sample\",\"reason\":\"bad\"}\n");
            }
        }
        fs::write(directory.path().join("logs/core.jsonl"), log).unwrap();
        let input = DiagnosticInput {
            code: "ui.sample".to_owned(),
            message: "bad".to_owned(),
            component: Some("ui".to_owned()),
            include_hardware: Some(false),
            ..DiagnosticInput::default()
        };
        let events = build_bundle(directory.path(), &input, &[], None)
            .report
            .events
            .unwrap();
        assert_eq!(events.len(), MAX_EVENTS);
        assert!(events.iter().any(|event| event["event"] == "ui.sample"));
        let without = build_bundle(
            directory.path(),
            &DiagnosticInput {
                include_logs: Some(false),
                ..input
            },
            &[],
            None,
        );
        assert!(without.report.events.is_none());
    }

    #[test]
    fn automatic_reports_do_not_duplicate_the_same_recent_event() {
        let directory = tempdir().unwrap();
        let record = serde_json::json!({
            "level": "error",
            "component": "provider",
            "event": "provider.connection_failed",
            "reason": "connection refused"
        });
        capture_log_error(directory.path(), &record);
        capture_log_error(directory.path(), &record);
        let count = fs::read_dir(directory.path().join("diagnostics/errors"))
            .unwrap()
            .count();
        assert_eq!(count, 1);
    }
}
