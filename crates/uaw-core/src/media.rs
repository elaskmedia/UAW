use crate::hardware::{find_in_path, find_managed_engine};
use crate::process::{
    mark_low_integrity_dir, run_bounded, sandboxed_environment, ProcessOutput, ProcessSpec,
    SandboxPolicy,
};
use crate::security::StorageRoot;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

const CAPABILITY_TIMEOUT: Duration = Duration::from_secs(10);
const TRANSCODE_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const OUTPUT_LIMIT: usize = 256 * 1024;

#[derive(Debug, Clone, Serialize)]
pub struct MediaCapability {
    pub available: bool,
    pub executable: Option<String>,
    pub version: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct MediaConvertInput {
    pub source: String,
    pub destination: String,
    pub start_seconds: Option<f64>,
    pub duration_seconds: Option<f64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct FrameExtractInput {
    pub source: String,
    pub destination_directory: String,
    pub frames_per_second: Option<f64>,
}

pub struct FfmpegService {
    root: StorageRoot,
    executable: Option<PathBuf>,
    sandbox_temp: PathBuf,
}

impl FfmpegService {
    pub fn open(storage_root: &Path) -> Result<Self, String> {
        let root = StorageRoot::create(storage_root).map_err(|error| error.to_string())?;
        root.create_dir_all(Path::new("media"))
            .map_err(|error| format!("create media root: {error}"))?;
        let media_dir = root.canonical().join("media");
        mark_low_integrity_dir(&media_dir)
            .map_err(|error| format!("prepare sandboxed media directory: {error}"))?;
        let sandbox_temp = root.canonical().join("sandbox-tmp");
        fs::create_dir_all(&sandbox_temp)
            .map_err(|error| format!("create sandbox temp directory: {error}"))?;
        mark_low_integrity_dir(&sandbox_temp)
            .map_err(|error| format!("prepare sandbox temp directory: {error}"))?;
        let executable = find_managed_engine(storage_root, "ffmpeg", &["ffmpeg.exe", "ffmpeg"])
            .or_else(|| find_in_path(&["ffmpeg.exe", "ffmpeg"]));
        Ok(Self {
            root,
            executable,
            sandbox_temp,
        })
    }

    pub fn capability(&self) -> MediaCapability {
        let version = self
            .executable
            .as_ref()
            .and_then(|path| {
                self.run_engine(path, vec!["-version".to_owned()], CAPABILITY_TIMEOUT)
                    .ok()
            })
            .filter(|output| {
                !output.timed_out && output.status.is_some_and(|status| status.success())
            })
            .map(|output| {
                String::from_utf8_lossy(&output.stdout)
                    .lines()
                    .next()
                    .unwrap_or("")
                    .to_owned()
            });
        MediaCapability {
            available: self.executable.is_some(),
            executable: self
                .executable
                .as_ref()
                .map(|path| path.to_string_lossy().to_string()),
            version,
        }
    }

    pub fn transcode(&self, input: MediaConvertInput) -> Result<Value, String> {
        let executable = self.require()?;
        let source = self.resolve_existing(&input.source)?;
        let destination = self.resolve_output(&input.destination)?;
        if let Some(start) = input.start_seconds {
            if !start.is_finite() || start < 0.0 {
                return Err("start_seconds must be finite and non-negative".to_owned());
            }
        }
        if let Some(duration) = input.duration_seconds {
            if !duration.is_finite() || duration <= 0.0 {
                return Err("duration_seconds must be finite and positive".to_owned());
            }
        }
        let mut args = vec!["-hide_banner".to_owned(), "-y".to_owned()];
        if let Some(start) = input.start_seconds {
            args.push("-ss".to_owned());
            args.push(format!("{start}"));
        }
        args.push("-i".to_owned());
        args.push(source.to_string_lossy().into_owned());
        if let Some(duration) = input.duration_seconds {
            args.push("-t".to_owned());
            args.push(format!("{duration}"));
        }
        args.push(destination.to_string_lossy().into_owned());
        let output = self.run_engine(executable, args, TRANSCODE_TIMEOUT)?;
        if output.timed_out {
            return Err("FFmpeg transcode timed out after 30 minutes".to_owned());
        }
        if !output.status.is_some_and(|status| status.success()) {
            return Err(format!(
                "FFmpeg failed: {}",
                String::from_utf8_lossy(&output.stderr)
                    .chars()
                    .rev()
                    .take(1200)
                    .collect::<String>()
                    .chars()
                    .rev()
                    .collect::<String>()
            ));
        }
        Ok(
            json!({"source":input.source,"destination":input.destination,"bytes":fs::metadata(&destination).map_err(|error| error.to_string())?.len()}),
        )
    }

    pub fn extract_frames(&self, input: FrameExtractInput) -> Result<Value, String> {
        let executable = self.require()?;
        let source = self.resolve_existing(&input.source)?;
        let directory = self.resolve_output(&input.destination_directory)?;
        let fps = input.frames_per_second.unwrap_or(1.0);
        if !fps.is_finite() || !(0.01..=24.0).contains(&fps) {
            return Err("frames_per_second must be between 0.01 and 24".to_owned());
        }
        let pattern = directory.join("frame_%05d.png");
        let args = vec![
            "-hide_banner".to_owned(),
            "-y".to_owned(),
            "-i".to_owned(),
            source.to_string_lossy().into_owned(),
            "-vf".to_owned(),
            format!("fps={fps}"),
            pattern.to_string_lossy().into_owned(),
        ];
        let output = self.run_engine(executable, args, TRANSCODE_TIMEOUT)?;
        if output.timed_out {
            return Err("FFmpeg frame extraction timed out after 30 minutes".to_owned());
        }
        if !output.status.is_some_and(|status| status.success()) {
            return Err(format!(
                "FFmpeg frame extraction failed: {}",
                String::from_utf8_lossy(&output.stderr)
                    .chars()
                    .rev()
                    .take(1200)
                    .collect::<String>()
                    .chars()
                    .rev()
                    .collect::<String>()
            ));
        }
        let count = fs::read_dir(&directory)
            .map_err(|error| error.to_string())?
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().starts_with("frame_"))
            .count();
        Ok(json!({"frames":count,"directory":input.destination_directory}))
    }

    fn require(&self) -> Result<&Path, String> {
        self.executable.as_deref().ok_or_else(|| {
            "FFmpeg не найден в PATH. Установите FFmpeg и повторите операцию.".to_owned()
        })
    }
    fn resolve_existing(&self, value: &str) -> Result<PathBuf, String> {
        let relative = safe_relative(value)?;
        let path = self
            .root
            .resolve_for_read(&Path::new("media").join(relative))
            .map_err(|error| format!("unsafe media path: {error}"))?;
        if !path.is_file() {
            return Err("media source is not a file".to_owned());
        }
        Ok(path)
    }
    fn resolve_output(&self, value: &str) -> Result<PathBuf, String> {
        let relative = safe_relative(value)?;
        self.root
            .resolve_for_write(&Path::new("media").join(relative))
            .map_err(|error| format!("unsafe media path: {error}"))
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
        .map_err(|error| format!("cannot run FFmpeg: {error}"))
    }
}

fn safe_relative(value: &str) -> Result<PathBuf, String> {
    if value.contains('\0') {
        return Err("path contains NUL".to_owned());
    }
    let path = Path::new(value);
    if path.is_absolute() {
        return Err("media path must be relative".to_owned());
    }
    let mut clean = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::Normal(part) => clean.push(part),
            std::path::Component::CurDir => {}
            _ => return Err("media path traversal is not allowed".to_owned()),
        }
    }
    if clean.as_os_str().is_empty() {
        return Err("media path is empty".to_owned());
    }
    Ok(clean)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;
    #[test]
    fn media_rejects_traversal_before_touching_the_engine() {
        let directory = tempdir().unwrap();
        let service = FfmpegService::open(directory.path()).unwrap();
        assert!(service.resolve_existing("../secret.mp4").is_err());
        assert!(service.resolve_output("../../outside.mp4").is_err());
        if !service.capability().available {
            assert!(service
                .transcode(MediaConvertInput {
                    source: "missing.mp4".into(),
                    destination: "out.mp3".into(),
                    start_seconds: None,
                    duration_seconds: None
                })
                .unwrap_err()
                .contains("FFmpeg"));
        }
    }
}
