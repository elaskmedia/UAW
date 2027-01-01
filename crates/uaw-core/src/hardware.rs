use serde::{Deserialize, Deserializer, Serialize};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const GIB: f64 = 1_073_741_824.0;

/// How long a hardware probe result is reused before the system is queried again.
pub const HARDWARE_CACHE_TTL: Duration = Duration::from_secs(300);

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DataStatus {
    Available,
    Partial,
    Unavailable,
}

#[derive(Debug, Clone, Serialize)]
pub struct HardwareReport {
    pub os_name: String,
    pub architecture: String,
    pub cpu: Option<String>,
    pub cpu_cores: Option<u64>,
    pub cpu_logical_threads: Option<u64>,
    pub cpu_max_clock_mhz: Option<u64>,
    pub cpu_source: String,
    pub cpu_status: DataStatus,
    pub ram_bytes: Option<u64>,
    pub ram_available_bytes: Option<u64>,
    pub ram_used_bytes: Option<u64>,
    pub ram_source: Option<String>,
    pub ram_status: DataStatus,
    pub gpus: Vec<GpuInfo>,
    pub gpu_source: String,
    pub gpu_status: DataStatus,
    pub disks: Vec<DiskInfo>,
    pub physical_disks: Vec<PhysicalDiskInfo>,
    pub storage_source: String,
    pub storage_status: DataStatus,
    pub detection_warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct GpuInfo {
    pub name: Option<String>,
    pub vendor_id: Option<u32>,
    pub device_id: Option<u32>,
    pub adapter_ram_bytes: Option<u64>,
    pub shared_system_memory_bytes: Option<u64>,
    pub memory_source: Option<String>,
    pub memory_status: DataStatus,
    pub kind: GpuKind,
    pub driver_version: Option<String>,
    pub source: String,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum GpuKind {
    Integrated,
    Discrete,
    Software,
    Unknown,
}

#[derive(Debug, Clone, Serialize)]
pub struct DiskInfo {
    pub device_id: String,
    pub free_bytes: Option<u64>,
    pub total_bytes: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PhysicalDiskInfo {
    pub device_id: Option<String>,
    pub model: Option<String>,
    pub size_bytes: Option<u64>,
    pub interface_type: Option<String>,
    pub media_type: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct EngineStatus {
    pub id: String,
    pub capability: String,
    pub available: bool,
    pub installed: bool,
    pub executable: Option<String>,
    pub detail: String,
}

#[derive(Default)]
struct HardwareCache {
    report: Option<HardwareReport>,
    captured_at: Option<Instant>,
}

impl HardwareCache {
    fn fresh_report(&self, now: Instant, ttl: Duration) -> Option<HardwareReport> {
        let captured_at = self.captured_at?;
        if now.saturating_duration_since(captured_at) < ttl {
            self.report.clone()
        } else {
            None
        }
    }
}

static HARDWARE_CACHE: Mutex<HardwareCache> = Mutex::new(HardwareCache {
    report: None,
    captured_at: None,
});

fn cached_hardware(
    cache: &Mutex<HardwareCache>,
    ttl: Duration,
    refresh: bool,
    now: Instant,
    probe: impl FnOnce() -> HardwareReport,
) -> HardwareReport {
    // The lock is held while probing, so concurrent callers wait for one PowerShell
    // launch and then receive its result instead of starting their own.
    let mut cache = cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if !refresh {
        if let Some(report) = cache.fresh_report(now, ttl) {
            return report;
        }
    }
    let report = probe();
    cache.report = Some(report.clone());
    cache.captured_at = Some(now);
    report
}

/// Probes the hardware and reuses the last result for [`HARDWARE_CACHE_TTL`].
/// The report contains the free RAM and disk space measured at probe time.
pub fn detect_hardware() -> HardwareReport {
    cached_hardware(
        &HARDWARE_CACHE,
        HARDWARE_CACHE_TTL,
        false,
        Instant::now(),
        detect_hardware_uncached,
    )
}

/// Probes the hardware again, ignoring the cached result. Used for an explicit
/// refresh requested by the user; the fresh result replaces the cached one.
pub fn refresh_hardware() -> HardwareReport {
    cached_hardware(
        &HARDWARE_CACHE,
        HARDWARE_CACHE_TTL,
        true,
        Instant::now(),
        detect_hardware_uncached,
    )
}

fn detect_hardware_uncached() -> HardwareReport {
    #[cfg(windows)]
    {
        detect_windows_hardware()
    }
    #[cfg(not(windows))]
    {
        fallback_hardware(vec![
            "Windows hardware probes are unavailable on this platform".to_owned(),
        ])
    }
}

fn fallback_hardware(warnings: Vec<String>) -> HardwareReport {
    let logical = std::thread::available_parallelism()
        .ok()
        .map(|value| value.get() as u64);
    HardwareReport {
        os_name: std::env::consts::OS.to_owned(),
        architecture: std::env::consts::ARCH.to_owned(),
        cpu: std::env::var("PROCESSOR_IDENTIFIER")
            .ok()
            .filter(|value| !value.trim().is_empty()),
        cpu_cores: None,
        cpu_logical_threads: logical,
        cpu_max_clock_mhz: None,
        cpu_source: "environment".to_owned(),
        cpu_status: if logical.is_some() {
            DataStatus::Partial
        } else {
            DataStatus::Unavailable
        },
        ram_bytes: None,
        ram_available_bytes: None,
        ram_used_bytes: None,
        ram_source: None,
        ram_status: DataStatus::Unavailable,
        gpus: Vec::new(),
        gpu_source: "none".to_owned(),
        gpu_status: DataStatus::Unavailable,
        disks: Vec::new(),
        physical_disks: Vec::new(),
        storage_source: "none".to_owned(),
        storage_status: DataStatus::Unavailable,
        detection_warnings: warnings,
    }
}

pub fn bytes_to_gib(bytes: u64) -> f64 {
    bytes as f64 / GIB
}

fn non_empty_string(value: Option<String>) -> Option<String> {
    value
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty() && !value.eq_ignore_ascii_case("unknown"))
}

fn json_u64(value: &serde_json::Value) -> Option<u64> {
    use serde_json::Value;
    match value {
        Value::Number(number) => number
            .as_u64()
            .or_else(|| number.as_i64().and_then(|value| u64::try_from(value).ok()))
            .or_else(|| {
                number.as_f64().and_then(|value| {
                    (value.is_finite()
                        && value >= 0.0
                        && value.fract() == 0.0
                        && value <= u64::MAX as f64)
                        .then_some(value as u64)
                })
            }),
        Value::String(value) => value.trim().parse::<u64>().ok(),
        _ => None,
    }
}

fn optional_u64<'de, D>(deserializer: D) -> Result<Option<u64>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(value.as_ref().and_then(json_u64))
}

fn optional_string<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(value.and_then(|value| match value {
        serde_json::Value::String(value) => non_empty_string(Some(value)),
        _ => None,
    }))
}

#[cfg(windows)]
mod windows_hardware {
    use super::*;
    use std::io::Read;
    use std::process::{Output, Stdio};
    use std::time::{Duration, Instant};
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, IDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE,
    };
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

