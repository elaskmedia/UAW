use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};
use uaw_core::comfy::ComfyService;
use uaw_core::components::{component_states, install_component};
use uaw_core::engine_supervisor::{EngineLifecycle, EngineSupervisor};
use uaw_core::hardware::detect_hardware;
use uaw_core::media::FfmpegService;
use uaw_core::video::{
    download_model, find_model, model_integrity, VideoCreateInput, VideoService, VIDEO_MODEL_ID,
    VIDEO_WORKFLOW_NAME,
};

fn main() {
    if let Err(error) = run() {
        eprintln!("SMOKE_FAILED: {error}");
        std::process::exit(1);
    }
}

fn default_root() -> Result<PathBuf, String> {
    if let Some(value) = std::env::var_os("UAW_DATA_ROOT") {
        return Ok(PathBuf::from(value));
    }
    let local = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .ok_or_else(|| "Set UAW_DATA_ROOT or LOCALAPPDATA".to_owned())?;
    Ok(local.join("UAW"))
}

fn wait_comfy(supervisor: &Arc<EngineSupervisor>) -> Result<(), String> {
    let started = Instant::now();
    loop {
        let status = supervisor.refresh_comfy_status();
        println!("ENGINE {:?} · {}", status.lifecycle, status.detail);
        if status.lifecycle == EngineLifecycle::Running {
            return Ok(());
        }
        if status.lifecycle == EngineLifecycle::Error
            || (status.lifecycle == EngineLifecycle::Stopped
                && started.elapsed() > Duration::from_secs(5))
        {
            for line in status.log_tail {
                eprintln!("ENGINE_LOG {line}");
            }
            return Err(format!("ComfyUI did not start: {}", status.detail));
        }
        if started.elapsed() > Duration::from_secs(360) {
            return Err("timed out waiting for ComfyUI startup".to_owned());
        }
        thread::sleep(Duration::from_secs(2));
    }
}

fn contains_text(value: &serde_json::Value, needle: &str) -> bool {
    match value {
        serde_json::Value::String(text) => text == needle,
        serde_json::Value::Array(items) => items.iter().any(|item| contains_text(item, needle)),
        serde_json::Value::Object(items) => items.values().any(|item| contains_text(item, needle)),
        _ => false,
    }
}

