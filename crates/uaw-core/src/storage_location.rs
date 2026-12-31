//! Расположение корня данных UAW: компоненты, модели, история и медиа.
//!
//! По умолчанию корень данных находится рядом с исполняемым файлом UAW
//! (портативная раскладка). Пользователь может выбрать другую папку в
//! настройках; выбор сохраняется в bootstrap-конфиге рядом с программой и
//! применяется после перезапуска. Если рядом с программой данных ещё нет, а в
//! прежней папке %LOCALAPPDATA%\UAW они есть, UAW продолжает использовать
//! прежнюю папку, чтобы обновление не теряло установленные данные.

use crate::config::AppConfig;
use serde::Serialize;
use std::fs;
use std::path::{Path, PathBuf};

pub const DATA_ROOT_ENV: &str = "UAW_DATA_ROOT";
pub const CONFIG_ENV: &str = "UAW_CONFIG";

const LEGACY_DIR_NAME: &str = "UAW";
const DATA_MARKERS: &[&str] = &[
    "metadata/uaw.db",
    "engines",
    "engine-data",
    "component-state",
    "media",
    "backups",
    "documents",
    "projects",
    "config/uaw.json",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LocationSource {
    Portable,
    Legacy,
    Manual,
    Environment,
}

impl LocationSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Portable => "portable",
            Self::Legacy => "legacy",
            Self::Manual => "manual",
            Self::Environment => "environment",
        }
    }
}

#[derive(Debug, Clone)]
pub struct StorageLocation {
    pub root: PathBuf,
    pub source: LocationSource,
    pub program_dir: PathBuf,
    pub settings_file: PathBuf,
    pub manual_root: Option<PathBuf>,
    pub legacy_root: Option<PathBuf>,
    pub warning: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct StorageLocationView {
    pub active_root: String,
    pub program_dir: String,
    pub settings_file: String,
    pub manual_root: Option<String>,
    pub pending_root: String,
    pub source: String,
    pub legacy_root: Option<String>,
    pub restart_required: bool,
    pub warning: Option<String>,
}

/// Каталог исполняемого файла UAW — портативный корень данных по умолчанию.
pub fn program_dir() -> Result<PathBuf, String> {
    let executable = std::env::current_exe()
        .map_err(|error| format!("cannot locate UAW executable: {error}"))?;
    executable
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| "UAW executable has no parent directory".to_owned())
}

/// Bootstrap-конфиг рядом с программой: в нём хранится ручной выбор папки.
pub fn settings_file_path(program_dir: &Path) -> PathBuf {
    std::env::var_os(CONFIG_ENV)
        .map(PathBuf::from)
        .unwrap_or_else(|| program_dir.join("config").join("uaw.json"))
}

/// Прежний корень данных (%LOCALAPPDATA%\UAW) до перехода на портативную раскладку.
pub fn legacy_root_dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|dir| PathBuf::from(dir).join(LEGACY_DIR_NAME))
}

/// Есть ли в папке признаки корня данных UAW.
pub fn looks_like_data_root(directory: &Path) -> bool {
    if !directory.is_dir() {
        return false;
    }
    DATA_MARKERS
        .iter()
        .any(|relative| directory.join(relative).exists())
}

/// То же, но без `config/uaw.json`: в папке программы этот файл является
/// bootstrap-настройкой и сам по себе не означает наличия пользовательских
/// данных. Иначе после сброса ручного выбора UAW не смог бы вернуться к
/// прежнему корню.
pub fn looks_like_data_root_without_bootstrap_config(directory: &Path) -> bool {
    if !directory.is_dir() {
        return false;
    }
    DATA_MARKERS
        .iter()
        .filter(|relative| **relative != "config/uaw.json")
        .any(|relative| directory.join(relative).exists())
}

/// Значение поля storage_root из файла настроек, если оно задано.
pub fn saved_storage_root(config_file: &Path) -> Option<PathBuf> {
    configured_storage_root(config_file)
}

fn configured_storage_root(config_file: &Path) -> Option<PathBuf> {
    if !config_file.is_file() {
        return None;
    }
    let config = AppConfig::load(config_file).ok()?;
    config
        .storage_root
        .filter(|path| !path.as_os_str().is_empty())
}

/// Корень данных, который будет использован при следующем запуске.
pub fn resolve_storage_location() -> Result<StorageLocation, String> {
    let program_dir = program_dir()?;
    let settings_file = settings_file_path(&program_dir);
    let env_override = std::env::var_os(DATA_ROOT_ENV).map(PathBuf::from);
    let legacy_dir = legacy_root_dir();
    resolve_storage_location_with(
        &program_dir,
        &settings_file,
        env_override.as_deref(),
        legacy_dir.as_deref(),
    )
}

