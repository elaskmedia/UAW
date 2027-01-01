use crate::hardware::{find_in_path, find_managed_engine};
use crate::process::{
    prepare_sandbox_directory, run_bounded, sandboxed_environment, ProcessOutput, ProcessSpec,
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
        // Preparation is retried before each FFmpeg launch, so a denied label
        // does not prevent UAW from opening its other services.
        let _ = prepare_sandbox_directory(&media_dir);
        let sandbox_temp = root.canonical().join("sandbox-tmp");
        let _ = prepare_sandbox_directory(&sandbox_temp);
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

    /// Exports an audio artifact to MP3, OGG, FLAC or WAV and makes sure the
    /// result is really decodable. The destination is written inside the
    /// UAW media root chosen by Rust Core.
    pub fn export_audio(
        &self,
        source: &str,
        destination: &str,
        format: &str,
        title: Option<&str>,
    ) -> Result<Value, String> {
        let executable = self.require()?;
        let source_path = self.resolve_existing(source)?;
        let destination_path = self.resolve_output(destination)?;
        if let Some(parent) = destination_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| format!("create audio export directory: {error}"))?;
        }
        let codec: Vec<&str> = match format {
            "mp3" => vec!["-c:a", "libmp3lame", "-b:a", "192k"],
            "ogg" => vec!["-c:a", "libvorbis", "-q:a", "5"],
            "flac" => vec!["-c:a", "flac"],
            "wav" => vec!["-c:a", "pcm_s16le"],
            _ => return Err("audio export format must be mp3, ogg, flac or wav".to_owned()),
        };
        let mut args = vec![
            "-hide_banner".to_owned(),
            "-y".to_owned(),
            "-i".to_owned(),
            source_path.to_string_lossy().into_owned(),
            "-vn".to_owned(),
            "-map_metadata".to_owned(),
            "-1".to_owned(),
        ];
        if let Some(title) = title.map(str::trim).filter(|value| !value.is_empty()) {
            let safe_title: String = title
                .chars()
                .filter(|ch| *ch != '\0' && *ch != '\r' && *ch != '\n')
                .take(160)
                .collect();
            args.push("-metadata".to_owned());
            args.push(format!("title={safe_title}"));
            args.push("-metadata".to_owned());
            args.push("artist=UAW".to_owned());
        }
        args.extend(codec.into_iter().map(str::to_owned));
        args.push(destination_path.to_string_lossy().into_owned());
        let output = self.run_engine(executable, args, TRANSCODE_TIMEOUT)?;
        if output.timed_out || !output.status.is_some_and(|status| status.success()) {
            let _ = fs::remove_file(&destination_path);
            return Err(format!(
                "FFmpeg audio export failed: {}",
                tail_lossy(&output.stderr, 800)
            ));
        }
        // A container extension is not proof of a working export. Decode the
        // whole file with FFmpeg and publish the artifact only after success.
        let verify_args = vec![
            "-hide_banner".to_owned(),
            "-v".to_owned(),
            "error".to_owned(),
            "-xerror".to_owned(),
            "-i".to_owned(),
            destination_path.to_string_lossy().into_owned(),
            "-f".to_owned(),
            "null".to_owned(),
            "-".to_owned(),
        ];
        let verified = self.run_engine(executable, verify_args, TRANSCODE_TIMEOUT)?;
        let verified_ok = !verified.timed_out
            && verified.status.is_some_and(|status| status.success())
            && verified.stderr.is_empty();
        if !verified_ok {
            let _ = fs::remove_file(&destination_path);
            return Err(format!(
                "FFmpeg could not decode the exported audio: {}",
                tail_lossy(&verified.stderr, 800)
            ));
        }
        let bytes = fs::metadata(&destination_path)
            .map_err(|error| error.to_string())?
            .len();
        if bytes == 0 {
            let _ = fs::remove_file(&destination_path);
            return Err("FFmpeg produced an empty audio file".to_owned());
        }
        Ok(json!({
            "format": format,
            "source": source,
            "destination": destination,
            "bytes": bytes,
            "decode_verified": true,
        }))
    }

    /// Encodes a loopback-generated video to a broadly compatible MP4,
    /// decodes every frame back with FFmpeg and extracts stream facts with
    /// FFprobe. A file is reported as an export only after both checks pass.
    pub fn export_mp4(
        &self,
        source: &str,
        destination: &str,
        title: Option<&str>,
    ) -> Result<Value, String> {
        let executable = self.require()?;
        let source_path = self.resolve_existing(source)?;
        let destination_path = self.resolve_output(destination)?;
        if destination_path
            .extension()
            .and_then(|value| value.to_str())
            .is_none_or(|extension| !extension.eq_ignore_ascii_case("mp4"))
        {
            return Err("video export destination must end with .mp4".to_owned());
        }
        if let Some(parent) = destination_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| format!("create video export directory: {error}"))?;
        }
        let mut args = vec![
            "-hide_banner".to_owned(),
            "-y".to_owned(),
            "-i".to_owned(),
            source_path.to_string_lossy().into_owned(),
            "-map".to_owned(),
            "0:v:0".to_owned(),
            "-an".to_owned(),
            "-map_metadata".to_owned(),
            "-1".to_owned(),
            "-c:v".to_owned(),
            "libx264".to_owned(),
            "-preset".to_owned(),
            "medium".to_owned(),
            "-crf".to_owned(),
            "18".to_owned(),
            "-pix_fmt".to_owned(),
            "yuv420p".to_owned(),
            "-movflags".to_owned(),
            "+faststart".to_owned(),
        ];
        if let Some(title) = title.map(str::trim).filter(|value| !value.is_empty()) {
            let safe_title: String = title
                .chars()
                .filter(|ch| *ch != '\0' && *ch != '\r' && *ch != '\n')
                .take(160)
                .collect();
            args.push("-metadata".to_owned());
            args.push(format!("title={safe_title}"));
            args.push("-metadata".to_owned());
            args.push("artist=UAW".to_owned());
        }
        args.push(destination_path.to_string_lossy().into_owned());
        let output = self.run_engine(executable, args, TRANSCODE_TIMEOUT)?;
        if output.timed_out || !output.status.is_some_and(|status| status.success()) {
            let _ = fs::remove_file(&destination_path);
            return Err(format!(
                "FFmpeg MP4 export failed: {}",
                tail_lossy(&output.stderr, 800)
            ));
        }
        let verify_args = vec![
            "-hide_banner".to_owned(),
            "-v".to_owned(),
            "error".to_owned(),
            "-xerror".to_owned(),
            "-i".to_owned(),
            destination_path.to_string_lossy().into_owned(),
            "-f".to_owned(),
            "null".to_owned(),
            "-".to_owned(),
        ];
        let verified = self.run_engine(executable, verify_args, TRANSCODE_TIMEOUT)?;
        let verified_ok = !verified.timed_out
            && verified.status.is_some_and(|status| status.success())
            && verified.stderr.is_empty();
        if !verified_ok {
            let _ = fs::remove_file(&destination_path);
            return Err(format!(
                "FFmpeg could not decode the exported video: {}",
                tail_lossy(&verified.stderr, 800)
            ));
        }
        let probe = match self.probe_video_path(&destination_path) {
            Ok(value) => value,
            Err(error) => {
                let _ = fs::remove_file(&destination_path);
                return Err(error);
            }
        };
        let bytes = fs::metadata(&destination_path)
            .map_err(|error| error.to_string())?
            .len();
        if bytes == 0 {
            let _ = fs::remove_file(&destination_path);
            return Err("FFmpeg produced an empty video file".to_owned());
        }
        Ok(json!({
            "format": "mp4",
            "source": source,
            "destination": destination,
            "bytes": bytes,
            "decode_verified": true,
            "probe": probe,
        }))
    }

    /// Probes a video artifact through FFprobe from the same trusted FFmpeg
    /// distribution. Only relative paths below the UAW media root are accepted.
    pub fn probe_video(&self, source: &str) -> Result<Value, String> {
        let path = self.resolve_existing(source)?;
        self.probe_video_path(&path)
    }

    fn probe_video_path(&self, path: &Path) -> Result<Value, String> {
        let executable = self.require()?;
        let name = if executable
            .extension()
            .and_then(|value| value.to_str())
            .is_some_and(|value| value.eq_ignore_ascii_case("exe"))
        {
            "ffprobe.exe"
        } else {
            "ffprobe"
        };
        let ffprobe = executable.with_file_name(name);
        if !ffprobe.is_file() {
            return Err(format!(
                "FFprobe не найден рядом с FFmpeg: {}",
                ffprobe.to_string_lossy()
            ));
        }
        let args = vec![
            "-v".to_owned(),
            "error".to_owned(),
            "-select_streams".to_owned(),
            "v:0".to_owned(),
            "-show_entries".to_owned(),
            "stream=codec_name,width,height,pix_fmt,r_frame_rate,nb_frames:format=duration,format_name".to_owned(),
            "-of".to_owned(),
            "json".to_owned(),
            path.to_string_lossy().into_owned(),
        ];
        let output = self.run_engine(&ffprobe, args, CAPABILITY_TIMEOUT)?;
        if output.timed_out || !output.status.is_some_and(|status| status.success()) {
            return Err(format!(
                "FFprobe failed: {}",
                tail_lossy(&output.stderr, 500)
            ));
        }
        let value: Value = serde_json::from_slice(&output.stdout)
            .map_err(|error| format!("invalid FFprobe JSON: {error}"))?;
        let stream = value
            .pointer("/streams/0")
            .ok_or_else(|| "FFprobe found no video stream".to_owned())?;
        let width = stream.get("width").and_then(Value::as_u64).unwrap_or(0);
        let height = stream.get("height").and_then(Value::as_u64).unwrap_or(0);
        let duration = value
            .pointer("/format/duration")
            .and_then(Value::as_str)
            .and_then(|value| value.parse::<f64>().ok())
            .unwrap_or(0.0);
        if width == 0 || height == 0 || !duration.is_finite() || duration <= 0.0 {
            return Err("FFprobe returned incomplete video stream information".to_owned());
        }
        Ok(value)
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
        prepare_sandbox_directory(&self.root.canonical().join("media"))?;
        prepare_sandbox_directory(&self.sandbox_temp)?;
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

fn tail_lossy(bytes: &[u8], limit: usize) -> String {
    let text = String::from_utf8_lossy(bytes);
    let chars: Vec<char> = text.chars().collect();
    let start = chars.len().saturating_sub(limit);
    chars[start..].iter().collect()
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

    #[test]
    fn unavailable_sandbox_does_not_abort_media_service_startup() {
        let directory = tempdir().unwrap();
        fs::write(directory.path().join("sandbox-tmp"), b"not a directory").unwrap();
        FfmpegService::open(directory.path()).expect("media service still opens");
    }
}