    const POWERSHELL_TIMEOUT: Duration = Duration::from_secs(20);

    #[derive(Debug, Default, Deserialize)]
    #[serde(default)]
    pub(super) struct CimSnapshot {
        os: CimClass<OsRecord>,
        cpu: CimClass<CpuRecord>,
        video: CimClass<VideoRecord>,
        disks: CimClass<PhysicalDiskRecord>,
        volumes: CimClass<VolumeRecord>,
    }
    #[derive(Debug, Deserialize)]
    struct CimClass<T> {
        #[serde(default)]
        ok: bool,
        #[serde(default = "empty_items")]
        items: Vec<T>,
        #[serde(default)]
        error: Option<String>,
    }
    fn empty_items<T>() -> Vec<T> {
        Vec::new()
    }
    impl<T> Default for CimClass<T> {
        fn default() -> Self {
            Self {
                ok: false,
                items: Vec::new(),
                error: None,
            }
        }
    }

    impl<T> CimClass<T> {
        fn empty() -> Self {
            Self {
                ok: true,
                items: Vec::new(),
                error: None,
            }
        }
    }

    impl CimSnapshot {
        fn without_data() -> Self {
            Self {
                os: CimClass::empty(),
                cpu: CimClass::empty(),
                video: CimClass::empty(),
                disks: CimClass::empty(),
                volumes: CimClass::empty(),
            }
        }
    }

