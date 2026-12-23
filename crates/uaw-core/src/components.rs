//! Каталог внешних компонентов (движков) и их установка:
//! загрузка с официального источника, проверка SHA-256 и безопасная распаковка.

use crate::installer::{download_file, InstallProgress};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, Serialize)]
pub struct ComponentVariant {
    pub id: String,
    pub label: String,
    pub url: String,
    pub sha256: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ComponentSpec {
    pub id: String,
    pub name: String,
    pub description: String,
    pub version: String,
    pub homepage: String,
    pub note: String,
    pub variants: Vec<ComponentVariant>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ComponentInstallResult {
    pub id: String,
    pub version: String,
    pub path: String,
    pub executable: Option<String>,
    pub already_installed: bool,
    pub bytes: u64,
}

fn variant(id: &str, label: &str, url: &str, sha256: &str, size_bytes: u64) -> ComponentVariant {
    ComponentVariant {
        id: id.to_owned(),
        label: label.to_owned(),
        url: url.to_owned(),
        sha256: sha256.to_owned(),
        size_bytes,
    }
}

/// Зафиксированный каталог компонентов. Версии, ссылки и SHA-256 взяты из
/// официальных источников и не меняются до обновления каталога.
pub fn components() -> Vec<ComponentSpec> {
    vec![
        ComponentSpec {
            id: "ffmpeg".into(),
            name: "FFmpeg 9.0.2".into(),
            description: "Аудио и видео: конвертация, извлечение кадров, работа с дорожками.".into(),
            version: "9.0.2".into(),
            homepage: "https://www.gyan.dev/ffmpeg/builds/".into(),
            note: "Сборка essentials с gyan.dev — её рекомендует ffmpeg.org для Windows.".into(),
            variants: vec![variant(
                "default",
                "Windows x64",
                "https://www.gyan.dev/ffmpeg/builds/packages/ffmpeg-9.0.2-essentials_build.zip",
                "60f467265b1e312373dbcd92200c2618a74850f98d3d078e94296bb3fa2047ba",
                114_768_076,
            )],
        },
        ComponentSpec {
            id: "blender".into(),
            name: "Blender 4.5 LTS".into(),
            description: "3D: конвертация моделей STL, OBJ, GLTF и GLB.".into(),
            version: "4.5.12".into(),
            homepage: "https://download.blender.org/release/Blender4.5/".into(),
            note: "Официальная portable-сборка Blender Foundation, без установщика и прав администратора.".into(),
            variants: vec![variant(
                "default",
                "Windows x64",
                "https://download.blender.org/release/Blender4.5/blender-4.5.12-windows-x64.zip",
                "317ef64e7a2c3cc79ec810c766ae9828aff865bea78039dc695b3f1118c34b4f",
                398_917_359,
            )],
        },
        ComponentSpec {
            id: "freecad".into(),
            name: "FreeCAD 26.3".into(),
            description: "CAD: экспорт FCStd → STEP через FreeCADCmd.".into(),
            version: "26.3".into(),
            homepage: "https://www.freecad.org/downloads.php".into(),
            note: "Официальный portable-архив FreeCAD с GitHub Releases.".into(),
            variants: vec![variant(
                "default",
                "Windows x64",
                "https://github.com/FreeCAD/FreeCAD/releases/download/26.3/FreeCAD_26.3-Windows-x86_64.7z",
                "097f7bb05e43770583599ed9f079ae3a70649be23a776fa7c426cb33c3413a5a",
                361_281_290,
            )],
        },
        ComponentSpec {
            id: "comfyui".into(),
            name: "ComfyUI 0.49.0".into(),
            description: "Генерация изображений: локальный ComfyUI с собственным Python.".into(),
            version: "0.49.0".into(),
            homepage: "https://github.com/Comfy-Org/ComfyUI/releases".into(),
            note: "Портативная сборка; вариант выбирается по видеокарте (NVIDIA, AMD или Intel).".into(),
            variants: vec![
                variant(
                    "nvidia",
                    "NVIDIA GPU",
                    "https://github.com/Comfy-Org/ComfyUI/releases/download/v0.49.0/ComfyUI_windows_portable_nvidia.7z",
                    "e9b0c0ca2cb171082f814489e106e377aaa20034aa3a9acb3ffd32667e95405d",
                    2_061_674_932,
                ),
                variant(
                    "amd",
                    "AMD GPU",
                    "https://github.com/Comfy-Org/ComfyUI/releases/download/v0.49.0/ComfyUI_windows_portable_amd.7z",
                    "3bc31e33469ad9872cda1b7bd1be7ee05f462135dc1014ca5217dcad5f8e4cef",
                    1_678_968_836,
                ),
                variant(
                    "intel",
                    "Intel GPU",
                    "https://github.com/Comfy-Org/ComfyUI/releases/download/v0.49.0/ComfyUI_windows_portable_intel.7z",
                    "93844b395fbb93b2c13473634c15ebcffcbc29302cc4fb217543922c355ff68c",
                    1_493_782_742,
                ),
            ],
        },
    ]
}

/// Имена исполняемых файлов, по которым проверяется установка компонента.
pub fn component_executables(component_id: &str) -> &'static [&'static str] {
    match component_id {
        "ffmpeg" => &["ffmpeg.exe"],
        "blender" => &["blender.exe"],
        "freecad" => &["FreeCADCmd.exe", "freecadcmd.exe"],
        "comfyui" => &["python.exe"],
        _ => &[],
    }
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file =
        File::open(path).map_err(|error| format!("cannot open downloaded file: {error}"))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 1024 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| format!("checksum read failed: {error}"))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    let digest = hasher.finalize();
    Ok(digest.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn extract_zip(archive_path: &Path, destination: &Path) -> Result<(), String> {
    let file = File::open(archive_path).map_err(|error| format!("cannot open archive: {error}"))?;
    let mut archive =
        zip::ZipArchive::new(file).map_err(|error| format!("invalid zip archive: {error}"))?;
    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .map_err(|error| format!("zip entry error: {error}"))?;
        let Some(relative) = entry.enclosed_name() else {
            return Err("zip archive contains an unsafe path".to_owned());
        };
        let out_path = destination.join(&relative);
        if entry.is_dir() {
            fs::create_dir_all(&out_path).map_err(|error| error.to_string())?;
        } else {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent).map_err(|error| error.to_string())?;
            }
            let mut out = File::create(&out_path).map_err(|error| error.to_string())?;
            std::io::copy(&mut entry, &mut out).map_err(|error| error.to_string())?;
        }
    }
    Ok(())
}

