use crate::hardware::{find_in_path, find_managed_engine};
use crate::process::{
    external_path, prepare_sandbox_directory, run_bounded, sandboxed_environment, ProcessOutput,
    ProcessSpec, SandboxPolicy,
};
use crate::security::StorageRoot;
use serde::Deserialize;
use serde_json::{json, Value};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

const TRANSFORM_TIMEOUT: Duration = Duration::from_secs(15 * 60);
const VERSION_TIMEOUT: Duration = Duration::from_secs(60);
const OUTPUT_LIMIT: usize = 256 * 1024;

pub const BLENDER_COMPONENT: &str = "blender";
pub const FREECAD_COMPONENT: &str = "freecad";
pub const BLENDER_FORMATS: &[&str] = &["stl", "obj", "gltf", "glb"];

#[derive(Debug, Clone, Deserialize)]
pub struct ModelConvertInput {
    pub source: String,
    pub destination: String,
}

/// Версия внешнего движка, полученная из его собственного вывода.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineVersion {
    pub version: String,
    pub raw: String,
}

pub struct ExternalEngineService {
    root: StorageRoot,
    sandbox_temp: PathBuf,
}

impl ExternalEngineService {
    pub fn open(storage_root: &Path) -> Result<Self, String> {
        let root = StorageRoot::create(storage_root).map_err(|error| error.to_string())?;
        for directory in ["artifacts", "runtime"] {
            root.create_dir_all(Path::new(directory))
                .map_err(|error| error.to_string())?;
        }
        let artifacts = root.canonical().join("artifacts");
        // These directories are checked again immediately before spawning an
        // optional engine, so denied labels do not abort desktop startup.
        let _ = prepare_sandbox_directory(&artifacts);
        let sandbox_temp = root.canonical().join("sandbox-tmp");
        let _ = prepare_sandbox_directory(&sandbox_temp);
        Ok(Self { root, sandbox_temp })
    }

    pub fn storage_root(&self) -> &Path {
        self.root.canonical()
    }

    /// Blender из управляемой установки UAW или из PATH.
    pub fn blender_executable(&self) -> Option<PathBuf> {
        find_managed_engine(
            self.root.canonical(),
            BLENDER_COMPONENT,
            &["blender.exe", "blender"],
        )
        .or_else(|| find_in_path(&["blender.exe", "blender"]))
    }

    /// FreeCADCmd из управляемой установки UAW или из PATH.
    pub fn freecad_executable(&self) -> Option<PathBuf> {
        find_managed_engine(
            self.root.canonical(),
            FREECAD_COMPONENT,
            &["FreeCADCmd.exe", "freecadcmd.exe", "freecadcmd"],
        )
        .or_else(|| find_in_path(&["FreeCADCmd.exe", "freecadcmd.exe", "freecadcmd"]))
    }