    #[derive(Debug, Deserialize)]
    struct OsRecord {
        #[serde(rename = "Caption", default, deserialize_with = "optional_string")]
        caption: Option<String>,
        #[serde(
            rename = "OSArchitecture",
            default,
            deserialize_with = "optional_string"
        )]
        architecture: Option<String>,
        #[serde(
            rename = "TotalVisibleMemorySize",
            default,
            deserialize_with = "optional_u64"
        )]
        total_visible_memory_kib: Option<u64>,
    }
    #[derive(Debug, Deserialize)]
    struct CpuRecord {
        #[serde(rename = "Name", default, deserialize_with = "optional_string")]
        name: Option<String>,
        #[serde(rename = "NumberOfCores", default, deserialize_with = "optional_u64")]
        cores: Option<u64>,
        #[serde(
            rename = "NumberOfLogicalProcessors",
            default,
            deserialize_with = "optional_u64"
        )]
        logical_processors: Option<u64>,
        #[serde(rename = "MaxClockSpeed", default, deserialize_with = "optional_u64")]
        max_clock_mhz: Option<u64>,
    }
    #[derive(Debug, Deserialize)]
    struct VideoRecord {
        #[serde(rename = "Name", default, deserialize_with = "optional_string")]
        name: Option<String>,
        #[serde(
            rename = "DriverVersion",
            default,
            deserialize_with = "optional_string"
        )]
        driver_version: Option<String>,
        #[serde(rename = "PNPDeviceID", default, deserialize_with = "optional_string")]
        pnp_device_id: Option<String>,
    }
    #[derive(Debug, Deserialize)]
    struct PhysicalDiskRecord {
        #[serde(rename = "DeviceID", default, deserialize_with = "optional_string")]
        device_id: Option<String>,
        #[serde(rename = "Model", default, deserialize_with = "optional_string")]
        model: Option<String>,
        #[serde(rename = "Size", default, deserialize_with = "optional_u64")]
        size: Option<u64>,
        #[serde(
            rename = "InterfaceType",
            default,
            deserialize_with = "optional_string"
        )]
        interface_type: Option<String>,
        #[serde(rename = "MediaType", default, deserialize_with = "optional_string")]
        media_type: Option<String>,
    }
    #[derive(Debug, Deserialize)]
    struct VolumeRecord {
        #[serde(rename = "DeviceID", default, deserialize_with = "optional_string")]
        device_id: Option<String>,
        #[serde(rename = "FreeSpace", default, deserialize_with = "optional_u64")]
        free_space: Option<u64>,
        #[serde(rename = "Size", default, deserialize_with = "optional_u64")]
        size: Option<u64>,
    }
    #[derive(Debug)]
    pub(super) struct RamProbe {
        total: Option<u64>,
        available: Option<u64>,
        used: Option<u64>,
        source: &'static str,
        error: Option<String>,
    }
    #[derive(Debug, Default)]
    pub(super) struct DxgiProbe {
        adapters: Vec<GpuInfo>,
        error: Option<String>,
    }

    pub(super) fn detect_windows_hardware() -> HardwareReport {
        let cim = match read_cim_snapshot() {
            Ok(snapshot) => Some(snapshot),
            Err(error) => {
                let mut report = assemble_windows_report(
                    Some(CimSnapshot::without_data()),
                    probe_ram(),
                    probe_dxgi(),
                );
                report.detection_warnings.insert(
                    0,
                    format!(
                        "CIM недоступен; CPU, драйверы и накопители могут быть неполными: {error}"
                    ),
                );
                return report;
            }
        };
        assemble_windows_report(cim, probe_ram(), probe_dxgi())
    }

    fn assemble_windows_report(
        cim: Option<CimSnapshot>,
        ram: RamProbe,
        dxgi: DxgiProbe,
    ) -> HardwareReport {
        let mut report = fallback_hardware(Vec::new());
        let cim = cim.unwrap_or_default();

        let os_records = cim_items("Win32_OperatingSystem", &cim.os, &mut report);
        if let Some(os) = os_records.first() {
            if let Some(caption) = &os.caption {
                report.os_name = caption.clone();
            }
            if let Some(architecture) = &os.architecture {
                report.architecture = architecture.clone();
            }
        }
        let cpu_records = cim_items("Win32_Processor", &cim.cpu, &mut report);
        apply_cpu(&mut report, cpu_records);

        if let Some(error) = ram.error {
            report
                .detection_warnings
                .push(format!("GlobalMemoryStatusEx недоступен: {error}"));
            let fallback_total = os_records
                .first()
                .and_then(|os| os.total_visible_memory_kib)
                .and_then(|kib| kib.checked_mul(1024));
            if let Some(total) = fallback_total {
                report.ram_bytes = Some(total);
                report.ram_source = Some("CIM Win32_OperatingSystem".to_owned());
                report.ram_status = DataStatus::Partial;
                report.detection_warnings.push(
                    "Доступная и занятая память недоступны: источник CIM сообщает только общий объём".to_owned()
                );
            }
        } else {
            report.ram_bytes = ram.total;
            report.ram_available_bytes = ram.available;
            report.ram_used_bytes = ram.used;
            report.ram_source = Some(ram.source.to_owned());
            report.ram_status =
                if ram.total.is_some() && ram.available.is_some() && ram.used.is_some() {
                    DataStatus::Available
                } else if ram.total.is_some() {
                    DataStatus::Partial
                } else {
                    DataStatus::Unavailable
                };
        }

        let videos = cim_items("Win32_VideoController", &cim.video, &mut report);
        if let Some(error) = dxgi.error {
            report
                .detection_warnings
                .push(format!("DXGI недоступен: {error}"));
        }
        let mut gpus = dxgi.adapters;
        let dxgi_count = gpus.len();
        merge_gpu_metadata(&mut gpus, videos);
        report.gpus = gpus;
        report.gpu_source = if dxgi_count > 0 && !videos.is_empty() {
            "DXGI + CIM Win32_VideoController".to_owned()
        } else if dxgi_count > 0 {
            "DXGI".to_owned()
        } else if !report.gpus.is_empty() {
            "CIM Win32_VideoController".to_owned()
        } else {
            "none".to_owned()
        };
        report.gpu_status = gpu_status(&report.gpus);

        let physical = cim_items("Win32_DiskDrive", &cim.disks, &mut report);
        report.physical_disks = physical
            .iter()
            .map(|disk| PhysicalDiskInfo {
                device_id: disk.device_id.clone(),
                model: disk.model.clone(),
                size_bytes: disk.size,
                interface_type: disk.interface_type.clone(),
                media_type: disk.media_type.clone(),
            })
            .collect();
        let volumes = cim_items("Win32_LogicalDisk", &cim.volumes, &mut report);
        report.disks = volumes
            .iter()
            .filter_map(|volume| {
                volume.device_id.as_ref().map(|device_id| DiskInfo {
                    device_id: device_id.clone(),
                    free_bytes: volume.free_space,
                    total_bytes: volume.size,
                })
            })
            .collect();
        report.storage_source = if !report.physical_disks.is_empty() && !report.disks.is_empty() {
            "CIM Win32_DiskDrive + Win32_LogicalDisk".to_owned()
        } else if !report.physical_disks.is_empty() {
            "CIM Win32_DiskDrive".to_owned()
        } else if !report.disks.is_empty() {
            "CIM Win32_LogicalDisk".to_owned()
        } else {
            "none".to_owned()
        };
        report.storage_status = if !report.physical_disks.is_empty() && !report.disks.is_empty() {
            DataStatus::Available
        } else if !report.physical_disks.is_empty() || !report.disks.is_empty() {
            DataStatus::Partial
        } else {
            DataStatus::Unavailable
        };
        report
    }

    fn gpu_status(gpus: &[GpuInfo]) -> DataStatus {
        if gpus.is_empty() {
            DataStatus::Unavailable
        } else if gpus
            .iter()
            .all(|gpu| gpu.memory_status == DataStatus::Available)
        {
            DataStatus::Available
        } else {
            DataStatus::Partial
        }
    }

    fn cim_items<'a, T>(
        name: &str,
        class: &'a CimClass<T>,
        report: &mut HardwareReport,
    ) -> &'a [T] {
        if class.ok {
            &class.items
        } else {
            let detail = class
                .error
                .as_deref()
                .map(|error| format!(": {}", error.chars().take(300).collect::<String>()))
                .unwrap_or_default();
            report
                .detection_warnings
                .push(format!("CIM {name} недоступен{detail}"));
            &[]
        }
    }

    fn apply_cpu(report: &mut HardwareReport, records: &[CpuRecord]) {
        report.cpu = records.iter().find_map(|cpu| cpu.name.clone());
        let cores: Vec<_> = records.iter().filter_map(|cpu| cpu.cores).collect();
        let logical: Vec<_> = records
            .iter()
            .filter_map(|cpu| cpu.logical_processors)
            .collect();
        if !cores.is_empty() {
            report.cpu_cores = cores.into_iter().try_fold(0u64, u64::checked_add);
        }
        if !logical.is_empty() {
            report.cpu_logical_threads = logical.into_iter().try_fold(0u64, u64::checked_add);
        }
        report.cpu_max_clock_mhz = records.iter().filter_map(|cpu| cpu.max_clock_mhz).max();
        if report.cpu.is_some()
            || report.cpu_cores.is_some()
            || report.cpu_logical_threads.is_some()
        {
            report.cpu_source = "CIM Win32_Processor".to_owned();
        }
        report.cpu_status = if report.cpu.is_some()
            && report.cpu_cores.is_some()
            && report.cpu_logical_threads.is_some()
        {
            DataStatus::Available
        } else if report.cpu.is_some()
            || report.cpu_cores.is_some()
            || report.cpu_logical_threads.is_some()
        {
            DataStatus::Partial
        } else {
            DataStatus::Unavailable
        };
    }

    fn probe_ram() -> RamProbe {
        let mut memory = MEMORYSTATUSEX {
            dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        match unsafe { GlobalMemoryStatusEx(&mut memory) } {
            Ok(()) if memory.ullTotalPhys > 0 => RamProbe {
                total: Some(memory.ullTotalPhys),
                available: Some(memory.ullAvailPhys),
                used: Some(memory.ullTotalPhys.saturating_sub(memory.ullAvailPhys)),
                source: "GlobalMemoryStatusEx",
                error: None,
            },
            Ok(()) => RamProbe {
                total: None,
                available: None,
                used: None,
                source: "GlobalMemoryStatusEx",
                error: Some("API вернул нулевой общий объём памяти".to_owned()),
            },
            Err(error) => RamProbe {
                total: None,
                available: None,
                used: None,
                source: "GlobalMemoryStatusEx",
                error: Some(error.to_string()),
            },
        }
    }

    fn probe_dxgi() -> DxgiProbe {
        let factory: IDXGIFactory1 = match unsafe { CreateDXGIFactory1() } {
            Ok(factory) => factory,
            Err(error) => {
                return DxgiProbe {
                    adapters: Vec::new(),
                    error: Some(error.to_string()),
                }
            }
        };
        let mut adapters = Vec::new();
        let mut error = None;
        for index in 0..64u32 {
            let adapter = match unsafe { factory.EnumAdapters1(index) } {
                Ok(adapter) => adapter,
                Err(adapter_error) => {
                    if adapter_error.code().0 != 0x887A_0002u32 as i32 {
                        error = Some(format!("перечисление адаптера {index}: {adapter_error}"));
                    }
                    break;
                }
            };
            match unsafe { adapter.GetDesc1() } {
                Ok(description) => {
                    let name = String::from_utf16_lossy(&description.Description)
                        .trim_end_matches('\0')
                        .trim()
                        .to_owned();
                    let dedicated = description.DedicatedVideoMemory as u64;
                    let shared = description.SharedSystemMemory as u64;
                    let software = ((description.Flags as i32) & DXGI_ADAPTER_FLAG_SOFTWARE.0) != 0;
                    adapters.push(GpuInfo {
                        name: non_empty_string(Some(name)),
                        vendor_id: Some(description.VendorId),
                        device_id: Some(description.DeviceId),
                        adapter_ram_bytes: Some(dedicated),
                        shared_system_memory_bytes: Some(shared),
                        memory_source: Some("DXGI".to_owned()),
                        memory_status: DataStatus::Available,
                        kind: classify_gpu(
                            software,
                            Some(description.VendorId),
                            Some(description.DeviceId),
                        ),
                        driver_version: None,
                        source: "DXGI".to_owned(),
                    });
                }
                Err(description_error) => {
                    adapters.push(GpuInfo {
                        name: None,
                        vendor_id: None,
                        device_id: None,
                        adapter_ram_bytes: None,
                        shared_system_memory_bytes: None,
                        memory_source: None,
                        memory_status: DataStatus::Unavailable,
                        kind: GpuKind::Unknown,
                        driver_version: None,
                        source: "DXGI".to_owned(),
                    });
                    error = Some(format!(
                        "GetDesc1 для адаптера {index}: {description_error}"
                    ));
                }
            }
        }
        DxgiProbe { adapters, error }
    }

    /// DXGI's software flag is authoritative. Physical classification uses a small,
    /// reviewable PCI identity table; memory size deliberately does not decide type.
    pub(super) fn classify_gpu(
        software: bool,
        vendor_id: Option<u32>,
        device_id: Option<u32>,
    ) -> GpuKind {
        if software {
            return GpuKind::Software;
        }
        match (vendor_id, device_id) {
            // Microsoft Basic Render Driver, also if a driver omits the software flag.
            (Some(0x1414), Some(0x008C)) => GpuKind::Software,
            // Ryzen 7 5800HS / Cezanne Vega integrated graphics (PCI 1002:1638).
            (Some(0x1002), Some(0x1638)) => GpuKind::Integrated,
            // NVIDIA GA104M mobile RTX 3080 / 3080 Ti (PCI 10DE:249C).
            (Some(0x10DE), Some(0x249C)) => GpuKind::Discrete,
            _ => GpuKind::Unknown,
        }
    }

    fn merge_gpu_metadata(gpus: &mut Vec<GpuInfo>, videos: &[VideoRecord]) {
        let mut matched = vec![false; gpus.len()];
        for video in videos {
            let (vendor, device) = video
                .pnp_device_id
                .as_deref()
                .map(ids_from_pnp)
                .unwrap_or((None, None));
            let candidate = gpus
                .iter()
                .enumerate()
                .find(|(index, gpu)| {
                    !matched[*index]
                        && match (vendor, device, gpu.vendor_id, gpu.device_id) {
                            (Some(ev), Some(ed), Some(av), Some(ad)) => ev == av && ed == ad,
                            _ => names_match(video.name.as_deref(), gpu.name.as_deref()),
                        }
                })
                .map(|(index, _)| index);
            if let Some(index) = candidate {
                matched[index] = true;
                let gpu = &mut gpus[index];
                let mut enriched = false;
                if gpu.name.is_none() {
                    gpu.name = video.name.clone();
                    enriched = gpu.name.is_some();
                }
                if gpu.driver_version.is_none() {
                    gpu.driver_version = video.driver_version.clone();
                    enriched |= gpu.driver_version.is_some();
                }
                if enriched {
                    gpu.source = "DXGI + CIM Win32_VideoController".to_owned();
                }
                continue;
            }
            gpus.push(GpuInfo {
                name: video.name.clone(),
                vendor_id: vendor,
                device_id: device,
                adapter_ram_bytes: None,
                shared_system_memory_bytes: None,
                memory_source: None,
                memory_status: DataStatus::Unavailable,
                kind: GpuKind::Unknown,
                driver_version: video.driver_version.clone(),
                source: "CIM Win32_VideoController".to_owned(),
            });
            matched.push(false);
        }
    }

    fn names_match(left: Option<&str>, right: Option<&str>) -> bool {
        let normalize = |value: &str| {
            value
                .chars()
                .filter(|character| character.is_ascii_alphanumeric())
                .flat_map(char::to_lowercase)
                .collect::<String>()
        };
        match (left, right) {
            (Some(left), Some(right)) => {
                let (left, right) = (normalize(left), normalize(right));
                !left.is_empty()
                    && (left == right || left.contains(&right) || right.contains(&left))
            }
            _ => false,
        }
    }

    fn ids_from_pnp(value: &str) -> (Option<u32>, Option<u32>) {
        let find = |prefix: &str| {
            value.split('&').find_map(|part| {
                part.strip_prefix(prefix)
                    .and_then(|number| u32::from_str_radix(number, 16).ok())
            })
        };
        (find("VEN_"), find("DEV_"))
    }

    fn read_cim_snapshot() -> Result<CimSnapshot, String> {
        let script = r#"
[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
$ErrorActionPreference = 'Continue'
function Read-UawCim([string]$ClassName, [string]$Filter = '') {
  try {
    $items = if ($Filter) {
      @(Get-CimInstance -ClassName $ClassName -Filter $Filter -ErrorAction Stop)
    } else {
      @(Get-CimInstance -ClassName $ClassName -ErrorAction Stop)
    }
    [pscustomobject]@{ ok = $true; items = @($items); error = $null }
  } catch {
    [pscustomobject]@{ ok = $false; items = @(); error = $_.Exception.Message }
  }
}
[pscustomobject]@{
  os = Read-UawCim 'Win32_OperatingSystem'
  cpu = Read-UawCim 'Win32_Processor'
  video = Read-UawCim 'Win32_VideoController'
  disks = Read-UawCim 'Win32_DiskDrive'
  volumes = Read-UawCim 'Win32_LogicalDisk' 'DriveType=3'
} | ConvertTo-Json -Depth 7 -Compress
"#;
        let output = run_command_with_timeout(
            Command::new("powershell.exe").args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                script,
            ]),
            POWERSHELL_TIMEOUT,
        )?;
        if !output.status.success() {
            return Err(String::from_utf8_lossy(&output.stderr)
                .chars()
                .take(500)
                .collect());
        }
        serde_json::from_slice(&output.stdout)
            .map_err(|error| format!("некорректный JSON CIM: {error}"))
    }

    fn run_command_with_timeout(
        command: &mut Command,
        timeout: Duration,
    ) -> Result<Output, String> {
        crate::process::hide_console_window(command);
        let mut child = command
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| format!("не удалось запустить PowerShell: {error}"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "не удалось захватить stdout PowerShell".to_owned())?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| "не удалось захватить stderr PowerShell".to_owned())?;
        let stdout_reader = std::thread::spawn(move || read_all(stdout));
        let stderr_reader = std::thread::spawn(move || read_all(stderr));
        let started = Instant::now();
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if started.elapsed() < timeout => {
                    std::thread::sleep(Duration::from_millis(25))
                }
                Ok(None) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = stdout_reader.join();
                    let _ = stderr_reader.join();
                    return Err(format!(
                        "CIM-запрос превысил таймаут {} секунд",
                        timeout.as_secs()
                    ));
                }
                Err(error) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("ошибка ожидания PowerShell: {error}"));
                }
            }
        };
        let stdout = stdout_reader
            .join()
            .map_err(|_| "поток чтения stdout завершился с ошибкой".to_owned())??;
        let stderr = stderr_reader
            .join()
            .map_err(|_| "поток чтения stderr завершился с ошибкой".to_owned())??;
        Ok(Output {
            status,
            stdout,
            stderr,
        })
    }

    fn read_all(mut reader: impl Read) -> Result<Vec<u8>, String> {
        let mut bytes = Vec::new();
        reader
            .read_to_end(&mut bytes)
            .map_err(|error| error.to_string())?;
        Ok(bytes)
    }

    #[cfg(test)]
    pub(super) fn parse_cim_snapshot_for_test(
        value: &serde_json::Value,
    ) -> Result<CimSnapshot, String> {
        serde_json::from_value(value.clone()).map_err(|error| error.to_string())
    }
    #[cfg(test)]
    pub(super) fn assemble_for_test(
        cim: Option<CimSnapshot>,
        ram: RamProbe,
        dxgi: DxgiProbe,
    ) -> HardwareReport {
        assemble_windows_report(cim, ram, dxgi)
    }
    #[cfg(test)]
    pub(super) fn successful_ram_for_test() -> RamProbe {
        RamProbe {
            total: Some(24 * 1024 * 1024 * 1024),
            available: Some(10 * 1024 * 1024 * 1024),
            used: Some(14 * 1024 * 1024 * 1024),
            source: "GlobalMemoryStatusEx",
            error: None,
        }
    }
    #[cfg(test)]
    pub(super) fn failed_dxgi_for_test() -> DxgiProbe {
        DxgiProbe {
            adapters: Vec::new(),
            error: Some("DXGI test failure".to_owned()),
        }
    }
    #[cfg(test)]
    pub(super) fn gpu_for_test(
        name: &str,
        memory: Option<u64>,
        vendor_id: u32,
        device_id: u32,
    ) -> GpuInfo {
        GpuInfo {
            name: Some(name.to_owned()),
            vendor_id: Some(vendor_id),
            device_id: Some(device_id),
            adapter_ram_bytes: memory,
            shared_system_memory_bytes: Some(4 * 1024 * 1024 * 1024),
            memory_source: memory.map(|_| "DXGI".to_owned()),
            memory_status: if memory.is_some() {
                DataStatus::Available
            } else {
                DataStatus::Unavailable
            },
            kind: classify_gpu(false, Some(vendor_id), Some(device_id)),
            driver_version: None,
            source: "DXGI".to_owned(),
        }
    }
    #[cfg(test)]
    pub(super) fn dxgi_with_for_test(adapters: Vec<GpuInfo>) -> DxgiProbe {
        DxgiProbe {
            adapters,
            error: None,
        }
    }
}

