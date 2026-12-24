use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppConfig {
    pub schema_version: String,
    pub storage_root: Option<PathBuf>,
    pub log_level: String,
    pub python: PythonConfig,
    #[serde(default)]
    pub catalog: CatalogConfig,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CatalogConfig {
    #[serde(default)]
    pub source_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PythonConfig {
    pub executable: Option<PathBuf>,
    pub source_dir: Option<PathBuf>,
    pub module: String,
    pub hello_timeout_ms: u64,
    pub request_timeout_ms: u64,
    pub shutdown_timeout_ms: u64,
    pub max_message_bytes: usize,
}

#[derive(Debug, Clone)]
pub struct ValidatedConfig {
    pub schema_version: String,
    pub storage_root: PathBuf,
    pub log_level: String,
    pub python: PythonConfig,
    pub catalog_source_url: Option<String>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            schema_version: "1.0".to_owned(),
            storage_root: None,
            log_level: "info".to_owned(),
            python: PythonConfig {
                executable: None,
                source_dir: None,
                module: "uaw_orchestrator".to_owned(),
                hello_timeout_ms: 10_000,
                request_timeout_ms: 5_000,
                shutdown_timeout_ms: 3_000,
                max_message_bytes: 65_536,
            },
            catalog: CatalogConfig::default(),
        }
    }
}

impl AppConfig {
    pub fn from_json_str(raw: &str) -> Result<Self, ConfigError> {
        let value: Value =
            serde_json::from_str(raw).map_err(|error| ConfigError::Invalid(error.to_string()))?;
        reject_secret_fields(&value, "$")?;
        serde_json::from_value(value).map_err(|error| ConfigError::Invalid(error.to_string()))
    }

    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let raw = fs::read_to_string(path).map_err(|error| ConfigError::Io(error.to_string()))?;
        Self::from_json_str(&raw)
    }

    pub fn validate(self, default_storage_root: PathBuf) -> Result<ValidatedConfig, ConfigError> {
        if self.schema_version != "1.0" {
            return Err(ConfigError::Invalid(
                "schema_version must be 1.0".to_owned(),
            ));
        }
        if !matches!(
            self.log_level.as_str(),
            "trace" | "debug" | "info" | "warn" | "error"
        ) {
            return Err(ConfigError::Invalid("log_level is invalid".to_owned()));
        }
        let storage_root = self.storage_root.unwrap_or(default_storage_root);
        if !storage_root.is_absolute() {
            return Err(ConfigError::Invalid(
                "storage_root must be an absolute path".to_owned(),
            ));
        }
        if self.python.module.is_empty()
            || self.python.module.len() > 128
            || !self.python.module.split('.').all(|part| {
                !part.is_empty()
                    && part
                        .chars()
                        .all(|character| character.is_ascii_alphanumeric() || character == '_')
            })
        {
            return Err(ConfigError::Invalid("python.module is invalid".to_owned()));
        }
        if !(100..=60_000).contains(&self.python.hello_timeout_ms)
            || !(100..=60_000).contains(&self.python.request_timeout_ms)
            || !(100..=60_000).contains(&self.python.shutdown_timeout_ms)
        {
            return Err(ConfigError::Invalid(
                "python timeouts must be between 100 and 60000 ms".to_owned(),
            ));
        }
        if !(1_024..=1_048_576).contains(&self.python.max_message_bytes) {
            return Err(ConfigError::Invalid(
                "python.max_message_bytes must be between 1024 and 1048576".to_owned(),
            ));
        }
        if let Some(source_url) = &self.catalog.source_url {
            crate::catalog::validate_source_url(source_url)
                .map_err(|_| ConfigError::Invalid("catalog.source_url is invalid".to_owned()))?;
        }
        Ok(ValidatedConfig {
            schema_version: self.schema_version,
            storage_root,
            log_level: self.log_level,
            python: self.python,
            catalog_source_url: self.catalog.source_url,
        })
    }
}

fn reject_secret_fields(value: &Value, location: &str) -> Result<(), ConfigError> {
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                let normalized = key.to_ascii_lowercase();
                let looks_secret = [
                    "secret",
                    "token",
                    "password",
                    "api_key",
                    "apikey",
                    "credential",
                ]
                .iter()
                .any(|word| normalized.contains(word));
                if looks_secret {
                    return Err(ConfigError::Invalid(format!(
                        "secret-like configuration field is forbidden at {location}.{key}"
                    )));
                }
                reject_secret_fields(child, &format!("{location}.{key}"))?;
            }
        }
        Value::Array(items) => {
            for (index, child) in items.iter().enumerate() {
                reject_secret_fields(child, &format!("{location}[{index}]"))?;
            }
        }
        _ => {}
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub enum ConfigError {
    Io(String),
    Invalid(String),
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(message) | Self::Invalid(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for ConfigError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_configuration_validates_with_an_absolute_root() {
        let root = std::env::temp_dir().join("uaw-config-test");
        let valid = AppConfig::default().validate(root.clone()).unwrap();
        assert_eq!(valid.storage_root, root);
        assert_eq!(valid.python.max_message_bytes, 65_536);
    }

    #[test]
    fn invalid_values_are_rejected() {
        let config = AppConfig {
            log_level: "verbose".to_owned(),
            ..AppConfig::default()
        };
        assert!(config.clone().validate(std::env::temp_dir()).is_err());
        let config = AppConfig {
            python: PythonConfig {
                request_timeout_ms: 0,
                ..AppConfig::default().python
            },
            ..AppConfig::default()
        };
        assert!(config.validate(std::env::temp_dir()).is_err());
    }

    #[test]
    fn secret_fields_are_rejected_without_echoing_the_value() {
        let secret = "VALUE_MUST_NOT_APPEAR_3381";
        let raw = format!("{{\"api_key\":\"{secret}\"}}");
        let error = AppConfig::from_json_str(&raw).unwrap_err().to_string();
        assert!(error.contains("secret-like"));
        assert!(!error.contains(secret));
    }

    #[test]
    fn unknown_fields_are_rejected() {
        let raw = r#"{"schema_version":"1.0","log_level":"info","python":{"module":"m","hello_timeout_ms":1000,"request_timeout_ms":1000,"shutdown_timeout_ms":1000,"max_message_bytes":4096},"unknown":true}"#;
        assert!(AppConfig::from_json_str(raw).is_err());
    }

    #[test]
    fn catalog_source_requires_https_and_remains_optional() {
        let mut config = AppConfig::default();
        config.catalog.source_url = Some("http://updates.example/catalog.json".to_owned());
        assert!(config.clone().validate(std::env::temp_dir()).is_err());

        config.catalog.source_url = Some("https://updates.example/catalog.json".to_owned());
        let validated = config.validate(std::env::temp_dir()).unwrap();
        assert_eq!(
            validated.catalog_source_url.as_deref(),
            Some("https://updates.example/catalog.json")
        );
    }
}