    pub fn blender_missing_message() -> &'static str {
        "Blender не найден: установите его в разделе «Оборудование и движки» или добавьте в PATH"
    }

    pub fn freecad_missing_message() -> &'static str {
        "FreeCADCmd не найден: установите FreeCAD в разделе «Оборудование и движки» или добавьте в PATH"
    }

    /// Спрашивает версию у Blender в том же restricted LUA/Low sandbox,
    /// в котором выполняются преобразования.
    pub fn blender_version(&self) -> Result<EngineVersion, String> {
        let executable = self
            .blender_executable()
            .ok_or_else(|| Self::blender_missing_message().to_owned())?;
        let raw = self.run_version(&executable, &["--version"])?;
        let line = raw
            .lines()
            .map(str::trim)
            .find(|line| line.to_ascii_lowercase().starts_with("blender"))
            .ok_or_else(|| format!("Blender не сообщил версию: {}", tail(raw.as_bytes())))?;
        let version = line
            .split_whitespace()
            .nth(1)
            .unwrap_or_default()
            .trim_end_matches(|character: char| !character.is_ascii_digit() && character != '.')
            .to_owned();
        if version.is_empty() {
            return Err(format!(
                "Blender не сообщил версию: {}",
                tail(raw.as_bytes())
            ));
        }
        Ok(EngineVersion {
            version,
            raw: line.to_owned(),
        })
    }

    /// Спрашивает версию у FreeCADCmd в restricted LUA/Low sandbox.
    pub fn freecad_version(&self) -> Result<EngineVersion, String> {
        let executable = self
            .freecad_executable()
            .ok_or_else(|| Self::freecad_missing_message().to_owned())?;
        let raw = self.run_version(&executable, &["--version"])?;
        let line = raw
            .lines()
            .map(str::trim)
            .find(|line| line.to_ascii_lowercase().starts_with("freecad"))
            .ok_or_else(|| format!("FreeCADCmd не сообщил версию: {}", tail(raw.as_bytes())))?;
        let version = line
            .split_whitespace()
            .nth(1)
            .unwrap_or_default()
            .to_owned();
        if version.is_empty() {
            return Err(format!(
                "FreeCADCmd не сообщил версию: {}",
                tail(raw.as_bytes())
            ));
        }
        Ok(EngineVersion {
            version,
            raw: line.to_owned(),
        })
    }

    /// Конвертация модели через Blender в restricted sandbox. Пишет только в
    /// указанный файл назначения и возвращает его размер. Вызывающий код сам
    /// проверяет результат до публикации.
    pub fn convert_blender(
        &self,
        source: &Path,
        destination: &Path,
        source_kind: &str,
        target_kind: &str,
    ) -> Result<u64, String> {
        if !BLENDER_FORMATS.contains(&source_kind) || !BLENDER_FORMATS.contains(&target_kind) {
            return Err("Blender adapter supports stl, obj, gltf and glb".to_owned());
        }
        let executable = self
            .blender_executable()
            .ok_or_else(|| Self::blender_missing_message().to_owned())?;
        self.ensure_parent(destination)?;
        let (script, _script_guard) =
            self.write_runtime_script("runtime/blender_convert.py", BLENDER_SCRIPT)?;
        let args = vec![
            "--background".to_owned(),
            "--factory-startup".to_owned(),
            "--python".to_owned(),
            external_path(&script).to_string_lossy().into_owned(),
            "--".to_owned(),
            external_path(source).to_string_lossy().into_owned(),
            external_path(destination).to_string_lossy().into_owned(),
            source_kind.to_owned(),
            target_kind.to_owned(),
        ];
        let output = self.run_engine(&executable, args, TRANSFORM_TIMEOUT)?;
        if output.timed_out {
            return Err("Blender conversion timed out after 15 minutes".to_owned());
        }
        if !output.status.is_some_and(|status| status.success()) {
            return Err(format!(
                "Blender conversion failed: {}",
                tail(&output.stderr)
            ));
        }
        published_file_size(
            destination,
            "Blender завершился, но не создал файл результата. Проверьте исходную модель и версию Blender.",
        )
    }

    /// Экспорт FCStd в STEP через FreeCADCmd в restricted sandbox.
    pub fn export_step(&self, source: &Path, destination: &Path) -> Result<u64, String> {
        if extension(source)? != "fcstd" || extension(destination)? != "step" {
            return Err("FreeCAD adapter accepts FCStd to STEP".to_owned());
        }
        let executable = self
            .freecad_executable()
            .ok_or_else(|| Self::freecad_missing_message().to_owned())?;
        self.ensure_parent(destination)?;
        let (script, _script_guard) =
            self.write_runtime_script("runtime/freecad_export.py", FREECAD_SCRIPT)?;
        let args = vec![
            external_path(&script).to_string_lossy().into_owned(),
            external_path(source).to_string_lossy().into_owned(),
            external_path(destination).to_string_lossy().into_owned(),
        ];
        let output = self.run_engine(&executable, args, TRANSFORM_TIMEOUT)?;
        if output.timed_out {
            return Err("FreeCAD export timed out after 15 minutes".to_owned());
        }
        if !output.status.is_some_and(|status| status.success()) {
            return Err(format!("FreeCAD export failed: {}", tail(&output.stderr)));
        }
        published_file_size(
            destination,
            "FreeCADCmd завершился, но не создал файл STEP. Проверьте документ FCStd.",
        )
    }

    pub fn blender_convert(&self, input: ModelConvertInput) -> Result<Value, String> {
        let source = self.resolve_existing(&input.source)?;
        let destination = self.resolve_output(&input.destination)?;
        let source_kind = extension(&source)?;
        let destination_kind = extension(&destination)?;
        let bytes = self.convert_blender(&source, &destination, &source_kind, &destination_kind)?;
        Ok(
            json!({"engine":"blender","source":input.source,"destination":input.destination,"bytes":bytes}),
        )
    }

    pub fn freecad_export_step(&self, input: ModelConvertInput) -> Result<Value, String> {
        let source = self.resolve_existing(&input.source)?;
        let destination = self.resolve_output(&input.destination)?;
        let bytes = self.export_step(&source, &destination)?;
        Ok(
            json!({"engine":"freecad","source":input.source,"destination":input.destination,"bytes":bytes}),
        )
    }

    fn run_version(&self, executable: &Path, args: &[&str]) -> Result<String, String> {
        let output = self.run_engine(
            executable,
            args.iter().map(|value| (*value).to_owned()).collect(),
            VERSION_TIMEOUT,
        )?;
        if output.timed_out {
            return Err("движок не ответил на запрос версии за 60 секунд".to_owned());
        }
        let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr);
        if !stderr.trim().is_empty() {
            if !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(&stderr);
        }
        if text.trim().is_empty() {
            return Err(format!(
                "движок завершился без вывода версии (код {:?})",
                output.status.and_then(|status| status.code())
            ));
        }
        Ok(text)
    }

    fn ensure_parent(&self, destination: &Path) -> Result<(), String> {
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| format!("cannot create output directory: {error}"))?;
        }
        Ok(())
    }

    fn resolve_existing(&self, value: &str) -> Result<PathBuf, String> {
        let path = self
            .root
            .resolve_for_read(&Path::new("artifacts").join(safe_relative(value)?))
            .map_err(|error| error.to_string())?;
        if !path.is_file() {
            return Err("model source is not a file".to_owned());
        }
        Ok(path)
    }
    fn resolve_output(&self, value: &str) -> Result<PathBuf, String> {
        let relative = Path::new("artifacts").join(safe_relative(value)?);
        if let Some(parent) = relative.parent() {
            self.root
                .create_dir_all(parent)
                .map_err(|error| error.to_string())?;
        }
        self.root
            .resolve_for_write(&relative)
            .map_err(|error| error.to_string())
    }
    fn write_runtime_script(
        &self,
        path: &str,
        contents: &str,
    ) -> Result<(PathBuf, fs::File), String> {
        let relative = Path::new(path);
        let mut file = self
            .root
            .open_write_file(relative, false)
            .map_err(|error| error.to_string())?;
        file.write_all(contents.as_bytes())
            .and_then(|_| file.flush())
            .map_err(|error| error.to_string())?;
        Ok((self.root.canonical().join(relative), file))
    }

    fn run_engine(
        &self,
        executable: &Path,
        args: Vec<String>,
        timeout: Duration,
    ) -> Result<ProcessOutput, String> {
        prepare_sandbox_directory(&self.root.canonical().join("artifacts"))?;
        prepare_sandbox_directory(&self.sandbox_temp)?;
        run_bounded(
            &ProcessSpec {
                program: executable.to_path_buf(),
                args,
                cwd: external_path(self.root.canonical()),
                env: sandboxed_environment(&self.sandbox_temp),
                sandbox: SandboxPolicy::Restricted,
            },
            timeout,
            OUTPUT_LIMIT,
        )
        .map_err(|error| format!("cannot run external engine: {error}"))
    }
}