fn run() -> Result<(), String> {
    let root = default_root()?;
    std::fs::create_dir_all(&root).map_err(|error| error.to_string())?;
    println!("ROOT {}", root.display());

    let comfy_state = component_states(&root)
        .into_iter()
        .find(|state| state.id == "comfyui")
        .ok_or_else(|| "built-in catalog has no comfyui component".to_owned())?;
    if !comfy_state.installed {
        println!("INSTALL_COMFYUI");
        let mut last = None::<(String, u64)>;
        install_component(&root, "comfyui", Some("nvidia"), |progress| {
            let percent = progress
                .total
                .filter(|total| *total > 0)
                .map(|total| progress.downloaded.saturating_mul(100) / total)
                .unwrap_or(0);
            if last.as_ref().is_none_or(|(phase, value)| {
                phase != &progress.phase || percent >= value.saturating_add(5)
            }) {
                println!(
                    "COMFY_INSTALL {} {}% {}",
                    progress.phase, percent, progress.message
                );
                last = Some((progress.phase, percent));
            }
        })?;
    }

    let ffmpeg = Arc::new(FfmpegService::open(&root)?);
    let ffmpeg_capability = ffmpeg.capability();
    if !ffmpeg_capability.available {
        return Err(
            "FFmpeg is required for the P8 smoke; install the ffmpeg component first".to_owned(),
        );
    }
    println!(
        "FFMPEG {}",
        ffmpeg_capability.version.clone().unwrap_or_default()
    );

    let model = find_model(VIDEO_MODEL_ID)?;
    if model_integrity(&root, model) != "ok" {
        println!(
            "DOWNLOAD_VIDEO_MODEL bytes={}",
            model.files.iter().map(|file| file.size_bytes).sum::<u64>()
        );
        let cancel = AtomicBool::new(false);
        let mut last_phase = String::new();
        let mut last_percent = 0u64;
        download_model(&root, VIDEO_MODEL_ID, &cancel, |progress| {
            let percent = progress
                .downloaded_bytes
                .saturating_mul(100)
                .checked_div(progress.total_bytes)
                .unwrap_or(0);
            if progress.phase != last_phase
                || percent >= last_percent.saturating_add(2)
                || progress.phase == "done"
            {
                println!("MODEL {} {}% {}", progress.phase, percent, progress.message);
                last_phase = progress.phase.clone();
                last_percent = percent;
            }
        })?;
    }
    if model_integrity(&root, model) != "ok" {
        return Err("video model is not verified after download".to_owned());
    }

    let hardware = detect_hardware();
    println!(
        "HARDWARE ram_bytes={:?} vram_bytes={:?}",
        hardware.ram_bytes,
        hardware
            .gpus
            .iter()
            .filter_map(|gpu| gpu.adapter_ram_bytes)
            .max()
    );

    let comfy = Arc::new(ComfyService::with_storage(None, &root)?);
    let supervisor = Arc::new(EngineSupervisor::open(&root, Arc::clone(&comfy))?);
    supervisor.start_comfyui()?;
    wait_comfy(&supervisor)?;
    let stats = comfy.system_stats()?;
    println!(
        "COMFY_STATS {}",
        serde_json::to_string(&stats).unwrap_or_default()
    );

    let service = VideoService::open(&root, Arc::clone(&comfy), Arc::clone(&ffmpeg))?;
    let first = VideoCreateInput {
        kind: "text_to_video".to_owned(),
        prompt: "A red paper boat drifts slowly across a rain puddle while the camera gently moves closer, soft overcast light, realistic motion.".to_owned(),
        negative_prompt: String::new(),
        width: 512,
        height: 512,
        fps: 24,
        frames: 25,
        steps: 12,
        cfg_scale: 5.0,
        seed: 42,
            source_image: None,
            model_id: None,
    };
    let job = service.enqueue_job(first.clone())?;
    println!("ENQUEUED #{}", job.id);
    let started = Instant::now();
    let mut last_status = String::new();
    let completed = loop {
        comfy.process_queue_once()?;
        let current = service.get_job(job.id)?;
        if current.status != last_status {
            println!(
                "JOB #{} {} error={:?}",
                current.id, current.status, current.error
            );
            last_status = current.status.clone();
        }
        if matches!(
            current.status.as_str(),
            "completed" | "failed" | "cancelled"
        ) {
            break current;
        }
        if started.elapsed() > Duration::from_secs(35 * 60) {
            let _ = service.cancel_job(job.id);
            return Err("timed out waiting for real Wan2.2 generation".to_owned());
        }
        thread::sleep(Duration::from_secs(1));
    };
    if completed.status != "completed" {
        for line in supervisor.refresh_comfy_status().log_tail {
            eprintln!("ENGINE_LOG {line}");
        }
        return Err(format!(
            "video generation ended with {}: {:?}",
            completed.status, completed.error
        ));
    }
    let source = completed
        .outputs
        .as_ref()
        .and_then(|outputs| outputs.get("files"))
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .find_map(|file| {
            file.get("content_type")
                .and_then(serde_json::Value::as_str)
                .filter(|kind| kind.starts_with("video/"))
                .and_then(|_| {
                    file.get("relative_path")
                        .and_then(serde_json::Value::as_str)
                })
                .map(str::to_owned)
        })
        .ok_or_else(|| "completed video job has no collected video file".to_owned())?;
    println!("SOURCE {source}");
    if completed
        .provenance
        .as_ref()
        .and_then(|value| value.get("workflow_name"))
        .and_then(serde_json::Value::as_str)
        != Some(VIDEO_WORKFLOW_NAME)
    {
        return Err("provenance does not contain the pinned workflow name".to_owned());
    }
    if completed
        .provenance
        .as_ref()
        .and_then(|value| value.pointer("/models"))
        .and_then(serde_json::Value::as_array)
        .map(Vec::len)
        != Some(3)
    {
        return Err("provenance does not contain all three verified model files".to_owned());
    }

    let exported = service.export_job(job.id)?;
    let export = exported
        .outputs
        .as_ref()
        .and_then(|outputs| outputs.pointer("/exports/0"))
        .ok_or_else(|| "export metadata is missing".to_owned())?;
    let stream = export
        .pointer("/probe/streams/0")
        .ok_or_else(|| "FFprobe stream metadata is missing".to_owned())?;
    let width = stream
        .get("width")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let height = stream
        .get("height")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let codec = stream
        .get("codec_name")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    let frames = stream
        .get("nb_frames")
        .and_then(serde_json::Value::as_str)
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(0);
    let duration = export
        .pointer("/probe/format/duration")
        .and_then(serde_json::Value::as_str)
        .and_then(|value| value.parse::<f64>().ok())
        .unwrap_or(0.0);
    let export_path_text = export
        .get("relative_path")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    println!("EXPORT path={export_path_text} codec={codec} size={width}x{height} frames={frames} duration={duration:.3} decode_verified={}", export.get("decode_verified").and_then(serde_json::Value::as_bool).unwrap_or(false));
    if !export
        .get("decode_verified")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
        || codec != "h264"
        || width != 512
        || height != 512
        || frames != 25
        || !duration.is_finite()
        || duration <= 0.0
    {
        return Err(
            "FFprobe/decode result does not match the requested 512x512, 25-frame H.264 video"
                .to_owned(),
        );
    }

    // Retry must carry the same request and workflow provenance. Cancel it
    // while still queued so this assertion does not run a second full job.
    let retried = service.retry_job(job.id)?;
    let parameters_match = retried
        .parameters
        .as_ref()
        .and_then(|value| value.get("seed"))
        .and_then(serde_json::Value::as_u64)
        == Some(42);
    let workflow_match = retried
        .provenance
        .as_ref()
        .and_then(|value| value.get("workflow_sha256"))
        == completed
            .provenance
            .as_ref()
            .and_then(|value| value.get("workflow_sha256"));
    let cancelled_retry = service.cancel_job(retried.id)?;
    println!(
        "RETRY #{} status={} seed_match={parameters_match} workflow_match={workflow_match}",
        retried.id, cancelled_retry.status
    );
    if !parameters_match || !workflow_match || cancelled_retry.status != "cancelled" {
        return Err("retry did not preserve request and workflow provenance".to_owned());
    }

    // A second job exercises real ComfyUI interrupt and confirms its queue
    // returns to idle without publishing an artifact.
    let second = service.enqueue_job(VideoCreateInput {
        kind: "text_to_video".to_owned(),
        prompt:
            "Slow clouds crossing a bright blue sky above green hills, gentle continuous motion."
                .to_owned(),
        frames: 41,
        steps: 30,
        seed: 43,
        ..first
    })?;
    println!("ENQUEUED_CANCEL #{}", second.id);
    let started = Instant::now();
    let prompt_id = loop {
        comfy.process_queue_once()?;
        let current = service.get_job(second.id)?;
        if let Some(prompt_id) = current.prompt_id.clone() {
            let snapshot = comfy.queue()?;
            if snapshot
                .pointer("/queue_running")
                .is_some_and(|value| contains_text(value, &prompt_id))
            {
                println!("RUNNING #{}", second.id);
                break prompt_id;
            }
        }
        if matches!(
            current.status.as_str(),
            "failed" | "cancelled" | "completed"
        ) {
            return Err(format!(
                "cancel smoke job ended before it was running: {}",
                current.status
            ));
        }
        if started.elapsed() > Duration::from_secs(10 * 60) {
            return Err(
                "timed out waiting for the cancel smoke job to enter queue_running".to_owned(),
            );
        }
        thread::sleep(Duration::from_millis(500));
    };
    let cancelled = service.cancel_job(second.id)?;
    if cancelled.status != "cancelled" {
        return Err(format!("active cancel returned {}", cancelled.status));
    }
    let started = Instant::now();
    loop {
        let snapshot = comfy.queue()?;
        let running_contains = snapshot
            .pointer("/queue_running")
            .is_some_and(|value| contains_text(value, &prompt_id));
        let pending_contains = snapshot
            .pointer("/queue_pending")
            .is_some_and(|value| contains_text(value, &prompt_id));
        if !running_contains && !pending_contains {
            break;
        }
        if started.elapsed() > Duration::from_secs(90) {
            return Err("ComfyUI did not release the cancelled prompt".to_owned());
        }
        thread::sleep(Duration::from_secs(1));
    }
    let idle = comfy.queue()?;
    let running_count = idle
        .pointer("/queue_running")
        .and_then(serde_json::Value::as_array)
        .map(Vec::len)
        .unwrap_or(0);
    println!(
        "CANCELLED #{} status={} queue_running={running_count}",
        second.id, cancelled.status
    );
    if running_count != 0 {
        return Err("ComfyUI is still busy after interrupt".to_owned());
    }

    // Stop the real engine, then reopen the durable queue from a fresh service.
    supervisor.stop_comfyui()?;
    drop(service);
    drop(comfy);
    drop(supervisor);
    let reopened_comfy = Arc::new(ComfyService::with_storage(None, &root)?);
    let reopened = VideoService::open(&root, reopened_comfy, ffmpeg)?;
    let persisted = reopened.get_job(job.id)?;
    if persisted.status != "completed" {
        return Err("completed job did not survive service restart".to_owned());
    }
    let export_path = persisted
        .outputs
        .as_ref()
        .and_then(|outputs| outputs.pointer("/exports/0/relative_path"))
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| "export path missing after restart".to_owned())?;
    if !root.join(export_path).is_file() || !root.join(&source).is_file() {
        return Err("video artifacts are missing after service restart".to_owned());
    }
    assert!(Path::new(&root).exists());
    println!(
        "SMOKE_OK job={} retry={} cancel={} export={export_path}",
        job.id, retried.id, second.id
    );
    Ok(())
}
