pub mod acestep_install;
pub mod agent;
pub mod backups;
pub mod cad;
pub mod cadquery_install;
pub mod catalog;
pub mod comfy;
pub mod components;
pub mod config;
pub mod db;
pub mod diagnostics;
pub mod documents;
pub mod engine_supervisor;
pub mod external_engines;
pub mod hardware;
pub mod hardware_profile;
pub mod image_models;
pub mod installer;
pub mod local_models;
pub mod logging;
pub mod maintenance;
pub mod mcp;
pub mod media;
pub mod music;
pub mod music_engine;
pub mod ollama_models;
pub mod ollama_setup;
pub mod p1;
pub mod pc_control;
pub mod process;
pub mod runtime;
pub mod runtime_install;
pub mod secrets;
pub mod security;
pub mod setup_center;
pub mod storage_inventory;
pub mod storage_location;
pub mod storage_migration;
pub mod storage_space;
pub mod system_monitor;
pub mod tools;
pub mod video;

use crate::config::{AppConfig, ValidatedConfig};
use crate::db::Database;
use crate::logging::StructuredLogger;
use crate::runtime::PythonRuntime;
use crate::security::{PermissionDecision, PermissionPolicy, PolicyOutcome, StorageRoot};
use serde::Serialize;
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};

pub struct P0Application {
    config: ValidatedConfig,
    _storage_root: StorageRoot,
    logger: StructuredLogger,
    database: Database,
    runtime: PythonRuntime,
    policy: PermissionPolicy,
    catalog_source_url: Option<String>,
    shutdown: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct P0Status {
    pub schema_version: String,
    pub python_pid: u32,
    pub connection_state: String,
    pub process_state: String,
    pub granted_core_scopes: Vec<String>,
}

impl P0Application {
    pub fn start() -> Result<Self, String> {
        let default_root = default_data_root()?;
        let config_path = std::env::var_os("UAW_CONFIG")
            .map(PathBuf::from)
            .unwrap_or_else(|| default_root.join("config").join("uaw.json"));
        let mut app_config = if config_path.exists() {
            AppConfig::load(&config_path)
                .map_err(|error| format!("configuration error: {error}"))?
        } else {
            AppConfig::default()
        };
        // Корень данных уже определён резолвером (портативная раскладка,
        // прежняя папка, ручной выбор из настроек или UAW_DATA_ROOT).
        // storage_root во внутреннем конфиге не должен уводить запуск
        // в другую папку, иначе выбор из настроек терялся бы после перезапуска.
        app_config.storage_root = Some(default_root.clone());
        let config = app_config
            .validate(default_root)
            .map_err(|error| format!("configuration validation error: {error}"))?;
        Self::start_validated(config)
    }

    pub fn start_with_root(root: PathBuf) -> Result<Self, String> {
        let config = AppConfig::default()
            .validate(root)
            .map_err(|error| format!("configuration validation error: {error}"))?;
        Self::start_validated(config)
    }