#[cfg(windows)]
use windows_hardware::detect_windows_hardware;

pub fn detect_engines(comfyui_url: Option<&str>) -> Vec<EngineStatus> {
    detect_engines_with_root(None, comfyui_url)
}

/// Как `detect_engines`, но дополнительно ищет движки, установленные UAW
/// в `<storage_root>/engines/<id>`.
pub fn detect_engines_with_root(
    storage_root: Option<&Path>,
    comfyui_url: Option<&str>,
) -> Vec<EngineStatus> {
    let mut result = vec![
        executable_status(
            "ffmpeg",
            Some("ffmpeg"),
            storage_root,
            "audio/video",
            &["ffmpeg.exe"],
        ),
        executable_status(
            "blender",
            Some("blender"),
            storage_root,
            "3d",
            &["blender.exe"],
        ),
        executable_status(
            "freecad",
            Some("freecad"),
            storage_root,
            "cad",
            &["FreeCADCmd.exe", "freecadcmd.exe"],
        ),
        executable_status("python", None, storage_root, "runtime", &["python.exe"]),
        executable_status("node", None, storage_root, "browser", &["node.exe"]),
    ];
    let managed_comfy = storage_root.and_then(|root| {
        let python = find_managed_engine(root, "comfyui", &["python.exe", "python"])?;
        find_managed_engine(root, "comfyui", &["main.py"])?;
        Some(python)
    });
    let configured_url = comfyui_url.map(str::trim).filter(|value| !value.is_empty());
    let comfy_installed = managed_comfy.is_some();
    result.push(EngineStatus {
        id: "comfyui".into(),
        capability: "image".into(),
        available: comfy_installed || configured_url.is_some(),
        installed: comfy_installed,
        executable: managed_comfy
            .as_ref()
            .map(|path| path.to_string_lossy().to_string()),
        detail: if comfy_installed {
            "Портативная сборка найдена; запуском и проверкой управляет UAW".into()
        } else if let Some(url) = configured_url {
            format!("Настроен endpoint {url}; локальная сборка не установлена")
        } else {
            "ComfyUI не установлен; установите портативную сборку в Setup Center".into()
        },
    });
    result
}

