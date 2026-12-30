use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};
use uaw_core::engine_supervisor::EngineLifecycle;
use uaw_core::music::{MusicCreateInput, MusicService};
use uaw_core::music_engine::{MusicEngine, ACE_STEP_COMMIT};

fn main() {
    if let Err(error) = run() {
        eprintln!("SMOKE_FAILED: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let root = PathBuf::from(
        std::env::var("UAW_P7_SMOKE_ROOT").unwrap_or_else(|_| "target/p7-smoke-data".to_owned()),
    );
    let home = std::env::var("UAW_ACESTEP_HOME").map_err(|_| {
        "Set UAW_ACESTEP_HOME to the portable ACE-Step directory with python_embeded and checkpoints."
            .to_owned()
    })?;
    std::env::set_var("UAW_ACESTEP_HOME", &home);

    let engine = Arc::new(MusicEngine::open(&root)?);
    println!("ENGINE_INITIAL {:?}", engine.status().lifecycle);
    if engine.status().lifecycle != EngineLifecycle::Running {
        engine.start()?;
        let started = Instant::now();
        loop {
            let status = engine.status();
            println!("ENGINE {:?} · {}", status.lifecycle, status.detail);
            if status.lifecycle == EngineLifecycle::Running {
                break;
            }
            if status.lifecycle == EngineLifecycle::Error
                || status.lifecycle == EngineLifecycle::Stopped
            {
                for line in status.log_tail {
                    eprintln!("ENGINE_LOG {line}");
                }
                return Err(format!("ACE-Step did not start: {}", status.detail));
            }
            if started.elapsed() > Duration::from_secs(360) {
                return Err("timed out waiting for ACE-Step startup".to_owned());
            }
            thread::sleep(Duration::from_secs(3));
        }
    }

    let service = MusicService::open(&root, Arc::clone(&engine))?;
    let requested =
        std::env::var("UAW_P7_SMOKE_KIND").unwrap_or_else(|_| "instrumental".to_owned());
    let kinds: Vec<String> = if requested == "suite" {
        ["instrumental", "song", "cover", "repaint", "continue"]
            .into_iter()
            .map(str::to_owned)
            .collect()
    } else {
        vec![requested]
    };
    let mut previous = service
        .list_jobs(20)?
        .into_iter()
        .find(|job| job.status == "completed")
        .and_then(|job| {
            job.outputs
                .as_ref()
                .and_then(|value| value.pointer("/wav/relative_path"))
                .and_then(|value| value.as_str())
                .map(str::to_owned)
        });
    let mut last_artifacts: Option<(i64, String, Vec<String>)> = None;
    for kind in &kinds {
        let needs_source = matches!(kind.as_str(), "cover" | "repaint" | "continue");
        if needs_source && previous.is_none() {
            return Err("run a song or instrumental smoke first to obtain a source WAV".to_owned());
        }
        let input = MusicCreateInput {
            kind: kind.clone(),
            description: match kind.as_str() {
                "cover" => {
                    "Gentle lo-fi piano version with soft brushes and a calm night mood".to_owned()
                }
                "repaint" => {
                    "Add a bright acoustic guitar phrase with a smooth transition".to_owned()
                }
                "continue" => {
                    "Continue with a gentle warm synth pad and a fading ending".to_owned()
                }
                _ => "A short warm acoustic guitar melody, calm and gentle, no drums".to_owned(),
            },
            lyrics: if kind == "instrumental" {
                None
            } else {
                Some("la la la, a quiet morning song".to_owned())
            },
            duration_seconds: Some(10.0),
            language: Some("en".to_owned()),
            seed: Some(4242),
            steps: Some(8),
            cover_strength: if kind == "cover" { Some(0.6) } else { None },
            repaint_start_seconds: if matches!(kind.as_str(), "repaint" | "continue") {
                Some(2.0)
            } else {
                None
            },
            repaint_end_seconds: if kind == "repaint" { Some(6.0) } else { None },
            source_audio: if needs_source { previous.clone() } else { None },
            rights_confirmed: if needs_source { Some(true) } else { None },
        };
        let job = service.enqueue_job(input)?;
        println!(
            "ENQUEUED #{} kind={} status={}",
            job.id, job.kind, job.status
        );
        let started = Instant::now();
        let completed = loop {
            service.process_queue_once()?;
            let current = service.get_job(job.id)?;
            println!("JOB #{} {} {:?}", current.id, current.status, current.error);
            if matches!(
                current.status.as_str(),
                "completed" | "failed" | "cancelled"
            ) {
                break current;
            }
            if started.elapsed() > Duration::from_secs(600) {
                let _ = service.cancel_job(job.id);
                return Err("timed out waiting for music generation".to_owned());
            }
            thread::sleep(Duration::from_secs(2));
        };
        if completed.status != "completed" {
            let status = engine.status();
            for line in status.log_tail {
                eprintln!("ENGINE_LOG {line}");
            }
            return Err(format!(
                "generation ended with {}: {} [{:?}]",
                completed.status,
                completed.error.clone().unwrap_or_default(),
                completed.error_code
            ));
        }
        let wav = completed
            .outputs
            .as_ref()
            .and_then(|value| value.pointer("/wav/relative_path"))
            .and_then(|value| value.as_str())
            .ok_or_else(|| "missing WAV artifact".to_owned())?
            .to_owned();
        println!("WAV {wav}");
        println!(
            "PROVENANCE {}",
            serde_json::to_string(&completed.provenance).unwrap_or_default()
        );
        if completed
            .provenance
            .as_ref()
            .and_then(|value| value.pointer("/engine_commit"))
            .and_then(|value| value.as_str())
            != Some(ACE_STEP_COMMIT)
        {
            return Err("provenance does not contain the pinned ACE-Step commit".to_owned());
        }
        let mut exported = service.get_job(job.id)?;
        for format in ["mp3", "ogg", "flac"] {
            exported = service.export_job(job.id, format)?;
            println!("EXPORTED {} {format}", kind);
        }
        let exports = exported
            .outputs
            .as_ref()
            .and_then(|value| value.get("exports"))
            .and_then(|value| value.as_array())
            .cloned()
            .unwrap_or_default();
        if exports.len() != 3 {
            return Err(format!("expected 3 exports, got {}", exports.len()));
        }
        for item in &exports {
            if item
                .get("decode_verified")
                .and_then(|value| value.as_bool())
                != Some(true)
            {
                return Err("an export did not pass decode verification".to_owned());
            }
        }
        let export_paths = exports
            .iter()
            .filter_map(|item| item.get("relative_path").and_then(|value| value.as_str()))
            .map(str::to_owned)
            .collect::<Vec<_>>();
        previous = Some(wav.clone());
        last_artifacts = Some((job.id, wav, export_paths));
    }
    let (job_id, wav, export_paths) =
        last_artifacts.ok_or_else(|| "no music job was executed".to_owned())?;

    // A fresh service must reopen the same completed job and artifacts.
    service.stop_engine()?;
    drop(service);
    drop(engine);
    let reopened_engine = Arc::new(MusicEngine::open(&root)?);
    let reopened_service = MusicService::open(&root, reopened_engine)?;
    let reopened = reopened_service.get_job(job_id)?;
    if reopened.status != "completed" {
        return Err("job did not remain completed after restart".to_owned());
    }
    for relative in std::iter::once(wav).chain(export_paths) {
        if !root.join(&relative).is_file() {
            return Err(format!("artifact missing after restart: {relative}"));
        }
    }
    println!("SMOKE_OK job={job_id} kinds={}", kinds.join(","));
    Ok(())
}
