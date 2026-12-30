use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};
use uaw_core::cad::{CadJobView, CadParameters, CadService};
use uaw_core::components::{component_states, install_component};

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

fn ensure_component(root: &Path, id: &str) -> Result<(), String> {
    let state = component_states(root)
        .into_iter()
        .find(|state| state.id == id)
        .ok_or_else(|| format!("built-in catalog has no {id} component"))?;
    if state.installed {
        return Ok(());
    }
    println!("INSTALL_COMPONENT {id}");
    let started = Instant::now();
    let mut last = 0u64;
    install_component(root, id, Some("default"), |progress| {
        let percent = progress
            .total
            .filter(|total| *total > 0)
            .map(|total| progress.downloaded.saturating_mul(100) / total)
            .unwrap_or(0);
        if percent >= last.saturating_add(10) || progress.phase == "done" {
            println!(
                "INSTALL {id} {} {}% {}",
                progress.phase, percent, progress.message
            );
            last = percent;
        }
    })?;
    println!("INSTALLED {id} in {:?}", started.elapsed());
    Ok(())
}

fn wait_job(service: &CadService, id: i64, timeout: Duration) -> Result<CadJobView, String> {
    let started = Instant::now();
    loop {
        service.process_queue_once()?;
        let job = service.get_job(id)?;
        match job.status.as_str() {
            "completed" => return Ok(job),
            "failed" | "cancelled" => {
                return Err(format!(
                    "job #{id} {}: {} ({})",
                    job.status,
                    job.error.clone().unwrap_or_default(),
                    job.error_code.clone().unwrap_or_default()
                ))
            }
            _ => {}
        }
        if started.elapsed() > timeout {
            return Err(format!("job #{id} timed out in status {}", job.status));
        }
        thread::sleep(Duration::from_millis(100));
    }
}

fn output_path(job: &CadJobView, role: &str) -> Result<String, String> {
    let files = job
        .outputs
        .as_ref()
        .and_then(|outputs| outputs.get("files"))
        .and_then(|files| files.as_array())
        .ok_or_else(|| format!("job #{} has no output files", job.id))?;
    files
        .iter()
        .find(|file| file.get("role").and_then(|value| value.as_str()) == Some(role))
        .and_then(|file| file.get("relative_path"))
        .and_then(|value| value.as_str())
        .map(str::to_owned)
        .ok_or_else(|| format!("job #{} has no output with role {role}", job.id))
}

fn validation_numbers(job: &CadJobView, key: &str) -> Result<Vec<f64>, String> {
    job.validation
        .as_ref()
        .and_then(|value| value.get(key))
        .and_then(|value| value.as_array())
        .map(|items| items.iter().filter_map(|item| item.as_f64()).collect())
        .ok_or_else(|| format!("job #{} validation has no numeric {key}", job.id))
}

fn validation_bool(job: &CadJobView, key: &str) -> Result<bool, String> {
    job.validation
        .as_ref()
        .and_then(|value| value.get(key))
        .and_then(|value| value.as_bool())
        .ok_or_else(|| format!("job #{} validation has no boolean {key}", job.id))
}

fn close(actual: &[f64], expected: &[f64], tolerance: f64) -> bool {
    actual.len() == expected.len()
        && actual
            .iter()
            .zip(expected)
            .all(|(left, right)| (left - right).abs() <= tolerance)
}

/// glTF и OBJ используют ось Y вверх, поэтому порядок габаритов после
/// конвертации Blender может отличаться. Сравниваем размеры без учёта осей.
fn same_size(actual: &[f64], expected: &[f64], tolerance: f64) -> bool {
    let mut left = actual.to_vec();
    let mut right = expected.to_vec();
    left.sort_by(|a, b| a.total_cmp(b));
    right.sort_by(|a, b| a.total_cmp(b));
    close(&left, &right, tolerance)
}

fn require(condition: bool, message: &str) -> Result<(), String> {
    if condition {
        Ok(())
    } else {
        Err(message.to_owned())
    }
}

fn plate(width: f64) -> CadParameters {
    CadParameters::MountingPlate {
        width,
        depth: 50.0,
        thickness: 5.0,
        corner_radius: 6.0,
        hole_diameter: 5.0,
        hole_inset: 10.0,
    }
}

