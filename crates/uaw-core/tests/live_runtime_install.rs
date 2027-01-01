//! Живые проверки установки сред из интерфейса UAW (нужна сеть и свободное место).
//!
//! По умолчанию тесты пропущены. Ручной запуск:
//!
//!   $env:UAW_LIVE_CADQUERY_ROOT = "D:\AI Projects\UAW\target\tmp\live-cadquery";
//!   cargo test -p uaw-core --test live_runtime_install live_cadquery_install -- --ignored --nocapture
//!
//!   $env:UAW_LIVE_ACESTEP_ROOT = "F:\UAW";
//!   cargo test -p uaw-core --test live_runtime_install live_acestep_verify_existing -- --ignored --nocapture
//!
//!   $env:UAW_LIVE_ACESTEP_FRESH_ROOT = "D:\AI Projects\UAW\target\tmp\live-acestep-fresh";
//!   $env:UAW_LIVE_ACESTEP_ARCHIVE = "D:\AI Projects\UAW\target\tmp\ACE-Step-1.5.7z";
//!   cargo test -p uaw-core --test live_runtime_install live_acestep_fresh_engine -- --ignored --nocapture

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use uaw_core::{acestep_install, cadquery_install};

fn required_env(name: &str) -> PathBuf {
    PathBuf::from(
        std::env::var_os(name)
            .unwrap_or_else(|| panic!("set {name} before running this live test")),
    )
}

#[test]
#[ignore = "live network check: downloads pip and CadQuery/trimesh packages"]
fn live_cadquery_install() {
    let root = required_env("UAW_LIVE_CADQUERY_ROOT");
    fs::create_dir_all(&root).expect("live root");
    let before = cadquery_install::status(&root);
    println!(
        "cadquery before: state={} integrity={} detail={}",
        before.state, before.integrity, before.detail
    );
    let cancel = AtomicBool::new(false);
    let mut last_phase = String::new();
    let result = cadquery_install::install(&root, &cancel, |progress| {
        if progress.phase != last_phase || progress.phase == "download" || progress.phase == "done"
        {
            println!(
                "[{}] {}/{:?} {}",
                progress.phase, progress.downloaded, progress.total, progress.message
            );
            last_phase = progress.phase.clone();
        }
    })
    .expect("cadquery install");
    println!(
        "cadquery result: installed={} already={} bytes_downloaded={} path={}",
        result.installed, result.already_installed, result.bytes_downloaded, result.path
    );
    assert!(result.installed);
    let after = cadquery_install::status(&root);
    println!(
        "cadquery after: state={} integrity={} detail={}",
        after.state, after.integrity, after.detail
    );
    assert!(
        after.installed,
        "cadquery runtime must be installed: {}",
        after.detail
    );
    assert_eq!(after.integrity, "ok");
    assert_eq!(after.state, "ready");
    let python = cadquery_install::runtime_python(&root);
    assert!(
        python.is_file(),
        "python runtime missing: {}",
        python.display()
    );
    let script = "import json, importlib.metadata as m, cadquery as cq, trimesh\nbox = cq.Workplane('XY').box(20, 10, 5)\nprint(json.dumps({'cadquery': m.version('cadquery'), 'cadquery_ocp': m.version('cadquery-ocp'), 'trimesh': m.version('trimesh'), 'solids': len(box.solids().vals()), 'volume': round(box.val().Volume(), 3)}))\n";
    let output = Command::new(&python)
        .args(["-B", "-c", script])
        .current_dir(&root)
        .output()
        .expect("run cadquery python");
    println!(
        "cadquery geometry stdout: {}",
        String::from_utf8_lossy(&output.stdout).trim()
    );
    println!(
        "cadquery geometry stderr: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    assert!(
        output.status.success(),
        "cadquery geometry check failed: {:?}",
        output.status.code()
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("\"cadquery\": \"2.8.0\""),
        "unexpected cadquery version: {stdout}"
    );
    assert!(
        stdout.contains("\"trimesh\": \"5.2.6\""),
        "unexpected trimesh version: {stdout}"
    );
    assert!(
        stdout.contains("\"solids\": 1") && stdout.contains("\"volume\": 1000.0"),
        "unexpected geometry result: {stdout}"
    );
}