fn published_file_size(destination: &Path, missing_message: &str) -> Result<u64, String> {
    let metadata = fs::metadata(destination).map_err(|_| missing_message.to_owned())?;
    if !metadata.is_file() || metadata.len() == 0 {
        return Err(missing_message.to_owned());
    }
    Ok(metadata.len())
}

fn extension(path: &Path) -> Result<String, String> {
    path.extension()
        .and_then(|value| value.to_str())
        .map(str::to_ascii_lowercase)
        .ok_or_else(|| "file extension is required".to_owned())
}
fn safe_relative(value: &str) -> Result<PathBuf, String> {
    if value.contains('\0') {
        return Err("path contains NUL".to_owned());
    }
    let path = Path::new(value);
    if path.is_absolute() {
        return Err("path must be relative".to_owned());
    }
    let mut clean = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::Normal(part) => clean.push(part),
            std::path::Component::CurDir => {}
            _ => return Err("path traversal is not allowed".to_owned()),
        }
    }
    if clean.as_os_str().is_empty() {
        return Err("path is empty".to_owned());
    }
    Ok(clean)
}
fn tail(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let chars = text.chars().collect::<Vec<_>>();
    chars[chars.len().saturating_sub(1000)..].iter().collect()
}

const BLENDER_SCRIPT: &str = r#"import bpy, sys, os
source, target, source_kind, target_kind = sys.argv[-4:]
bpy.ops.wm.read_factory_settings(use_empty=True)
if source_kind == 'stl': bpy.ops.wm.stl_import(filepath=source)
elif source_kind == 'obj': bpy.ops.wm.obj_import(filepath=source)
else: bpy.ops.import_scene.gltf(filepath=source)
if target_kind == 'stl': bpy.ops.wm.stl_export(filepath=target, export_selected_objects=False)
elif target_kind == 'obj': bpy.ops.wm.obj_export(filepath=target, export_selected_objects=False)
else: bpy.ops.export_scene.gltf(filepath=target, export_format='GLTF_SEPARATE' if target_kind == 'gltf' else 'GLB')
"#;

const FREECAD_SCRIPT: &str = r#"import FreeCAD, Part, sys
source, target = sys.argv[-2:]
doc = FreeCAD.openDocument(source)
parts = [obj for obj in doc.Objects if hasattr(obj, 'Shape') and not obj.Shape.isNull()]
if not parts: raise RuntimeError('FCStd contains no solid objects')
Part.export(parts, target)
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;
    #[test]
    fn model_paths_are_confined_to_artifacts() {
        let directory = tempdir().unwrap();
        let service = ExternalEngineService::open(directory.path()).unwrap();
        assert!(service.resolve_output("../outside.glb").is_err());
        assert!(service.resolve_existing("../secret.stl").is_err());
    }

    #[test]
    fn unknown_formats_are_rejected_before_starting_an_engine() {
        let directory = tempdir().unwrap();
        let service = ExternalEngineService::open(directory.path()).unwrap();
        let source = directory.path().join("a.stl");
        let destination = directory.path().join("b.glb");
        let error = service
            .convert_blender(&source, &destination, "stl", "exe")
            .unwrap_err();
        assert!(error.contains("supports stl"));
    }

    #[test]
    fn unavailable_sandbox_does_not_abort_external_engine_startup() {
        let directory = tempdir().unwrap();
        fs::write(directory.path().join("sandbox-tmp"), b"not a directory").unwrap();
        ExternalEngineService::open(directory.path()).expect("external engine service still opens");
    }
}