fn run() -> Result<(), String> {
    let root = default_root()?;
    std::fs::create_dir_all(&root).map_err(|error| error.to_string())?;
    println!("ROOT {}", root.display());

    for component in ["blender", "freecad"] {
        ensure_component(&root, component)?;
    }

    let service = CadService::open(&root)?;
    let overview = service.overview(20, true)?;
    for engine in &overview.engines {
        println!(
            "ENGINE {} installed={} compatible={} version={:?} detail={}",
            engine.id, engine.installed, engine.compatible, engine.version, engine.detail
        );
    }
    for engine in &overview.engines {
        require(
            engine.installed && engine.compatible,
            &format!("engine {} is not ready: {}", engine.id, engine.detail),
        )?;
    }

    // 1. Parametric mounting plate.
    let first = service.enqueue_parametric(plate(80.0))?;
    let first = wait_job(&service, first.id, Duration::from_secs(180))?;
    let extents = validation_numbers(&first, "extents_mm")?;
    let volume_first = first
        .validation
        .as_ref()
        .and_then(|value| value.get("brep_volume_mm3"))
        .and_then(|value| value.as_f64())
        .unwrap_or(0.0);
    require(
        first.kind == "parametric" && first.template.as_deref() == Some("mounting_plate"),
        "plate job lost its kind or template",
    )?;
    require(
        validation_bool(&first, "watertight")? && validation_bool(&first, "is_volume")?,
        "plate mesh is not a closed volume",
    )?;
    require(
        close(&extents, &[80.0, 50.0, 5.0], 0.15) && volume_first > 0.0,
        &format!("plate extents {extents:?} or volume {volume_first} are wrong"),
    )?;
    let step_rel = output_path(&first, "step")?;
    let stl_rel = output_path(&first, "stl")?;
    require(
        root.join(&step_rel).is_file() && root.join(&stl_rel).is_file(),
        "plate files were not published",
    )?;
    println!(
        "PLATE job={} extents={extents:?} volume_mm3={volume_first:.2} step={step_rel} stl={stl_rel}",
        first.id
    );

    // 2. Changed parameter changes the geometry without editing code.
    let second = service.enqueue_parametric(plate(100.0))?;
    let second = wait_job(&service, second.id, Duration::from_secs(180))?;
    let extents_second = validation_numbers(&second, "extents_mm")?;
    let volume_second = second
        .validation
        .as_ref()
        .and_then(|value| value.get("brep_volume_mm3"))
        .and_then(|value| value.as_f64())
        .unwrap_or(0.0);
    require(
        close(&extents_second, &[100.0, 50.0, 5.0], 0.15) && volume_second > volume_first,
        "changing width did not change the geometry",
    )?;
    println!(
        "PLATE_WIDE job={} extents={extents_second:?} volume_mm3={volume_second:.2}",
        second.id
    );

    // 3. Second template: L bracket.
    let bracket = service.enqueue_parametric(CadParameters::LBracket {
        width: 60.0,
        depth: 40.0,
        height: 50.0,
        thickness: 5.0,
        base_hole_diameter: 4.0,
        wall_hole_diameter: 4.0,
        hole_inset: 10.0,
    })?;
    let bracket = wait_job(&service, bracket.id, Duration::from_secs(180))?;
    let extents_bracket = validation_numbers(&bracket, "extents_mm")?;
    require(
        close(&extents_bracket, &[60.0, 40.0, 50.0], 0.15)
            && validation_bool(&bracket, "watertight")?
            && validation_bool(&bracket, "is_volume")?,
        "bracket geometry is wrong",
    )?;
    println!(
        "BRACKET job={} extents={extents_bracket:?} volume_mm3={:.2}",
        bracket.id,
        bracket
            .validation
            .as_ref()
            .and_then(|value| value.get("brep_volume_mm3"))
            .and_then(|value| value.as_f64())
            .unwrap_or(0.0)
    );

    // 4. Blender conversion of the generated STL: STL -> GLB -> OBJ.
    let imported = service.import_model(&root.join(&stl_rel).to_string_lossy())?;
    let glb_job = service.enqueue_conversion(&imported.relative_path, "glb")?;
    let glb_job = wait_job(&service, glb_job.id, Duration::from_secs(180))?;
    let glb_extents = validation_numbers(&glb_job, "extents_mm")?;
    require(
        glb_job.kind == "blender_convert"
            && validation_bool(&glb_job, "watertight")?
            && same_size(&glb_extents, &[80.0, 50.0, 5.0], 0.2),
        "Blender STL -> GLB conversion failed validation",
    )?;
    let glb_rel = output_path(&glb_job, "mesh")?;
    require(
        glb_rel.ends_with(".glb") && root.join(&glb_rel).is_file(),
        "GLB output is missing",
    )?;
    println!(
        "BLENDER_GLB job={} extents={glb_extents:?} file={glb_rel}",
        glb_job.id
    );

    let imported_glb = service.import_model(&root.join(&glb_rel).to_string_lossy())?;
    let obj_job = service.enqueue_conversion(&imported_glb.relative_path, "obj")?;
    let obj_job = wait_job(&service, obj_job.id, Duration::from_secs(180))?;
    let obj_extents = validation_numbers(&obj_job, "extents_mm")?;
    require(
        validation_bool(&obj_job, "watertight")?
            && same_size(&obj_extents, &[80.0, 50.0, 5.0], 0.2),
        "Blender GLB -> OBJ conversion failed validation",
    )?;
    let obj_rel = output_path(&obj_job, "mesh")?;
    println!(
        "BLENDER_OBJ job={} extents={obj_extents:?} file={obj_rel}",
        obj_job.id
    );

    // 5. FreeCADCmd: FCStd -> STEP.
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("cad")
        .join("cube.FCStd");
    let fcstd = service.import_model(&fixture.to_string_lossy())?;
    let step_job = service.enqueue_conversion(&fcstd.relative_path, "step")?;
    let step_job = wait_job(&service, step_job.id, Duration::from_secs(180))?;
    let step_extents = validation_numbers(&step_job, "extents_mm")?;
    let step_solids = step_job
        .validation
        .as_ref()
        .and_then(|value| value.get("step_solids"))
        .and_then(|value| value.as_u64())
        .unwrap_or(0);
    require(
        step_job.kind == "freecad_step"
            && step_solids == 1
            && close(&step_extents, &[10.0, 10.0, 10.0], 0.15),
        "FreeCAD FCStd -> STEP export failed validation",
    )?;
    let exported_step = output_path(&step_job, "step")?;
    require(
        root.join(&exported_step).is_file(),
        "exported STEP is missing",
    )?;
    println!(
        "FREECAD_STEP job={} extents={step_extents:?} solids={step_solids} file={exported_step}",
        step_job.id
    );

    // 6. Cancel a queued job and retry it from history.
    let cancelled = service.enqueue_parametric(plate(80.0))?;
    let cancelled = service.cancel_job(cancelled.id)?;
    require(
        cancelled.status == "cancelled",
        "cancel did not mark the job cancelled",
    )?;
    let retried = service.retry_job(cancelled.id)?;
    let retried = wait_job(&service, retried.id, Duration::from_secs(180))?;
    require(retried.status == "completed", "retry did not complete")?;
    println!(
        "CANCEL_RETRY cancelled={} retried={}",
        cancelled.id, retried.id
    );

    // 7. Validation guard rejects impossible parameters before enqueue.
    let rejected = service.enqueue_parametric(plate(10.0));
    require(rejected.is_err(), "invalid parameters were accepted")?;
    println!("PARAMETER_GUARD {}", rejected.err().unwrap_or_default());

    // 8. Queue and history survive a restart.
    let queued = service.enqueue_parametric(plate(80.0))?;
    drop(service);
    let service = CadService::open(&root)?;
    let restored = service.get_job(first.id)?;
    require(
        restored.status == "completed" && output_path(&restored, "step")? == step_rel,
        "completed job was lost after reopen",
    )?;
    let pending = service.get_job(queued.id)?;
    require(
        pending.status == "queued",
        "queued job was lost after reopen",
    )?;
    let after_restart = wait_job(&service, queued.id, Duration::from_secs(180))?;
    require(
        after_restart.status == "completed",
        "job persisted after restart did not complete",
    )?;
    println!(
        "REOPEN restored={} queued_after_restart={}",
        first.id, queued.id
    );

    let leftover = std::fs::read_dir(root.join("sandbox-tmp"))
        .map(|entries| {
            entries
                .flatten()
                .filter(|entry| entry.file_name().to_string_lossy().starts_with("cad-job-"))
                .count()
        })
        .unwrap_or(0);
    require(
        leftover == 0,
        &format!("{leftover} CAD work directories were not cleaned"),
    )?;

    println!(
        "SMOKE_OK plate={} wide={} bracket={} glb={} obj={} step={} retry={} reopen={}",
        first.id,
        second.id,
        bracket.id,
        glb_job.id,
        obj_job.id,
        step_job.id,
        retried.id,
        after_restart.id
    );
    Ok(())
}
