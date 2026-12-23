use crate::hardware::{find_in_path, find_managed_engine};
use crate::process::{
    mark_low_integrity_dir, run_bounded, sandboxed_environment, ProcessOutput, ProcessSpec,
    SandboxPolicy,
};
use crate::security::StorageRoot;
use serde::Deserialize;
use serde_json::{json, Value};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

const TRANSFORM_TIMEOUT: Duration = Duration::from_secs(15 * 60);
const OUTPUT_LIMIT: usize = 256 * 1024;

#[derive(Debug, Clone, Deserialize)]
pub struct ModelConvertInput {
    pub source: String,
    pub destination: String,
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
        mark_low_integrity_dir(&artifacts)
            .map_err(|error| format!("prepare sandboxed artifacts directory: {error}"))?;
        let sandbox_temp = root.canonical().join("sandbox-tmp");
        fs::create_dir_all(&sandbox_temp)
            .map_err(|error| format!("create sandbox temp directory: {error}"))?;
        mark_low_integrity_dir(&sandbox_temp)
            .map_err(|error| format!("prepare sandbox temp directory: {error}"))?;
        Ok(Self { root, sandbox_temp })
    }

    pub fn blender_convert(&self, input: ModelConvertInput) -> Result<Value, String> {
        let executable = find_managed_engine(self.root.canonical(), "blender", &["blender.exe", "blender"])
            .or_else(|| find_in_path(&["blender.exe", "blender"]))
            .ok_or_else(|| "Blender не найден: установите его в разделе «Оборудование и движки» или добавьте в PATH".to_owned())?;
        let source = self.resolve_existing(&input.source)?;
        let destination = self.resolve_output(&input.destination)?;
        let source_kind = extension(&source)?;
        let destination_kind = extension(&destination)?;
        if !matches!(source_kind.as_str(), "stl" | "obj" | "gltf" | "glb")
            || !matches!(destination_kind.as_str(), "stl" | "obj" | "gltf" | "glb")
        {
            return Err("Blender adapter supports stl, obj, gltf and glb".to_owned());
        }
        let (script, _script_guard) =
            self.write_runtime_script("runtime/blender_convert.py", BLENDER_SCRIPT)?;
        let args = vec![
            "--background".to_owned(),
            "--factory-startup".to_owned(),
            "--python".to_owned(),
            script.to_string_lossy().into_owned(),
            "--".to_owned(),
            source.to_string_lossy().into_owned(),
            destination.to_string_lossy().into_owned(),
            source_kind,
            destination_kind,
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
        Ok(
            json!({"engine":"blender","source":input.source,"destination":input.destination,"bytes":fs::metadata(&destination).map_err(|error| error.to_string())?.len()}),
        )
    }

    pub fn freecad_export_step(&self, input: ModelConvertInput) -> Result<Value, String> {
        let executable = find_managed_engine(self.root.canonical(), "freecad", &["FreeCADCmd.exe", "freecadcmd.exe", "freecadcmd"])
            .or_else(|| find_in_path(&["FreeCADCmd.exe", "freecadcmd.exe", "freecadcmd"]))
            .ok_or_else(|| "FreeCADCmd не найден: установите FreeCAD в разделе «Оборудование и движки» или добавьте в PATH".to_owned())?;
        let source = self.resolve_existing(&input.source)?;
        let destination = self.resolve_output(&input.destination)?;
        if extension(&source)? != "fcstd" || extension(&destination)? != "step" {
            return Err("FreeCAD adapter accepts FCStd to STEP".to_owned());
        }
        let (script, _script_guard) =
            self.write_runtime_script("runtime/freecad_export.py", FREECAD_SCRIPT)?;
        let args = vec![
            script.to_string_lossy().into_owned(),
            source.to_string_lossy().into_owned(),
            destination.to_string_lossy().into_owned(),
        ];
        let output = self.run_engine(&executable, args, TRANSFORM_TIMEOUT)?;
        if output.timed_out {
            return Err("FreeCAD export timed out after 15 minutes".to_owned());
        }
        if !output.status.is_some_and(|status| status.success()) {
            return Err(format!("FreeCAD export failed: {}", tail(&output.stderr)));
        }
        Ok(
            json!({"engine":"freecad","source":input.source,"destination":input.destination,"bytes":fs::metadata(&destination).map_err(|error| error.to_string())?.len()}),
        )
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
        run_bounded(
            &ProcessSpec {
                program: executable.to_path_buf(),
                args,
                cwd: self.root.canonical().to_path_buf(),
                env: sandboxed_environment(&self.sandbox_temp),
                sandbox: SandboxPolicy::Restricted,
            },
            timeout,
            OUTPUT_LIMIT,
        )
        .map_err(|error| format!("cannot run external engine: {error}"))
    }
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
}