#[test]
#[ignore = "live check: verifies an existing ACE-Step install (7 GB of weights are hashed)"]
fn live_acestep_verify_existing() {
    let root = required_env("UAW_LIVE_ACESTEP_ROOT");
    let before = acestep_install::status(&root);
    println!(
        "acestep before: state={} integrity={} ready={}/{} remaining={} path={:?}",
        before.state,
        before.integrity,
        before.ready_files,
        before.total_files,
        before.download_remaining_bytes,
        before.path
    );
    println!("acestep before detail: {}", before.detail);
    assert_eq!(before.total_files, 25);
    let cancel = AtomicBool::new(false);
    let mut last_message = String::new();
    let result = acestep_install::install(&root, &cancel, |progress| {
        if progress.message != last_message || progress.phase == "done" {
            println!(
                "[{}] {}/{:?} {}",
                progress.phase, progress.downloaded, progress.total, progress.message
            );
            last_message = progress.message.clone();
        }
    })
    .expect("acestep verify install");
    println!(
        "acestep result: installed={} already={} bytes_downloaded={} path={}",
        result.installed, result.already_installed, result.bytes_downloaded, result.path
    );
    assert!(result.installed);
    assert_eq!(
        result.bytes_downloaded, 0,
        "existing verified weights must not be downloaded again"
    );
    let after = acestep_install::status(&root);
    println!(
        "acestep after: state={} integrity={} ready={}/{} remaining={} detail={}",
        after.state,
        after.integrity,
        after.ready_files,
        after.total_files,
        after.download_remaining_bytes,
        after.detail
    );
    assert!(after.installed);
    assert_eq!(after.integrity, "ok");
    assert_eq!(after.state, "ready");
    assert_eq!(after.ready_files, 25);
    assert_eq!(after.download_remaining_bytes, 0);
    assert!(!after.parts.is_empty());
}

#[test]
#[ignore = "live check: extracts the real ACE-Step archive, downloads the first weight and cancels"]
fn live_acestep_fresh_engine() {
    let root = required_env("UAW_LIVE_ACESTEP_FRESH_ROOT");
    let archive_source = required_env("UAW_LIVE_ACESTEP_ARCHIVE");
    assert!(
        archive_source.is_file(),
        "archive not found: {}",
        archive_source.display()
    );
    if root.exists() {
        fs::remove_dir_all(&root).expect("clean live root");
    }
    let downloads = root.join("downloads");
    fs::create_dir_all(&downloads).expect("downloads dir");
    let archive = downloads.join(acestep_install::ACESTEP_ARCHIVE_FILE);
    if fs::hard_link(&archive_source, &archive).is_err() {
        fs::copy(&archive_source, &archive).expect("copy archive");
    }
    fs::write(
        downloads.join(format!(
            "{}.resume.json",
            acestep_install::ACESTEP_ARCHIVE_FILE
        )),
        format!(
            "{{\"url\":\"{}\",\"etag\":null,\"last_modified\":null}}",
            acestep_install::ACESTEP_ARCHIVE_URL
        ),
    )
    .expect("resume state");
    let before = acestep_install::status(&root);
    assert_eq!(before.state, "not_installed");
    assert_eq!(before.ready_files, 0);

    let cancel = AtomicBool::new(false);
    let mut seen_extract = false;
    let mut weights_events = 0_u32;
    let mut last_message = String::new();
    let result = acestep_install::install(&root, &cancel, |progress| {
        if progress.message != last_message || progress.phase == "done" {
            println!(
                "[{}] {}/{:?} {}",
                progress.phase, progress.downloaded, progress.total, progress.message
            );
            last_message = progress.message.clone();
        }
        if progress.phase == "engine-extract" {
            seen_extract = true;
        }
        // The per-byte progress callback repeats the file label without the index, so
        // the start of the second file is recognised by its explicit "(2/25)" counter.
        if progress.phase == "weights-download" && progress.message.contains("(2/25)") {
            weights_events += 1;
            if weights_events == 1 {
                println!("cancelling at the start of the second weight file");
                cancel.store(true, Ordering::SeqCst);
            }
        }
    });
    assert!(seen_extract, "engine extraction step was not reached");
    let error = result.expect_err("cancelled install must return an error");
    println!("cancelled with: {error}");
    assert!(
        error.contains("runtime-install-cancelled"),
        "unexpected error: {error}"
    );

    let mid = acestep_install::status(&root);
    println!(
        "acestep mid: state={} integrity={} ready={}/{} remaining={} path={:?} detail={}",
        mid.state,
        mid.integrity,
        mid.ready_files,
        mid.total_files,
        mid.download_remaining_bytes,
        mid.path,
        mid.detail
    );
    assert_eq!(mid.state, "partial");
    assert!(!mid.installed);
    assert!(
        mid.ready_files >= 1,
        "the first weight file should have been verified before cancel"
    );
    assert!(mid.ready_files < 25);
    let home = PathBuf::from(mid.path.clone().expect("installed path"));
    assert!(home.join("python_embeded").join("python.exe").is_file());
    assert!(home.join("acestep").join("api_server.py").is_file());
    assert!(mid.removable);

    let after_remove = acestep_install::remove(&root).expect("remove fresh install");
    println!(
        "acestep after remove: state={} integrity={} ready={}/{} removable={}",
        after_remove.state,
        after_remove.integrity,
        after_remove.ready_files,
        after_remove.total_files,
        after_remove.removable
    );
    assert_eq!(after_remove.state, "not_installed");
    assert_eq!(after_remove.ready_files, 0);
    assert!(!root.join("engines").join("acestep").exists());
    assert!(!root.join("downloads").join("acestep").exists());
    assert!(!root
        .join("component-state")
        .join("acestep-engine.json")
        .exists());
    let _ = fs::remove_dir_all(&root);
}
