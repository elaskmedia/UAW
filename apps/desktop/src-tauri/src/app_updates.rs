use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter, Url};
use tauri_plugin_updater::{Update, Updater, UpdaterExt};

pub const UPDATE_SOURCE_ENV: &str = "UAW_UPDATE_URL";
pub const DEFAULT_UPDATE_SOURCE: &str =
    "https://github.com/elaskmedia/UAW/releases/latest/download/latest.json";
pub const UPDATE_PROGRESS_EVENT: &str = "uaw://app-update-progress";
const STATUS_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AppUpdateStatus {
    pub schema_version: u32,
    pub current_version: String,
    pub source_url: String,
    pub checked_at_unix_ms: Option<u64>,
    pub available_version: Option<String>,
    pub notes: Option<String>,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AppUpdateProgress {
    pub phase: String,
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
}

impl AppUpdateStatus {
    fn idle(current_version: String, source_url: String) -> Self {
        Self {
            schema_version: STATUS_SCHEMA_VERSION,
            current_version,
            source_url,
            checked_at_unix_ms: None,
            available_version: None,
            notes: None,
            last_error: None,
        }
    }

    /// Records a failed check, download or installation as a stable UI code.
    /// A rejected signature also withdraws the offered version: it came from a
    /// manifest whose package failed verification, so the panel must not present
    /// that version as available any more.
    fn record_failure(&mut self, detail: &str) {
        let code = error_code(detail);
        self.last_error = Some(code.to_owned());
        if code == "signature" {
            self.available_version = None;
            self.notes = None;
        }
    }
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis().min(u128::from(u64::MAX)) as u64)
        .unwrap_or_default()
}

fn source_text() -> String {
    std::env::var(UPDATE_SOURCE_ENV)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| DEFAULT_UPDATE_SOURCE.to_owned())
}

fn parse_source(raw: &str) -> Result<Url, String> {
    let url = Url::parse(raw).map_err(|error| format!("app-update-source: {error}"))?;
    let loopback = url
        .host_str()
        .is_some_and(|host| matches!(host, "localhost" | "127.0.0.1" | "::1" | "[::1]"));
    let secure = url.scheme() == "https" || (url.scheme() == "http" && loopback);
    if !secure || !url.username().is_empty() || url.password().is_some() || url.fragment().is_some()
    {
        return Err("app-update-source: only HTTPS or loopback HTTP URLs without credentials or fragments are allowed".to_owned());
    }
    Ok(url)
}

fn status_path(root: &Path) -> PathBuf {
    root.join("updates").join("app-status.json")
}

fn read_saved_status(root: &Path) -> Option<AppUpdateStatus> {
    let raw = fs::read(status_path(root)).ok()?;
    serde_json::from_slice(&raw).ok()
}

fn store_status(root: &Path, status: &AppUpdateStatus) -> Result<(), String> {
    let path = status_path(root);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("app-update-status: cannot create folder: {error}"))?;
    }
    let raw = serde_json::to_vec_pretty(status)
        .map_err(|error| format!("app-update-status: cannot serialize: {error}"))?;
    let temporary = path.with_extension("tmp");
    fs::write(&temporary, raw)
        .map_err(|error| format!("app-update-status: cannot write: {error}"))?;
    if path.exists() {
        fs::remove_file(&path)
            .map_err(|error| format!("app-update-status: cannot replace: {error}"))?;
    }
    fs::rename(&temporary, &path)
        .map_err(|error| format!("app-update-status: cannot publish: {error}"))
}

fn error_code(detail: &str) -> &'static str {
    let lower = detail.to_ascii_lowercase();
    if lower.contains("app-update-none") {
        "none"
    } else if lower.contains("app-update-busy") {
        "busy"
    } else if lower.contains("app-update-source")
        || lower.contains("secure protocol")
        || lower.contains("insecure transport")
        || lower.contains("invalid url")
    {
        "source"
    } else if lower.contains("signature")
        || lower.contains("signed version")
        || lower.contains("signed for version")
        || lower.contains("does not specify the version")
        || lower.contains("endpoint announced version")
        || lower.contains("version mismatch")
        || lower.contains("minisign")
        || lower.contains("public key")
    {
        "signature"
    } else if lower.contains("download")
        || lower.contains("network")
        || lower.contains("request")
        || lower.contains("connect")
        || lower.contains("timed out")
        || lower.contains("404")
    {
        "network"
    } else {
        "invalid"
    }
}

fn build_updater(app: &AppHandle) -> Result<Updater, String> {
    let endpoint = parse_source(&source_text())?;
    let builder = app
        .updater_builder()
        .no_proxy()
        .endpoints(vec![endpoint])
        .map_err(|error| error.to_string())?;
    builder.build().map_err(|error| error.to_string())
}

fn emit_progress(app: &AppHandle, phase: &str, downloaded_bytes: u64, total_bytes: Option<u64>) {
    let _ = app.emit(
        UPDATE_PROGRESS_EVENT,
        AppUpdateProgress {
            phase: phase.to_owned(),
            downloaded_bytes,
            total_bytes,
        },
    );
}

/// Returns the persisted result for the current application version and source.
/// A status left by another version or another source is never reused.
pub fn status(app: &AppHandle, root: &Path) -> AppUpdateStatus {
    let current_version = app.package_info().version.to_string();
    let source_url = source_text();
    read_saved_status(root)
        .filter(|saved| {
            saved.schema_version == STATUS_SCHEMA_VERSION
                && saved.current_version == current_version
                && saved.source_url == source_url
        })
        .unwrap_or_else(|| AppUpdateStatus::idle(current_version, source_url))
}

