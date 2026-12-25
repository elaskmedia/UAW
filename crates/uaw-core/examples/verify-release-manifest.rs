//! Проверяет подписанный полный офлайн-комплект без запуска установщика.

use std::path::PathBuf;
use uaw_core::distribution::verify_distribution_directory;

fn main() {
    let mut args = std::env::args().skip(1);
    let mut directory = None;
    let mut manifest = None;
    while let Some(argument) = args.next() {
        match argument.as_str() {
            "--directory" => directory = args.next().map(PathBuf::from),
            "--manifest" => manifest = args.next().map(PathBuf::from),
            _ => {
                eprintln!("verify-release-manifest: unknown argument: {argument}");
                std::process::exit(2);
            }
        }
    }
    let Some(directory) = directory else {
        eprintln!("verify-release-manifest: --directory is required");
        std::process::exit(2);
    };
    let Some(manifest) = manifest else {
        eprintln!("verify-release-manifest: --manifest is required");
        std::process::exit(2);
    };
    match verify_distribution_directory(&directory, &manifest) {
        Ok(result) => {
            println!(
                "verified UAW {} ({} files, {} bytes) in {}",
                result.manifest.app_version,
                result.verified_files,
                result.verified_bytes,
                result.root
            );
        }
        Err(error) => {
            eprintln!("verify-release-manifest: {error}");
            std::process::exit(1);
        }
    }
}