/// Чистая часть выбора корня без обращения к переменным окружения.
pub fn resolve_storage_location_with(
    program_dir: &Path,
    settings_file: &Path,
    env_override: Option<&Path>,
    legacy_dir: Option<&Path>,
) -> Result<StorageLocation, String> {
    let manual_root = configured_storage_root(settings_file);
    let legacy_root = legacy_dir
        .filter(|dir| dir.is_absolute() && *dir != program_dir && looks_like_data_root(dir))
        .map(Path::to_path_buf);

    if let Some(env_root) = env_override {
        if !env_root.is_absolute() {
            return Err("UAW_DATA_ROOT must be an absolute path".to_owned());
        }
        return Ok(StorageLocation {
            root: env_root.to_path_buf(),
            source: LocationSource::Environment,
            program_dir: program_dir.to_path_buf(),
            settings_file: settings_file.to_path_buf(),
            manual_root,
            legacy_root,
            warning: None,
        });
    }

    let mut warning = None;
    if let Some(manual) = manual_root.as_deref() {
        if !manual.is_absolute() {
            warning = Some(
                "В настройках указан относительный путь к папке данных. Используется расположение по умолчанию."
                    .to_owned(),
            );
        } else {
            match fs::create_dir_all(manual) {
                Ok(()) if manual.is_dir() => {
                    return Ok(StorageLocation {
                        root: manual.to_path_buf(),
                        source: LocationSource::Manual,
                        program_dir: program_dir.to_path_buf(),
                        settings_file: settings_file.to_path_buf(),
                        manual_root,
                        legacy_root,
                        warning: None,
                    });
                }
                Ok(()) => {
                    warning = Some(format!(
                        "Выбранная папка данных «{}» указывает на файл. Используется расположение по умолчанию.",
                        manual.display()
                    ));
                }
                Err(error) => {
                    warning = Some(format!(
                        "Выбранная папка данных «{}» недоступна: {error}. Используется расположение по умолчанию.",
                        manual.display()
                    ));
                }
            }
        }
    }

    let portable_has_data = looks_like_data_root_without_bootstrap_config(program_dir);
    let (candidate, source) = if portable_has_data {
        (program_dir.to_path_buf(), LocationSource::Portable)
    } else if let Some(legacy) = legacy_root.clone() {
        (legacy, LocationSource::Legacy)
    } else {
        (program_dir.to_path_buf(), LocationSource::Portable)
    };

    // Прежний механизм: storage_root в config/uaw.json выбранного корня.
    if source == LocationSource::Legacy {
        let legacy_config = candidate.join("config").join("uaw.json");
        if legacy_config != settings_file {
            if let Some(configured) = configured_storage_root(&legacy_config) {
                if configured.is_absolute() && configured != candidate {
                    return Ok(StorageLocation {
                        root: configured.clone(),
                        source: LocationSource::Manual,
                        program_dir: program_dir.to_path_buf(),
                        settings_file: settings_file.to_path_buf(),
                        manual_root: Some(configured),
                        legacy_root,
                        warning,
                    });
                }
            }
        }
    }

    Ok(StorageLocation {
        root: candidate,
        source,
        program_dir: program_dir.to_path_buf(),
        settings_file: settings_file.to_path_buf(),
        manual_root,
        legacy_root,
        warning,
    })
}

/// Проверяет и при необходимости создаёт папку данных, подтверждая запись.
pub fn validate_storage_directory(path: &Path) -> Result<PathBuf, String> {
    let text = path.to_string_lossy();
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err("Укажите папку для данных UAW.".to_owned());
    }
    let candidate = PathBuf::from(trimmed);
    if !candidate.is_absolute() {
        return Err("Нужен полный путь к папке данных, например D:\\UAW.".to_owned());
    }
    if candidate.exists() && !candidate.is_dir() {
        return Err(format!(
            "Путь «{}» указывает на файл. Выберите папку.",
            candidate.display()
        ));
    }
    fs::create_dir_all(&candidate).map_err(|error| {
        format!(
            "Не удалось создать папку данных «{}»: {error}",
            candidate.display()
        )
    })?;
    let probe = candidate.join(format!(".uaw-write-test-{}", std::process::id()));
    fs::write(&probe, b"uaw").map_err(|error| {
        format!(
            "Нет прав на запись в папку данных «{}»: {error}",
            candidate.display()
        )
    })?;
    let _ = fs::remove_file(&probe);
    Ok(candidate)
}

