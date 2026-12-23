use crate::db::Database;
use crate::hardware::{DataStatus, GpuKind, HardwareReport};
use serde::{Deserialize, Serialize};

const GIB: u64 = 1024 * 1024 * 1024;
pub const HARDWARE_PROFILE_STATE_KEY: &str = "hardware_profile";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HardwareProfile {
    Lite,
    Balanced,
    Performance,
    Advanced,
}

impl HardwareProfile {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Lite => "lite",
            Self::Balanced => "balanced",
            Self::Performance => "performance",
            Self::Advanced => "advanced",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "lite" => Some(Self::Lite),
            "balanced" => Some(Self::Balanced),
            "performance" => Some(Self::Performance),
            "advanced" => Some(Self::Advanced),
            _ => None,
        }
    }
}

pub fn load_selected_profile(database: &Database) -> Result<Option<HardwareProfile>, String> {
    database
        .get_state(HARDWARE_PROFILE_STATE_KEY)
        .map_err(|error| format!("cannot read hardware profile: {error}"))
        .map(|value| value.as_deref().and_then(HardwareProfile::parse))
}

pub fn save_selected_profile(
    database: &Database,
    profile: Option<HardwareProfile>,
) -> Result<(), String> {
    let value = profile.map(HardwareProfile::as_str).unwrap_or("");
    database
        .set_state(HARDWARE_PROFILE_STATE_KEY, value)
        .map_err(|error| format!("cannot save hardware profile: {error}"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AdviceBasis {
    Measured,
    Partial,
    Insufficient,
}

#[derive(Debug, Clone, Serialize)]
pub struct HardwareProfileAdvice {
    pub schema_version: String,
    pub recommended_profile: Option<HardwareProfile>,
    pub basis: AdviceBasis,
    pub usable_gpu_memory_bytes: Option<u64>,
    pub physical_gpu_count: usize,
    pub software_adapter_count: usize,
    pub reasons: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct HardwareSetupView {
    pub hardware: HardwareReport,
    pub advice: HardwareProfileAdvice,
    pub selected_profile: Option<HardwareProfile>,
}

pub fn recommend_hardware_profile(report: &HardwareReport) -> HardwareProfileAdvice {
    let physical_gpus: Vec<_> = report
        .gpus
        .iter()
        .filter(|gpu| gpu.kind != GpuKind::Software)
        .collect();
    let software_adapter_count = report
        .gpus
        .iter()
        .filter(|gpu| gpu.kind == GpuKind::Software)
        .count();
    let usable_gpu_memory_bytes = physical_gpus
        .iter()
        .filter(|gpu| gpu.memory_status == DataStatus::Available)
        .filter_map(|gpu| gpu.adapter_ram_bytes)
        .max();

    let Some(ram_bytes) = report.ram_bytes else {
        return HardwareProfileAdvice {
            schema_version: "1.0".to_owned(),
            recommended_profile: None,
            basis: AdviceBasis::Insufficient,
            usable_gpu_memory_bytes,
            physical_gpu_count: physical_gpus.len(),
            software_adapter_count,
            reasons: vec![
                "Общий объём RAM недоступен; автоматическая рекомендация не формируется."
                    .to_owned(),
            ],
        };
    };

    let (recommended_profile, mut reasons) = if ram_bytes < 16 * GIB {
        (
            HardwareProfile::Lite,
            vec![format!(
                "Общий объём RAM {} GiB ниже порога 16 GiB для профиля Balanced.",
                gib(ram_bytes)
            )],
        )
    } else if ram_bytes >= 32 * GIB && usable_gpu_memory_bytes.unwrap_or_default() >= 8 * GIB {
        (
            HardwareProfile::Performance,
            vec![format!(
                "RAM {} GiB и dedicated VRAM {} GiB достаточны для консервативного профиля Performance.",
                gib(ram_bytes),
                gib(usable_gpu_memory_bytes.unwrap_or_default())
            )],
        )
    } else if usable_gpu_memory_bytes.unwrap_or_default() >= 4 * GIB {
        (
            HardwareProfile::Balanced,
            vec![format!(
                "RAM {} GiB и dedicated VRAM {} GiB подходят для сбалансированного профиля.",
                gib(ram_bytes),
                gib(usable_gpu_memory_bytes.unwrap_or_default())
            )],
        )
    } else {
        let mut reasons = vec![format!(
            "RAM {} GiB доступна, но dedicated VRAM не подтверждена или ниже 4 GiB.",
            gib(ram_bytes)
        )];
        if physical_gpus.is_empty() {
            reasons
                .push("Физический GPU не обнаружен; выбран минимальный профиль Lite.".to_owned());
        }
        (HardwareProfile::Lite, reasons)
    };

    let measured = report.cpu_status == DataStatus::Available
        && report.gpu_status == DataStatus::Available
        && !physical_gpus.is_empty()
        && usable_gpu_memory_bytes.is_some();
    let basis = if measured {
        AdviceBasis::Measured
    } else {
        AdviceBasis::Partial
    };
    if !measured {
        reasons.push(
            "Часть аппаратных измерений недоступна; рекомендация консервативна и не является гарантией совместимости."
                .to_owned(),
        );
    }

    HardwareProfileAdvice {
        schema_version: "1.0".to_owned(),
        recommended_profile: Some(recommended_profile),
        basis,
        usable_gpu_memory_bytes,
        physical_gpu_count: physical_gpus.len(),
        software_adapter_count,
        reasons,
    }
}

fn gib(bytes: u64) -> String {
    format!("{:.1}", bytes as f64 / GIB as f64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hardware::{DiskInfo, PhysicalDiskInfo};

    fn report(ram_gib: Option<u64>, gpu_memory_gib: Option<u64>) -> HardwareReport {
        let mut gpus = Vec::new();
        if let Some(memory_gib) = gpu_memory_gib {
            gpus.push(crate::hardware::GpuInfo {
                name: Some("Test Discrete".to_owned()),
                vendor_id: Some(0x10DE),
                device_id: Some(0x249C),
                adapter_ram_bytes: Some(memory_gib * GIB),
                shared_system_memory_bytes: Some(8 * GIB),
                memory_source: Some("DXGI".to_owned()),
                memory_status: DataStatus::Available,
                kind: GpuKind::Discrete,
                driver_version: Some("test".to_owned()),
                source: "DXGI".to_owned(),
            });
        }
        HardwareReport {
            os_name: "Windows 11".to_owned(),
            architecture: "x64".to_owned(),
            cpu: Some("Test CPU".to_owned()),
            cpu_cores: Some(8),
            cpu_logical_threads: Some(16),
            cpu_max_clock_mhz: Some(3200),
            cpu_source: "test".to_owned(),
            cpu_status: DataStatus::Available,
            ram_bytes: ram_gib.map(|value| value * GIB),
            ram_available_bytes: ram_gib.map(|value| value * GIB / 2),
            ram_used_bytes: ram_gib.map(|value| value * GIB / 2),
            ram_source: ram_gib.map(|_| "test".to_owned()),
            ram_status: if ram_gib.is_some() {
                DataStatus::Available
            } else {
                DataStatus::Unavailable
            },
            gpus,
            gpu_source: "test".to_owned(),
            gpu_status: if gpu_memory_gib.is_some() {
                DataStatus::Available
            } else {
                DataStatus::Unavailable
            },
            disks: Vec::<DiskInfo>::new(),
            physical_disks: Vec::<PhysicalDiskInfo>::new(),
            storage_source: "test".to_owned(),
            storage_status: DataStatus::Available,
            detection_warnings: Vec::new(),
        }
    }

    #[test]
    fn performance_requires_measured_ram_and_gpu_memory() {
        let advice = recommend_hardware_profile(&report(Some(32), Some(8)));
        assert_eq!(
            advice.recommended_profile,
            Some(HardwareProfile::Performance)
        );
        assert_eq!(advice.basis, AdviceBasis::Measured);
    }

    #[test]
    fn current_machine_shape_recommends_balanced() {
        let advice = recommend_hardware_profile(&report(Some(24), Some(7)));
        assert_eq!(advice.recommended_profile, Some(HardwareProfile::Balanced));
    }

    #[test]
    fn missing_memory_information_produces_no_recommendation() {
        let advice = recommend_hardware_profile(&report(None, Some(8)));
        assert_eq!(advice.recommended_profile, None);
        assert_eq!(advice.basis, AdviceBasis::Insufficient);
    }

    #[test]
    fn unavailable_gpu_memory_cannot_trigger_balanced_or_performance() {
        let advice = recommend_hardware_profile(&report(Some(64), None));
        assert_eq!(advice.recommended_profile, Some(HardwareProfile::Lite));
        assert_eq!(advice.basis, AdviceBasis::Partial);
    }

    #[test]
    fn profile_names_are_strictly_parsed() {
        for profile in [
            HardwareProfile::Lite,
            HardwareProfile::Balanced,
            HardwareProfile::Performance,
            HardwareProfile::Advanced,
        ] {
            assert_eq!(HardwareProfile::parse(profile.as_str()), Some(profile));
        }
        assert_eq!(HardwareProfile::parse("REVIEWED"), None);
    }

    #[test]
    fn selected_profile_persists_and_can_return_to_automatic_mode() {
        let directory = tempfile::tempdir().expect("temp directory");
        let database = Database::open(&directory.path().join("uaw.db")).expect("database");
        assert_eq!(load_selected_profile(&database).unwrap(), None);
        save_selected_profile(&database, Some(HardwareProfile::Balanced)).unwrap();
        assert_eq!(
            load_selected_profile(&database).unwrap(),
            Some(HardwareProfile::Balanced)
        );
        save_selected_profile(&database, None).unwrap();
        assert_eq!(load_selected_profile(&database).unwrap(), None);
    }

    #[cfg(windows)]
    #[test]
    fn current_windows_hardware_produces_a_bounded_recommendation() {
        let report = crate::hardware::detect_hardware();
        let advice = recommend_hardware_profile(&report);
        assert!(advice.recommended_profile.is_some());
        assert_ne!(advice.recommended_profile, Some(HardwareProfile::Advanced));
        eprintln!("{}", serde_json::to_string_pretty(&advice).unwrap());
    }
}