async fn check_once(app: &AppHandle) -> Result<Option<Update>, String> {
    build_updater(app)?
        .check()
        .await
        .map_err(|error| error.to_string())
}

/// Checks the signed release endpoint without downloading the installer.
pub async fn check(app: &AppHandle, root: &Path) -> AppUpdateStatus {
    let current_version = app.package_info().version.to_string();
    let source_url = source_text();
    let mut next = AppUpdateStatus::idle(current_version, source_url);
    next.checked_at_unix_ms = Some(now_unix_ms());
    match check_once(app).await {
        Ok(Some(update)) => {
            next.available_version = Some(update.version.clone());
            next.notes = update.body.clone();
        }
        Ok(None) => {}
        Err(detail) => next.last_error = Some(error_code(&detail).to_owned()),
    }
    let _ = store_status(root, &next);
    next
}

/// Downloads, verifies and launches the signed Windows installer. The updater
/// exits this process only after the installer starts successfully.
pub async fn install(app: &AppHandle, root: &Path) -> Result<(), String> {
    let current_version = app.package_info().version.to_string();
    let source_url = source_text();
    let mut update_status = AppUpdateStatus::idle(current_version, source_url);
    let update = check_once(app).await.inspect_err(|detail| {
        update_status.record_failure(detail);
        let _ = store_status(root, &update_status);
    })?;
    let Some(update) = update else {
        update_status.last_error = Some("none".to_owned());
        let _ = store_status(root, &update_status);
        return Err("app-update-none".to_owned());
    };

    update_status.checked_at_unix_ms = Some(now_unix_ms());
    update_status.available_version = Some(update.version.clone());
    update_status.notes = update.body.clone();
    let _ = store_status(root, &update_status);

    emit_progress(app, "downloading", 0, None);
    let download_app = app.clone();
    let mut downloaded = 0u64;
    let bytes = update
        .download(
            move |chunk, total| {
                downloaded = downloaded.saturating_add(chunk as u64);
                emit_progress(&download_app, "downloading", downloaded, total);
            },
            || {},
        )
        .await
        .map_err(|error| {
            let detail = error.to_string();
            update_status.record_failure(&detail);
            let _ = store_status(root, &update_status);
            detail
        })?;

    emit_progress(
        app,
        "installing",
        bytes.len() as u64,
        Some(bytes.len() as u64),
    );
    update.install(bytes).map_err(|error| {
        let detail = error.to_string();
        update_status.record_failure(&detail);
        let _ = store_status(root, &update_status);
        detail
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_accepts_https_and_loopback_only() {
        assert!(parse_source("https://example.com/latest.json").is_ok());
        assert!(parse_source("http://127.0.0.1:43123/latest.json").is_ok());
        assert!(parse_source("http://localhost:43123/latest.json").is_ok());
        assert!(parse_source("http://example.com/latest.json").is_err());
        assert!(parse_source("https://user:pass@example.com/latest.json").is_err());
        assert!(parse_source("https://example.com/latest.json#fragment").is_err());
    }

    #[test]
    fn updater_errors_are_reduced_to_stable_ui_codes() {
        assert_eq!(error_code("app-update-none"), "none");
        assert_eq!(error_code("app-update-busy"), "busy");
        assert_eq!(error_code("app-update-source: invalid URL"), "source");
        assert_eq!(
            error_code("The configured updater endpoint must use a secure protocol like `https`."),
            "source"
        );
        assert_eq!(error_code("signature verification failed"), "signature");
        assert_eq!(error_code("signed version mismatch"), "signature");
        assert_eq!(
            error_code("The update was signed for version 0.1.1 but the update endpoint announced version 0.1.2."),
            "signature"
        );
        assert_eq!(error_code("network request failed with 404"), "network");
        assert_eq!(error_code("unexpected archive"), "invalid");
    }

    fn offered_status() -> AppUpdateStatus {
        let mut status = AppUpdateStatus::idle(
            "1.0.1".to_owned(),
            "https://example.com/latest.json".to_owned(),
        );
        status.checked_at_unix_ms = Some(1);
        status.available_version = Some("9.9.9".to_owned());
        status.notes = Some("substituted manifest".to_owned());
        status
    }

    #[test]
    fn rejected_signature_withdraws_the_offered_version_from_the_panel_status() {
        let mut status = offered_status();
        status.record_failure(
            "The update was signed for version 0.1.1 but the update endpoint announced version 0.1.2.",
        );
        assert_eq!(status.last_error.as_deref(), Some("signature"));
        assert_eq!(status.available_version, None);
        assert_eq!(status.notes, None);
    }

    #[test]
    fn download_failure_keeps_the_verified_offer_for_a_retry() {
        let mut status = offered_status();
        status.record_failure("network request failed with 404");
        assert_eq!(status.last_error.as_deref(), Some("network"));
        assert_eq!(status.available_version.as_deref(), Some("9.9.9"));
        assert_eq!(status.notes.as_deref(), Some("substituted manifest"));
    }

    #[test]
    fn compiled_updater_configuration_is_production_safe() {
        let config: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        let updater = &config["plugins"]["updater"];
        assert_eq!(
            updater["endpoints"][0].as_str(),
            Some(DEFAULT_UPDATE_SOURCE)
        );
        assert_eq!(updater["requireSignedVersion"].as_bool(), Some(true));
        assert!(updater["pubkey"]
            .as_str()
            .is_some_and(|key| !key.is_empty()));
        assert!(updater.get("dangerousInsecureTransportProtocol").is_none());
        assert!(updater.get("dangerousAcceptInvalidCerts").is_none());
        assert!(updater.get("dangerousAcceptInvalidHostnames").is_none());
    }
}