fn executable_status(
    id: &str,
    component: Option<&str>,
    storage_root: Option<&Path>,
    capability: &str,
    names: &[&str],
) -> EngineStatus {
    let managed = match (storage_root, component) {
        (Some(root), Some(component_id)) => find_managed_engine(root, component_id, names),
        _ => None,
    };
    let installed = managed.is_some();
    let found = managed.or_else(|| find_in_path(names));
    EngineStatus {
        id: id.to_owned(),
        capability: capability.to_owned(),
        available: found.is_some(),
        installed,
        executable: found
            .as_ref()
            .map(|path| path.to_string_lossy().to_string()),
        detail: found
            .map(|path| format!("Найден исполняемый файл: {}", path.display()))
            .unwrap_or_else(|| {
                "Не найден в PATH; адаптер вернёт понятную ошибку доступности".to_owned()
            }),
    }
}

pub fn find_in_path(names: &[&str]) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for directory in std::env::split_paths(&path) {
        for name in names {
            let candidate = directory.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Ищет исполняемый файл движка, установленного UAW в
/// `<storage_root>/engines/<component>/...` (глубина до 5 уровней).
pub fn find_managed_engine(
    storage_root: &Path,
    component: &str,
    names: &[&str],
) -> Option<PathBuf> {
    fn walk(dir: &Path, names: &[&str], depth: usize) -> Option<PathBuf> {
        if depth == 0 {
            return None;
        }
        let entries = std::fs::read_dir(dir).ok()?;
        let mut subdirs = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file() {
                if let Some(file_name) = path.file_name().and_then(|value| value.to_str()) {
                    if names
                        .iter()
                        .any(|name| name.eq_ignore_ascii_case(file_name))
                    {
                        return Some(path);
                    }
                }
            } else if path.is_dir() {
                subdirs.push(path);
            }
        }
        subdirs.sort();
        for subdir in subdirs {
            if let Some(found) = walk(&subdir, names, depth - 1) {
                return Some(found);
            }
        }
        None
    }
    walk(&storage_root.join("engines").join(component), names, 5)
}

pub fn resolve_executable(path: &Path) -> Result<PathBuf, String> {
    if path.is_absolute() && path.is_file() {
        return Ok(path.to_owned());
    }
    Err("engine executable must be an existing absolute file".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_to_gib_uses_binary_gibibytes() {
        assert_eq!(bytes_to_gib(0), 0.0);
        assert_eq!(bytes_to_gib(1024 * 1024 * 1024), 1.0);
        assert!((bytes_to_gib(24 * 1024 * 1024 * 1024) - 24.0).abs() < f64::EPSILON);
    }

    #[cfg(windows)]
    #[test]
    fn unavailable_cim_and_dxgi_do_not_clear_windows_memory() {
        let report = windows_hardware::assemble_for_test(
            None,
            windows_hardware::successful_ram_for_test(),
            windows_hardware::failed_dxgi_for_test(),
        );
        assert_eq!(report.ram_status, DataStatus::Available);
        assert_eq!(report.ram_bytes, Some(24 * 1024 * 1024 * 1024));
        assert_eq!(report.gpu_status, DataStatus::Unavailable);
    }

    #[test]
    fn numeric_parser_handles_nulls_strings_invalid_and_non_integer_values() {
        use serde_json::json;
        assert_eq!(json_u64(&json!(null)), None);
        assert_eq!(json_u64(&json!("")), None);
        assert_eq!(json_u64(&json!("not-a-number")), None);
        assert_eq!(json_u64(&json!(-1)), None);
        assert_eq!(json_u64(&json!(1.5)), None);
        assert_eq!(json_u64(&json!("4096")), Some(4096));
        assert_eq!(json_u64(&json!(4096)), Some(4096));
        assert_eq!(json_u64(&json!(4096.0)), Some(4096));
    }

    #[test]
    fn fallback_report_is_honest_and_engine_detection_never_claims_missing_tools() {
        let report = fallback_hardware(vec!["test".into()]);
        assert_eq!(report.detection_warnings.len(), 1);
        assert_eq!(report.ram_status, DataStatus::Unavailable);
        assert_eq!(report.ram_bytes, None);
        for engine in detect_engines(None) {
            if !engine.available {
                assert!(
                    engine.detail.contains("Не найден")
                        || engine.detail.contains("не настроен")
                        || engine.detail.contains("не установлен")
                );
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_probe_reports_measured_memory_without_error_sentinels() {
        let report = detect_hardware();
        eprintln!(
            "{}",
            serde_json::to_string_pretty(&report).expect("report should serialize")
        );
        assert_eq!(report.ram_status, DataStatus::Available);
        assert!(report.ram_bytes.unwrap_or_default() > 0);
        assert!(report.ram_available_bytes.is_some());
        assert!(report.ram_used_bytes.is_some());
    }

    #[cfg(windows)]
    #[test]
    fn cim_parser_accepts_null_blank_string_numbers_and_partial_gpu_data() {
        use serde_json::json;
        let snapshot = windows_hardware::parse_cim_snapshot_for_test(&json!({
            "os": {"ok": true, "items": [{"Caption": "Windows 11", "OSArchitecture": "64-bit", "TotalVisibleMemorySize": "24543572"}], "error": null},
            "cpu": {"ok": true, "items": [{"Name": "AMD Ryzen 7 5800HS", "NumberOfCores": "8", "NumberOfLogicalProcessors": 16, "MaxClockSpeed": null}], "error": null},
            "video": {"ok": true, "items": [{"Name": "AMD Radeon(TM) Graphics", "DriverVersion": "31.0.12028.9001", "PNPDeviceID": "PCI\\VEN_1002&DEV_1638&SUBSYS_1234&REV_C1"}, {"Name": "", "DriverVersion": null, "PNPDeviceID": null}], "error": null},
            "disks": {"ok": true, "items": [{"DeviceID": "\\\\.\\PHYSICALDRIVE0", "Model": "Test NVMe", "Size": "1024209543168", "InterfaceType": "SCSI", "MediaType": "Fixed hard disk media"}], "error": null},
            "volumes": {"ok": true, "items": [{"DeviceID": "C:", "FreeSpace": 123, "Size": "invalid"}], "error": null}
        })).expect("snapshot should parse");
        let report = windows_hardware::assemble_for_test(
            Some(snapshot),
            windows_hardware::successful_ram_for_test(),
            windows_hardware::failed_dxgi_for_test(),
        );
        assert_eq!(report.cpu.as_deref(), Some("AMD Ryzen 7 5800HS"));
        assert_eq!(report.cpu_cores, Some(8));
        assert_eq!(report.cpu_logical_threads, Some(16));
        assert_eq!(report.cpu_max_clock_mhz, None);
        assert_eq!(report.ram_bytes, Some(24 * 1024 * 1024 * 1024));
        assert_eq!(report.ram_status, DataStatus::Available);
        assert_eq!(report.gpus.len(), 2);
        assert_eq!(
            report.gpus[0].driver_version.as_deref(),
            Some("31.0.12028.9001")
        );
        assert_eq!(report.gpus[0].adapter_ram_bytes, None);
        assert_eq!(report.disks[0].free_bytes, Some(123));
        assert_eq!(report.disks[0].total_bytes, None);
    }

    #[cfg(windows)]
    #[test]
    fn gpu_failure_does_not_clear_ram_and_missing_vram_is_not_missing_gpu() {
        let cim = windows_hardware::parse_cim_snapshot_for_test(&serde_json::json!({
            "video": {"ok": false, "items": [], "error": "CIM failed"}
        }))
        .expect("snapshot should parse");
        let report = windows_hardware::assemble_for_test(
            Some(cim),
            windows_hardware::successful_ram_for_test(),
            windows_hardware::dxgi_with_for_test(vec![windows_hardware::gpu_for_test(
                "AMD Radeon",
                None,
                0x1002,
                0x1638,
            )]),
        );
        assert_eq!(report.ram_bytes, Some(24 * 1024 * 1024 * 1024));
        assert_eq!(report.ram_status, DataStatus::Available);
        assert_eq!(report.gpus.len(), 1);
        assert_eq!(report.gpus[0].memory_status, DataStatus::Unavailable);
        assert_eq!(report.gpu_status, DataStatus::Partial);
    }

    #[cfg(windows)]
    #[test]
    fn two_gpu_adapters_remain_separate() {
        let gpus = vec![
            windows_hardware::gpu_for_test("AMD Radeon", Some(512 * 1024 * 1024), 0x1002, 0x1638),
            windows_hardware::gpu_for_test(
                "NVIDIA RTX",
                Some(16 * 1024 * 1024 * 1024),
                0x10DE,
                0x249C,
            ),
        ];
        let report = windows_hardware::assemble_for_test(
            None,
            windows_hardware::successful_ram_for_test(),
            windows_hardware::dxgi_with_for_test(gpus),
        );
        assert_eq!(report.gpus.len(), 2);
        assert_eq!(report.gpus[0].name.as_deref(), Some("AMD Radeon"));
        assert_eq!(report.gpus[1].name.as_deref(), Some("NVIDIA RTX"));
    }

    #[cfg(windows)]
    #[test]
    fn gpu_classification_uses_pci_identities_not_vram() {
        use windows_hardware::classify_gpu;

        assert_eq!(
            classify_gpu(false, Some(0x1002), Some(0x1638)),
            GpuKind::Integrated
        );
        assert_eq!(
            classify_gpu(false, Some(0x10DE), Some(0x249C)),
            GpuKind::Discrete
        );
        assert_eq!(
            classify_gpu(false, Some(0x1414), Some(0x008C)),
            GpuKind::Software
        );
        assert_eq!(
            classify_gpu(true, Some(0x1414), Some(0x008C)),
            GpuKind::Software
        );
        assert_eq!(classify_gpu(false, None, None), GpuKind::Unknown);
    }

    #[cfg(windows)]
    #[test]
    fn unknown_and_incomplete_device_ids_stay_unknown_even_with_large_vram() {
        let report = windows_hardware::assemble_for_test(
            None,
            windows_hardware::successful_ram_for_test(),
            windows_hardware::dxgi_with_for_test(vec![
                windows_hardware::gpu_for_test(
                    "Unknown Future GPU",
                    Some(16 * 1024 * 1024 * 1024),
                    0xDEAD,
                    0xBEEF,
                ),
                windows_hardware::gpu_for_test(
                    "Missing Device ID",
                    Some(8 * 1024 * 1024 * 1024),
                    0x1002,
                    0,
                ),
            ]),
        );
        assert_eq!(report.gpus.len(), 2);
        assert!(report.gpus.iter().all(|gpu| gpu.kind == GpuKind::Unknown));
    }

    #[test]
    fn hardware_probe_is_cached_for_the_ttl_and_explicit_refresh_bypasses_it() {
        use std::cell::Cell;

        fn probe_report(label: &str) -> HardwareReport {
            let mut report = fallback_hardware(Vec::new());
            report.os_name = label.to_owned();
            report
        }

        let cache = Mutex::new(HardwareCache::default());
        let ttl = Duration::from_secs(300);
        let t0 = Instant::now();
        let probes = Cell::new(0);
        let probe = |label: &str| {
            probes.set(probes.get() + 1);
            probe_report(label)
        };

        let first = cached_hardware(&cache, ttl, false, t0, || probe("first"));
        let reused = cached_hardware(&cache, ttl, false, t0 + Duration::from_secs(299), || {
            probe("second")
        });
        assert_eq!(probes.get(), 1);
        assert_eq!(first.os_name, "first");
        assert_eq!(reused.os_name, "first");

        let expired = cached_hardware(&cache, ttl, false, t0 + Duration::from_secs(300), || {
            probe("third")
        });
        assert_eq!(probes.get(), 2);
        assert_eq!(expired.os_name, "third");

        let refreshed = cached_hardware(&cache, ttl, true, t0 + Duration::from_secs(301), || {
            probe("fourth")
        });
        assert_eq!(probes.get(), 3);
        assert_eq!(refreshed.os_name, "fourth");

        let reused_after_refresh =
            cached_hardware(&cache, ttl, false, t0 + Duration::from_secs(302), || {
                probe("fifth")
            });
        assert_eq!(probes.get(), 3);
        assert_eq!(reused_after_refresh.os_name, "fourth");
    }
}