fn extract_7z(archive_path: &Path, destination: &Path) -> Result<(), String> {
    // Windows 11 поставляется с bsdtar (tar.exe), который умеет читать 7z.
    let tar = std::env::var_os("SystemRoot")
        .map(|root| PathBuf::from(root).join("System32").join("tar.exe"))
        .filter(|path| path.is_file())
        .unwrap_or_else(|| PathBuf::from("tar.exe"));
    let status = Command::new(&tar)
        .arg("-xf")
        .arg(archive_path)
        .arg("-C")
        .arg(destination)
        .status()
        .map_err(|error| format!("cannot start tar.exe: {error}"))?;
    if !status.success() {
        return Err(format!(
            "tar.exe exited with code {:?} while extracting 7z",
            status.code()
        ));
    }
    Ok(())
}

/// Скачивает, проверяет SHA-256 и распаковывает компонент в
/// §<storage_root>/engines/<id>§. Если компонент уже установлен, возвращает
/// его без повторной загрузки.
pub fn install_component<F: FnMut(InstallProgress)>(
    storage_root: &Path,
    component_id: &str,
    variant_id: Option<&str>,
    mut on_progress: F,
) -> Result<ComponentInstallResult, String> {
    let specs = components();
    let spec = specs
        .iter()
        .find(|item| item.id == component_id)
        .cloned()
        .ok_or_else(|| format!("unknown component: {component_id}"))?;
    let chosen = match variant_id {
        Some(id) => spec
            .variants
            .iter()
            .find(|item| item.id == id)
            .cloned()
            .ok_or_else(|| format!("unknown variant {id} for {component_id}"))?,
        None => spec.variants[0].clone(),
    };
    let executables = component_executables(&spec.id);
    let install_root = storage_root.join("engines");
    let target_dir = install_root.join(&spec.id);
    if let Some(found) = crate::hardware::find_managed_engine(storage_root, &spec.id, executables) {
        return Ok(ComponentInstallResult {
            id: spec.id.clone(),
            version: spec.version.clone(),
            path: target_dir.to_string_lossy().to_string(),
            executable: Some(found.to_string_lossy().to_string()),
            already_installed: true,
            bytes: 0,
        });
    }
    fs::create_dir_all(&install_root)
        .map_err(|error| format!("cannot create engines dir: {error}"))?;
    let downloads = storage_root.join("downloads");
    fs::create_dir_all(&downloads)
        .map_err(|error| format!("cannot create downloads dir: {error}"))?;
    let file_name = chosen
        .url
        .rsplit('/')
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or("component.bin")
        .to_owned();
    let archive = downloads.join(&file_name);
    let mut progress = |phase: &str, downloaded: u64, total: Option<u64>, message: &str| {
        on_progress(InstallProgress {
            component: spec.id.clone(),
            phase: phase.to_owned(),
            downloaded,
            total,
            message: message.to_owned(),
        });
    };
    progress(
        "download",
        0,
        Some(chosen.size_bytes),
        &format!("Скачивание {}", spec.name),
    );
    let mut last_reported = 0u64;
    let size_hint = Some(chosen.size_bytes);
    let bytes = download_file(&chosen.url, &archive, |downloaded, total| {
        let finished = Some(downloaded) == total;
        if finished || downloaded.saturating_sub(last_reported) >= 2 * 1024 * 1024 {
            last_reported = downloaded;
            progress(
                "download",
                downloaded,
                total.or(size_hint),
                "Скачивание архива",
            );
        }
    })
    .inspect_err(|_| {
        let _ = fs::remove_file(&archive);
    })?;
    progress("verify", bytes, size_hint, "Проверка SHA-256");
    let actual = sha256_file(&archive).inspect_err(|_| {
        let _ = fs::remove_file(&archive);
    })?;
    if !actual.eq_ignore_ascii_case(&chosen.sha256) {
        let _ = fs::remove_file(&archive);
        return Err(format!(
            "SHA-256 не совпал: ожидалось {}, получено {}. Файл удалён.",
            chosen.sha256, actual
        ));
    }
    let staging = install_root.join(format!(".staging-{}-{}", spec.id, std::process::id()));
    if staging.exists() {
        let _ = fs::remove_dir_all(&staging);
    }
    fs::create_dir_all(&staging).map_err(|error| format!("cannot create staging dir: {error}"))?;
    progress("extract", bytes, size_hint, "Распаковка архива");
    let lower = file_name.to_ascii_lowercase();
    let extracted = if lower.ends_with(".zip") {
        extract_zip(&archive, &staging)
    } else if lower.ends_with(".7z") {
        extract_7z(&archive, &staging)
    } else {
        Err("unsupported archive format".to_owned())
    };
    let _ = fs::remove_file(&archive);
    if let Err(error) = extracted {
        let _ = fs::remove_dir_all(&staging);
        return Err(error);
    }
    if target_dir.exists() {
        fs::remove_dir_all(&target_dir)
            .map_err(|error| format!("cannot replace old install: {error}"))?;
    }
    fs::rename(&staging, &target_dir).map_err(|error| {
        let _ = fs::remove_dir_all(&staging);
        format!("cannot move installed files into place: {error}")
    })?;
    let executable = crate::hardware::find_managed_engine(storage_root, &spec.id, executables);
    progress(
        "done",
        bytes,
        size_hint,
        &format!("{} установлен", spec.name),
    );
    Ok(ComponentInstallResult {
        id: spec.id.clone(),
        version: spec.version.clone(),
        path: target_dir.to_string_lossy().to_string(),
        executable: executable.map(|path| path.to_string_lossy().to_string()),
        already_installed: false,
        bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_entries_have_valid_sha256_and_https_urls() {
        let specs = components();
        assert_eq!(specs.len(), 4);
        for spec in &specs {
            assert!(!spec.variants.is_empty(), "{} has no variants", spec.id);
            for variant in &spec.variants {
                assert_eq!(variant.sha256.len(), 64, "{} {}", spec.id, variant.id);
                assert!(variant.sha256.chars().all(|c| c.is_ascii_hexdigit()));
                assert!(variant.url.starts_with("https://"));
                assert!(variant.size_bytes > 1_000_000);
            }
        }
        let comfy = specs.iter().find(|item| item.id == "comfyui").unwrap();
        let ids: Vec<&str> = comfy.variants.iter().map(|item| item.id.as_str()).collect();
        assert!(ids.contains(&"nvidia") && ids.contains(&"amd") && ids.contains(&"intel"));
    }

    #[test]
    #[ignore = "requires network: downloads FFmpeg ~110 MB"]
    fn real_ffmpeg_install_smoke() {
        let dir = tempfile::tempdir().expect("tempdir");
        let result = install_component(dir.path(), "ffmpeg", None, |_| {}).expect("install ffmpeg");
        assert!(!result.already_installed);
        assert!(
            !result.executable.is_none(),
            "ffmpeg.exe must be found after extraction"
        );
        let executable = result.executable.expect("executable");
        assert!(Path::new(&executable).is_file());
        assert!(
            crate::hardware::find_managed_engine(dir.path(), "ffmpeg", &["ffmpeg.exe"]).is_some()
        );
        let again = install_component(dir.path(), "ffmpeg", None, |_| {}).expect("second call");
        assert!(again.already_installed);
    }
}
