//! План автоматической установки базового профиля и итоговая диагностика.
//!
//! Модуль не принимает произвольные имена пакетов: набор возможностей
//! определяется профилем оборудования, а конкретные версии, ссылки и SHA-256
//! берутся из подписанного каталога компонентов.

use crate::catalog::active_components;
use crate::components::{component_states, manage_component};
use crate::hardware::{DataStatus, GpuKind, HardwareReport};
use crate::hardware_profile::HardwareProfile;
use crate::installer::{install_ollama, InstallProgress};
use crate::ollama_setup::ensure_ollama;
use serde::Serialize;
use std::path::Path;

#[derive(Debug, Clone, Serialize)]
pub struct SetupPlanItem {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub variant: Option<String>,
    pub version: String,
    pub size_bytes: u64,
    pub installed: bool,
    pub integrity: String,
    pub action: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct SetupPlan {
    pub schema_version: String,
    pub profile: HardwareProfile,
    pub items: Vec<SetupPlanItem>,
    pub estimated_download_bytes: u64,
    pub all_ready: bool,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SetupProgress {
    pub operation_id: String,
    pub item_id: String,
    pub phase: String,
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct SetupHealthCheck {
    pub id: String,
    pub label: String,
    pub ok: bool,
    pub detail: String,
}

fn comfyui_variant(hardware: &HardwareReport) -> Option<&'static str> {
    hardware
        .gpus
        .iter()
        .filter(|gpu| gpu.kind != GpuKind::Software && gpu.memory_status == DataStatus::Available)
        .filter_map(|gpu| {
            let variant = match gpu.vendor_id? {
                0x10DE => "nvidia",
                0x1002 => "amd",
                0x8086 => "intel",
                _ => return None,
            };
            let kind_rank = match gpu.kind {
                GpuKind::Discrete => 2_u8,
                GpuKind::Integrated | GpuKind::Unknown => 1_u8,
                GpuKind::Software => 0_u8,
            };
            Some((
                kind_rank,
                gpu.adapter_ram_bytes.unwrap_or_default(),
                variant,
            ))
        })
        .max_by_key(|(kind_rank, memory, _)| (*kind_rank, *memory))
        .map(|(_, _, variant)| variant)
}

/// Строит минимальный базовый план. Lite ставит Ollama и FFmpeg, а на
/// профилях Balanced/Performance с поддерживаемой видеокартой добавляет
/// ComfyUI. Дополнительные движки остаются явным выбором пользователя.
pub fn build_setup_plan(
    storage_root: &Path,
    hardware: &HardwareReport,
    profile: HardwareProfile,
) -> SetupPlan {
    let mut items = Vec::new();
    let mut warnings = Vec::new();
    let ollama = ensure_ollama();
    items.push(SetupPlanItem {
        id: "ollama".to_owned(),
        name: "Ollama".to_owned(),
        kind: "ollama".to_owned(),
        variant: None,
        version: "latest".to_owned(),
        size_bytes: 0,
        installed: ollama.installed,
        integrity: if ollama.installed {
            "ok"
        } else {
            "not_installed"
        }
        .to_owned(),
        action: if ollama.installed { "none" } else { "install" }.to_owned(),
        reason: "Локальный текстовый чат и загрузка моделей Ollama".to_owned(),
    });

    let states = component_states(storage_root);
    let catalog = active_components(storage_root);
    let mut requested: Vec<(&str, Option<String>, &str)> =
        vec![("ffmpeg", None, "Обработка аудио, видео и извлечение кадров")];
    if profile != HardwareProfile::Lite {
        match comfyui_variant(hardware) {
            Some(variant) => requested.push((
                "comfyui",
                Some(variant.to_owned()),
                "Локальная генерация изображений",
            )),
            None => warnings.push(
                "Поддерживаемая видеокарта не подтверждена, поэтому ComfyUI не включён в базовый профиль. Его можно установить вручную."
                    .to_owned(),
            ),
        }
    }
    for (id, variant, reason) in requested {
        let Some(spec) = catalog.iter().find(|item| item.id == id) else {
            warnings.push(format!("Компонент {id} отсутствует в активном каталоге."));
            continue;
        };
        let state = states.iter().find(|item| item.id == id);
        let selected_variant = variant.or_else(|| {
            state
                .and_then(|item| item.variant.clone())
                .or_else(|| spec.variants.first().map(|item| item.id.clone()))
        });
        let chosen = selected_variant
            .as_deref()
            .and_then(|value| spec.variants.iter().find(|item| item.id == value));
        let Some(chosen) = chosen else {
            warnings.push(format!(
                "Для {id} нет варианта, совместимого с текущим оборудованием."
            ));
            continue;
        };
        let healthy = state.is_some_and(|item| item.integrity == "ok");
        let same_variant =
            state.and_then(|item| item.variant.as_deref()) == Some(chosen.id.as_str());
        let installed = healthy && same_variant;
        let action = if installed {
            "none"
        } else if healthy {
            "update"
        } else if state.is_some_and(|item| item.present) {
            "repair"
        } else {
            "install"
        };
        items.push(SetupPlanItem {
            id: spec.id.clone(),
            name: spec.name.clone(),
            kind: "component".to_owned(),
            variant: Some(chosen.id.clone()),
            version: spec.version.clone(),
            size_bytes: chosen.size_bytes,
            installed,
            integrity: state
                .map(|item| item.integrity.clone())
                .unwrap_or_else(|| "not_installed".to_owned()),
            action: action.to_owned(),
            reason: reason.to_owned(),
        });
    }
    let estimated_download_bytes = items
        .iter()
        .filter(|item| !item.installed)
        .map(|item| item.size_bytes)
        .sum();
    let all_ready = items.iter().all(|item| item.installed);
    SetupPlan {
        schema_version: "1.0".to_owned(),
        profile,
        items,
        estimated_download_bytes,
        all_ready,
        warnings,
    }
}

/// Выполняет базовый план последовательно. Каждый шаг использует тот же
/// проверенный установщик, что и ручная установка, поэтому журнал, откат и
/// проверка SHA-256 остаются общими.
pub fn run_setup_plan<F>(
    storage_root: &Path,
    hardware: &HardwareReport,
    profile: HardwareProfile,
    operation_id: &str,
    mut on_progress: F,
) -> Result<SetupPlan, String>
where
    F: FnMut(SetupProgress),
{
    let plan = build_setup_plan(storage_root, hardware, profile);
    for item in &plan.items {
        if item.installed {
            on_progress(SetupProgress {
                operation_id: operation_id.to_owned(),
                item_id: item.id.clone(),
                phase: "done".to_owned(),
                downloaded_bytes: 0,
                total_bytes: None,
                message: format!("{} уже готов", item.name),
            });
            continue;
        }
        on_progress(SetupProgress {
            operation_id: operation_id.to_owned(),
            item_id: item.id.clone(),
            phase: "starting".to_owned(),
            downloaded_bytes: 0,
            total_bytes: (item.size_bytes > 0).then_some(item.size_bytes),
            message: format!("Подготовка: {}", item.name),
        });
        if item.kind == "ollama" {
            install_ollama(storage_root, |progress: InstallProgress| {
                on_progress(SetupProgress {
                    operation_id: operation_id.to_owned(),
                    item_id: "ollama".to_owned(),
                    phase: progress.phase,
                    downloaded_bytes: progress.downloaded,
                    total_bytes: progress.total,
                    message: progress.message,
                });
            })?;
        } else {
            manage_component(
                storage_root,
                &item.id,
                item.variant.as_deref(),
                &item.action,
                |progress: InstallProgress| {
                    on_progress(SetupProgress {
                        operation_id: operation_id.to_owned(),
                        item_id: progress.component,
                        phase: progress.phase,
                        downloaded_bytes: progress.downloaded,
                        total_bytes: progress.total,
                        message: progress.message,
                    });
                },
            )?;
        }
    }
    Ok(build_setup_plan(storage_root, hardware, profile))
}

/// Итоговая проверка после установки. ComfyUI дополнительно проверяется по
/// HTTP супервизором движков в Desktop-слое.
pub fn health_checks(storage_root: &Path) -> Vec<SetupHealthCheck> {
    let mut checks = Vec::new();
    let ollama = ensure_ollama();
    checks.push(SetupHealthCheck {
        id: "ollama".to_owned(),
        label: "Ollama".to_owned(),
        ok: ollama.installed && ollama.running,
        detail: if ollama.installed && ollama.running {
            "Установлена и отвечает на локальном адресе".to_owned()
        } else if ollama.installed {
            "Установлена, но локальный сервер не запущен".to_owned()
        } else {
            "Не установлена".to_owned()
        },
    });
    let states = component_states(storage_root);
    for (id, label) in [
        ("ffmpeg", "FFmpeg"),
        ("comfyui", "ComfyUI"),
        ("blender", "Blender"),
        ("freecad", "FreeCAD"),
    ] {
        let Some(state) = states.iter().find(|item| item.id == id) else {
            continue;
        };
        if !state.present && !state.installed {
            continue;
        }
        let ok = state.integrity == "ok" && state.executable.is_some();
        checks.push(SetupHealthCheck {
            id: id.to_owned(),
            label: label.to_owned(),
            ok,
            detail: if ok {
                format!(
                    "Исполняемый файл найден{}",
                    state
                        .version
                        .as_deref()
                        .map(|version| format!(", версия {version}"))
                        .unwrap_or_default()
                )
            } else {
                "Файлы повреждены или не прошли проверку".to_owned()
            },
        });
    }
    checks
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hardware::{DiskInfo, GpuInfo, PhysicalDiskInfo};

    fn hardware(vendor: Option<u32>, ram_gib: u64) -> HardwareReport {
        let mut gpus = Vec::new();
        if let Some(vendor_id) = vendor {
            gpus.push(GpuInfo {
                name: Some("Test GPU".to_owned()),
                vendor_id: Some(vendor_id),
                device_id: Some(1),
                adapter_ram_bytes: Some(4 * 1024 * 1024 * 1024),
                shared_system_memory_bytes: Some(8 * 1024 * 1024 * 1024),
                memory_source: Some("test".to_owned()),
                memory_status: DataStatus::Available,
                kind: GpuKind::Discrete,
                driver_version: Some("test".to_owned()),
                source: "test".to_owned(),
            });
        }
        HardwareReport {
            os_name: "Windows 11".to_owned(),
            architecture: "x64".to_owned(),
            cpu: Some("Test CPU".to_owned()),
            cpu_cores: Some(8),
            cpu_logical_threads: Some(16),
            cpu_max_clock_mhz: Some(3000),
            cpu_source: "test".to_owned(),
            cpu_status: DataStatus::Available,
            ram_bytes: Some(ram_gib * 1024 * 1024 * 1024),
            ram_available_bytes: Some(ram_gib * 1024 * 1024 * 1024 / 2),
            ram_used_bytes: Some(ram_gib * 1024 * 1024 * 1024 / 2),
            ram_source: Some("test".to_owned()),
            ram_status: DataStatus::Available,
            gpus,
            gpu_source: "test".to_owned(),
            gpu_status: DataStatus::Available,
            disks: Vec::<DiskInfo>::new(),
            physical_disks: Vec::<PhysicalDiskInfo>::new(),
            storage_source: "test".to_owned(),
            storage_status: DataStatus::Available,
            detection_warnings: Vec::new(),
        }
    }

    #[test]
    fn balanced_profile_selects_gpu_specific_comfyui() {
        let directory = tempfile::tempdir().unwrap();
        let plan = build_setup_plan(
            directory.path(),
            &hardware(Some(0x10DE), 24),
            HardwareProfile::Balanced,
        );
        let comfy = plan.items.iter().find(|item| item.id == "comfyui").unwrap();
        assert_eq!(comfy.variant.as_deref(), Some("nvidia"));
        assert!(plan.items.iter().any(|item| item.id == "ffmpeg"));
        assert!(plan.items.iter().any(|item| item.id == "ollama"));
    }

    #[test]
    fn hybrid_graphics_prefers_the_largest_discrete_gpu() {
        let directory = tempfile::tempdir().unwrap();
        let mut report = hardware(Some(0x1002), 24);
        report.gpus[0].kind = GpuKind::Integrated;
        report.gpus[0].adapter_ram_bytes = Some(512 * 1024 * 1024);
        let mut nvidia = report.gpus[0].clone();
        nvidia.vendor_id = Some(0x10DE);
        nvidia.kind = GpuKind::Discrete;
        nvidia.adapter_ram_bytes = Some(8 * 1024 * 1024 * 1024);
        report.gpus.push(nvidia);
        let plan = build_setup_plan(directory.path(), &report, HardwareProfile::Balanced);
        let comfy = plan.items.iter().find(|item| item.id == "comfyui").unwrap();
        assert_eq!(comfy.variant.as_deref(), Some("nvidia"));
    }

    #[test]
    fn lite_profile_stays_minimal_and_unsupported_gpu_is_explained() {
        let directory = tempfile::tempdir().unwrap();
        let lite = build_setup_plan(
            directory.path(),
            &hardware(Some(0x10DE), 8),
            HardwareProfile::Lite,
        );
        assert!(lite.items.iter().all(|item| item.id != "comfyui"));
        let balanced = build_setup_plan(
            directory.path(),
            &hardware(None, 24),
            HardwareProfile::Balanced,
        );
        assert!(balanced.items.iter().all(|item| item.id != "comfyui"));
        assert!(balanced
            .warnings
            .iter()
            .any(|warning| warning.contains("ComfyUI")));
    }
}
