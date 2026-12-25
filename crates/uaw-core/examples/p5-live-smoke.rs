//! Живая приёмка P4–P5: базовый профиль, ComfyUI, модель изображений и файл
//! результата. Требует сеть при первой установке и совместимую видеокарту.

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::{Duration, Instant};
use uaw_core::comfy::ComfyService;
use uaw_core::engine_supervisor::{EngineLifecycle, EngineSupervisor};
use uaw_core::hardware::detect_hardware;
use uaw_core::hardware_profile::HardwareProfile;
use uaw_core::image_models::{download_model, prepare_generation, ImageGenerationRequest};
use uaw_core::setup_center::run_setup_plan;

fn main() {
    if let Err(error) = run() {
        eprintln!("p5-live-smoke: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let mut root = None;
    let mut prompt =
        "A calm wooden desk beside a window, soft morning light, detailed photograph".to_owned();
    let mut args = std::env::args().skip(1);
    while let Some(argument) = args.next() {
        match argument.as_str() {
            "--root" => root = args.next().map(PathBuf::from),
            "--prompt" => {
                prompt = args
                    .next()
                    .ok_or_else(|| "--prompt requires a value".to_owned())?;
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    let root = root.ok_or_else(|| "--root is required".to_owned())?;
    std::fs::create_dir_all(&root).map_err(|error| error.to_string())?;
    let hardware = detect_hardware();
    eprintln!(
        "hardware: RAM {:?}, GPUs {}",
        hardware.ram_bytes,
        hardware.gpus.len()
    );
    let plan = run_setup_plan(
        &root,
        &hardware,
        HardwareProfile::Balanced,
        "p5-live-smoke",
        |progress| {
            eprintln!(
                "{} {}: {}",
                progress.item_id, progress.phase, progress.message
            );
        },
    )?;
    eprintln!("setup plan ready: {}", plan.all_ready);

    let comfy = Arc::new(ComfyService::from_environment_with_storage(&root)?);
    let supervisor = Arc::new(EngineSupervisor::open(&root, Arc::clone(&comfy))?);
    supervisor.start_comfyui()?;
    let started = Instant::now();
    loop {
        let status = supervisor.refresh_comfy_status();
        match status.lifecycle {
            EngineLifecycle::Running => break,
            EngineLifecycle::Error => return Err(status.detail),
            _ if started.elapsed() >= Duration::from_secs(180) => {
                return Err("ComfyUI did not become ready in 180 seconds".to_owned())
            }
            _ => std::thread::sleep(Duration::from_millis(700)),
        }
    }
    eprintln!(
        "ComfyUI is ready at {:?}",
        supervisor.refresh_comfy_status().endpoint
    );

    let cancel = AtomicBool::new(false);
    let model = download_model(&root, "sd15-fp16", &cancel, |progress| {
        eprintln!(
            "model {} {}%: {}",
            progress.model_id,
            progress
                .downloaded_bytes
                .saturating_mul(100)
                .checked_div(progress.total_bytes)
                .unwrap_or_default(),
            progress.message
        );
    })?;
    eprintln!("model ready: {}", model.path);

    let request = ImageGenerationRequest {
        model_id: "sd15-fp16".to_owned(),
        prompt,
        negative_prompt: "blurry, low quality, watermark, text".to_owned(),
        width: 512,
        height: 512,
        steps: 20,
        cfg_scale: 7.0,
        seed: 42,
    };
    let (label, workflow) = prepare_generation(&root, Some(&hardware), &request)?;
    let job = comfy.enqueue_job(Some(&label), workflow)?;
    eprintln!("queued job {}", job.id);
    let deadline = Instant::now() + Duration::from_secs(900);
    loop {
        comfy.process_queue_once()?;
        let current = comfy.get_job(job.id)?;
        match current.status.as_str() {
            "completed" => {
                let outputs = current
                    .outputs
                    .as_ref()
                    .and_then(|value| value.get("files"))
                    .and_then(|value| value.as_array())
                    .ok_or_else(|| "completed job has no output files".to_owned())?;
                if outputs.is_empty() {
                    return Err("completed job has no image files".to_owned());
                }
                let relative = outputs[0]
                    .get("relative_path")
                    .and_then(|value| value.as_str())
                    .ok_or_else(|| "output has no relative path".to_owned())?;
                let path = root.join(relative);
                let metadata = std::fs::metadata(&path)
                    .map_err(|error| format!("image output is missing: {error}"))?;
                if metadata.len() < 100 {
                    return Err("generated image is unexpectedly small".to_owned());
                }
                println!(
                    "{}",
                    serde_json::json!({
                        "job_id": current.id,
                        "status": current.status,
                        "image": path.to_string_lossy(),
                        "bytes": metadata.len()
                    })
                );
                break;
            }
            "failed" | "cancelled" => {
                let status = supervisor.refresh_comfy_status();
                if !status.log_tail.is_empty() {
                    eprintln!("ComfyUI log:\n{}", status.log_tail.join("\n"));
                }
                return Err(current
                    .error
                    .unwrap_or_else(|| "image generation did not complete".to_owned()));
            }
            _ if Instant::now() >= deadline => {
                return Err("image generation timed out after 15 minutes".to_owned())
            }
            _ => std::thread::sleep(Duration::from_millis(800)),
        }
    }
    let _ = supervisor.stop_comfyui();
    supervisor.shutdown();
    Ok(())
}
