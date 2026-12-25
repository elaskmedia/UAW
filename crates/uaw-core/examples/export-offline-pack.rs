//! Экспортирует установленные движки и проверенные модели в `.uawpack`
//! для сборки автономного комплекта UAW.

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use uaw_core::offline_packs::export_offline_pack;

fn main() {
    let mut args = std::env::args().skip(1);
    let mut storage_root = None;
    let mut destination = None;
    let mut components = None;
    while let Some(argument) = args.next() {
        match argument.as_str() {
            "--storage-root" => storage_root = args.next().map(PathBuf::from),
            "--output" => destination = args.next().map(PathBuf::from),
            "--components" => components = args.next(),
            _ => {
                eprintln!("export-offline-pack: unknown argument: {argument}");
                std::process::exit(2);
            }
        }
    }
    let Some(storage_root) = storage_root else {
        eprintln!("export-offline-pack: --storage-root is required");
        std::process::exit(2);
    };
    let Some(destination) = destination else {
        eprintln!("export-offline-pack: --output is required");
        std::process::exit(2);
    };
    let components: Vec<String> = components
        .unwrap_or_else(|| "ffmpeg,comfyui".to_owned())
        .split(',')
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .collect();
    if components.is_empty() {
        eprintln!("export-offline-pack: --components cannot be empty");
        std::process::exit(2);
    }
    let cancel = AtomicBool::new(false);
    match export_offline_pack(
        &storage_root,
        &components,
        &destination,
        "offline-distribution",
        &cancel,
        |_| {},
    ) {
        Ok(result) => println!(
            "exported {} components and {} models to {} ({} bytes)",
            result.components.len(),
            result.models.len(),
            result.path,
            result.size_bytes
        ),
        Err(error) => {
            eprintln!("export-offline-pack: {error}");
            std::process::exit(1);
        }
    }
}