/// Сохраняет ручной выбор папки данных в bootstrap-конфиге рядом с программой.
/// None возвращает расположение по умолчанию.
pub fn save_storage_root_override(storage_root: Option<&Path>) -> Result<(), String> {
    if let Some(value) = std::env::var_os(DATA_ROOT_ENV) {
        if !value.is_empty() {
            return Err(
                "Корень данных задан переменной окружения UAW_DATA_ROOT. Снимите её, чтобы изменять папку из настроек."
                    .to_owned(),
            );
        }
    }
    let program_dir = program_dir()?;
    let settings_file = settings_file_path(&program_dir);
    save_storage_root_override_at(&settings_file, storage_root)
}

/// Тестируемая часть сохранения: пишет только в указанный файл настроек.
pub fn save_storage_root_override_at(
    settings_file: &Path,
    storage_root: Option<&Path>,
) -> Result<(), String> {
    let mut config = if settings_file.is_file() {
        AppConfig::load(settings_file).map_err(|error| {
            format!(
                "Не удалось прочитать настройки «{}»: {error}",
                settings_file.display()
            )
        })?
    } else {
        AppConfig::default()
    };
    match storage_root {
        Some(path) => {
            config.storage_root = Some(validate_storage_directory(path)?);
        }
        None => config.storage_root = None,
    }
    let mut bytes = serde_json::to_vec_pretty(&config).map_err(|error| error.to_string())?;
    bytes.push(b'\n');
    if let Some(parent) = settings_file.parent() {
        fs::create_dir_all(parent).map_err(|error| {
            format!(
                "Не удалось создать каталог настроек «{}»: {error}",
                parent.display()
            )
        })?;
    }
    let temporary = settings_file.with_extension("json.tmp");
    fs::write(&temporary, &bytes).map_err(|error| {
        format!(
            "Не удалось записать настройки «{}»: {error}",
            settings_file.display()
        )
    })?;
    fs::rename(&temporary, settings_file).map_err(|error| {
        let _ = fs::remove_file(&temporary);
        format!(
            "Не удалось сохранить настройки «{}»: {error}",
            settings_file.display()
        )
    })?;
    Ok(())
}

/// Представление для экрана настроек: активный корень и корень следующего запуска.
pub fn storage_location_view(active_root: &Path) -> Result<StorageLocationView, String> {
    let location = resolve_storage_location()?;
    Ok(storage_location_view_from(active_root, &location))
}

pub fn storage_location_view_from(
    active_root: &Path,
    location: &StorageLocation,
) -> StorageLocationView {
    StorageLocationView {
        active_root: plain_path(active_root),
        program_dir: plain_path(&location.program_dir),
        settings_file: plain_path(&location.settings_file),
        manual_root: location.manual_root.as_deref().map(plain_path),
        pending_root: plain_path(&location.root),
        source: location.source.as_str().to_owned(),
        legacy_root: location.legacy_root.as_deref().map(plain_path),
        restart_required: !same_location(active_root, &location.root),
        warning: location.warning.clone(),
    }
}

pub fn plain_path(path: &Path) -> String {
    let text = path.display().to_string();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = text.strip_prefix(r"\\?\") {
        rest.to_owned()
    } else {
        text
    }
}