    fn start_validated(config: ValidatedConfig) -> Result<Self, String> {
        let root = &config.storage_root;
        fs::create_dir_all(root)
            .map_err(|error| format!("cannot create configured storage root: {error}"))?;
        let storage_root = StorageRoot::create(root)
            .map_err(|error| format!("cannot open configured storage root: {error}"))?;
        for directory in ["config", "metadata", "logs", "data", "cache", "runtime"] {
            storage_root
                .create_dir_all(Path::new(directory))
                .map_err(|error| format!("cannot create storage directory {directory}: {error}"))?;
        }
        crate::backups::apply_pending_restore(&storage_root)
            .map_err(|error| format!("cannot apply pending backup restore: {error}"))?;
        crate::components::recover_components(root)
            .map_err(|error| format!("cannot recover managed components: {error}"))?;
        let _ = crate::maintenance::rotate_active_log(root);
        let log_file = storage_root
            .open_append_file(Path::new("logs/core.jsonl"))
            .map_err(|error| format!("unsafe log path: {error}"))?;
        let logger = StructuredLogger::from_file(log_file, &config.log_level);
        logger.enable_error_capture(root);
        let maintenance = crate::maintenance::run_startup_cleanup(root);
        logger.log(
            "info",
            "rust-core",
            "maintenance.completed",
            json!(maintenance),
        );
        logger.log(
            "info",
            "rust-core",
            "application.starting",
            json!({"schema_version": config.schema_version}),
        );
        let policy = PermissionPolicy::deny_all()
            .with("core.process.manage_python", PermissionDecision::Allow)
            .with("core.database.migrate", PermissionDecision::Allow)
            .with("filesystem.write", PermissionDecision::RequireConfirmation);
        if policy.evaluate("core.database.migrate", false) != PolicyOutcome::Allow {
            return Err("Core policy denied SQLite migrations".to_owned());
        }
        let database_path = storage_root
            .resolve_for_write(Path::new("metadata/uaw.db"))
            .map_err(|error| format!("unsafe database path: {error}"))?;
        let database = Database::open(&database_path)
            .map_err(|error| format!("cannot open SQLite database: {error}"))?;
        database
            .set_state("last_started_by", "uaw-core-p0")
            .map_err(|error| format!("cannot write application state: {error}"))?;
        if policy.evaluate("core.process.manage_python", false) != PolicyOutcome::Allow {
            return Err("Core policy denied Python Runtime management".to_owned());
        }
        let runtime = match PythonRuntime::start(&config, logger.clone()) {
            Ok(runtime) => runtime,
            Err(error) => {
                logger.log(
                    "error",
                    "rust-core",
                    "application.start_failed",
                    json!({"reason": error.to_string()}),
                );
                return Err(error.to_string());
            }
        };
        logger.log(
            "info",
            "rust-core",
            "application.ready",
            json!({"python_pid": runtime.pid()}),
        );
        Ok(Self {
            catalog_source_url: config.catalog_source_url.clone(),
            config,
            _storage_root: storage_root,
            logger,
            database,
            runtime,
            policy,
            shutdown: false,
        })
    }

    pub fn status(&mut self) -> P0Status {
        self.runtime.refresh_state();
        let connection_state = match self.runtime.state() {
            runtime::ConnectionState::Starting => "starting",
            runtime::ConnectionState::Ready => "ready",
            runtime::ConnectionState::Failed(_) => "failed",
            runtime::ConnectionState::Shutdown => "shutdown",
        }
        .to_owned();
        let process_state = format!("{:?}", self.runtime.process_state());
        P0Status {
            schema_version: self.config.schema_version.clone(),
            python_pid: self.runtime.pid(),
            connection_state,
            process_state,
            granted_core_scopes: vec![
                "core.database.migrate".to_owned(),
                "core.process.manage_python".to_owned(),
            ],
        }
    }

    pub fn health(&mut self) -> Result<Value, String> {
        self.runtime.health().map_err(|error| error.to_string())
    }

    pub fn permission(&self, scope: &str, caller_claims_confirmed: bool) -> PolicyOutcome {
        self.policy.evaluate(scope, caller_claims_confirmed)
    }

    pub fn database(&self) -> &Database {
        &self.database
    }

    pub fn storage_root(&self) -> &Path {
        &self.config.storage_root
    }

    /// Shared logger, including the registered secret registry used by redaction.
    pub fn logger(&self) -> StructuredLogger {
        self.logger.clone()
    }

    pub fn catalog_source_url(&self) -> Option<String> {
        std::env::var(crate::catalog::CATALOG_SOURCE_ENV)
            .ok()
            .filter(|value| !value.trim().is_empty())
            .or_else(|| self.catalog_source_url.clone())
    }

    pub fn shutdown(&mut self) -> Result<(), String> {
        if self.shutdown {
            return Ok(());
        }
        let result = self.runtime.shutdown().map_err(|error| error.to_string());
        self.shutdown = true;
        if let Err(error) = &result {
            self.logger.log(
                "error",
                "rust-core",
                "application.shutdown_failed",
                json!({"reason": error}),
            );
        } else {
            self.logger
                .log("info", "rust-core", "application.stopped", json!({}));
        }
        result
    }
}

pub fn default_data_root() -> Result<PathBuf, String> {
    crate::storage_location::resolve_storage_location().map(|location| location.root)
}