fn same_location(left: &Path, right: &Path) -> bool {
    match (fs::canonicalize(left), fs::canonicalize(right)) {
        (Ok(left), Ok(right)) => left == right,
        _ => plain_path(left)
            .trim_end_matches(['\\', '/'])
            .eq_ignore_ascii_case(plain_path(right).trim_end_matches(['\\', '/'])),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn make_data_root(directory: &Path) {
        fs::create_dir_all(directory.join("metadata")).unwrap();
        fs::write(directory.join("metadata").join("uaw.db"), b"db").unwrap();
    }

    #[test]
    fn portable_program_directory_is_the_default_root() {
        let directory = tempdir().unwrap();
        let program = directory.path().join("UAW");
        fs::create_dir_all(&program).unwrap();
        let settings = program.join("config").join("uaw.json");
        let location = resolve_storage_location_with(&program, &settings, None, None).unwrap();
        assert_eq!(location.root, program);
        assert_eq!(location.source, LocationSource::Portable);
        assert!(location.warning.is_none());
    }

    #[test]
    fn legacy_directory_is_used_until_the_program_directory_has_data() {
        let directory = tempdir().unwrap();
        let program = directory.path().join("UAW");
        let legacy = directory.path().join("legacy");
        fs::create_dir_all(&program).unwrap();
        make_data_root(&legacy);
        let settings = program.join("config").join("uaw.json");

        let location =
            resolve_storage_location_with(&program, &settings, None, Some(&legacy)).unwrap();
        assert_eq!(location.root, legacy);
        assert_eq!(location.source, LocationSource::Legacy);
        assert_eq!(location.legacy_root.as_deref(), Some(legacy.as_path()));

        make_data_root(&program);
        let location =
            resolve_storage_location_with(&program, &settings, None, Some(&legacy)).unwrap();
        assert_eq!(location.root, program);
        assert_eq!(location.source, LocationSource::Portable);
    }

    #[test]
    fn bootstrap_config_does_not_hide_an_existing_legacy_root() {
        let directory = tempdir().unwrap();
        let program = directory.path().join("UAW");
        let legacy = directory.path().join("legacy");
        fs::create_dir_all(&program).unwrap();
        make_data_root(&legacy);
        let settings = program.join("config").join("uaw.json");
        save_storage_root_override_at(&settings, None).unwrap();

        let location =
            resolve_storage_location_with(&program, &settings, None, Some(&legacy)).unwrap();
        assert_eq!(location.root, legacy);
        assert_eq!(location.source, LocationSource::Legacy);
    }

    #[test]
    fn environment_override_wins_over_saved_manual_choice() {
        let directory = tempdir().unwrap();
        let program = directory.path().join("UAW");
        let manual = directory.path().join("manual");
        let environment = directory.path().join("environment");
        fs::create_dir_all(&program).unwrap();
        let settings = program.join("config").join("uaw.json");
        save_storage_root_override_at(&settings, Some(&manual)).unwrap();
        let location =
            resolve_storage_location_with(&program, &settings, Some(&environment), None).unwrap();
        assert_eq!(location.root, environment);
        assert_eq!(location.source, LocationSource::Environment);
        assert_eq!(location.manual_root.as_deref(), Some(manual.as_path()));
    }

    #[test]
    fn manual_override_is_persisted_and_can_be_reset() {
        let directory = tempdir().unwrap();
        let program = directory.path().join("UAW");
        fs::create_dir_all(&program).unwrap();
        let settings = program.join("config").join("uaw.json");
        let target = directory.path().join("custom-data");

        save_storage_root_override_at(&settings, Some(&target)).unwrap();
        assert!(target.is_dir());
        let saved = AppConfig::load(&settings).unwrap();
        assert_eq!(saved.storage_root.as_deref(), Some(target.as_path()));
        assert_eq!(saved.schema_version, "1.0");

        let location = resolve_storage_location_with(&program, &settings, None, None).unwrap();
        assert_eq!(location.root, target);
        assert_eq!(location.source, LocationSource::Manual);
        assert_eq!(location.manual_root.as_deref(), Some(target.as_path()));

        save_storage_root_override_at(&settings, None).unwrap();
        let saved = AppConfig::load(&settings).unwrap();
        assert!(saved.storage_root.is_none());
        let location = resolve_storage_location_with(&program, &settings, None, None).unwrap();
        assert_eq!(location.root, program);
        assert_eq!(location.source, LocationSource::Portable);
    }

    #[test]
    fn relative_and_file_targets_are_rejected() {
        assert!(validate_storage_directory(Path::new("relative\\folder")).is_err());
        let directory = tempdir().unwrap();
        let file = directory.path().join("file.txt");
        fs::write(&file, b"x").unwrap();
        assert!(validate_storage_directory(&file).is_err());
        let nested_under_file = file.join("data");
        assert!(validate_storage_directory(&nested_under_file).is_err());
    }

    #[test]
    fn unavailable_manual_directory_falls_back_with_warning() {
        let directory = tempdir().unwrap();
        let program = directory.path().join("UAW");
        fs::create_dir_all(&program).unwrap();
        let settings = program.join("config").join("uaw.json");
        fs::create_dir_all(settings.parent().unwrap()).unwrap();
        let blocker = directory.path().join("blocker");
        fs::write(&blocker, b"x").unwrap();
        let config = AppConfig {
            storage_root: Some(blocker.join("data")),
            ..AppConfig::default()
        };
        fs::write(&settings, serde_json::to_vec(&config).unwrap()).unwrap();

        let location = resolve_storage_location_with(&program, &settings, None, None).unwrap();
        assert_eq!(location.root, program);
        assert_eq!(location.source, LocationSource::Portable);
        assert!(location.warning.is_some());
    }

    #[test]
    fn view_reports_restart_requirement_and_plain_paths() {
        let directory = tempdir().unwrap();
        let program = directory.path().join("UAW");
        let manual = directory.path().join("manual");
        fs::create_dir_all(&program).unwrap();
        let settings = program.join("config").join("uaw.json");
        save_storage_root_override_at(&settings, Some(&manual)).unwrap();
        let location = resolve_storage_location_with(&program, &settings, None, None).unwrap();

        let view = storage_location_view_from(&program, &location);
        assert!(view.restart_required);
        assert_eq!(view.source, "manual");
        assert_eq!(view.pending_root, plain_path(&manual));

        let view = storage_location_view_from(&manual, &location);
        assert!(!view.restart_required);
    }
}
