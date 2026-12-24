use serde::Serialize;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::ollama_setup::is_listening;
use crate::p1::GenerationRateSample;

/// A lightweight snapshot intended for periodic UI polling. CPU usage is a
/// delta between two calls, so the first sample after startup has no value yet.
#[derive(Debug, Clone, Serialize)]
pub struct SystemLoadSample {
    pub sampled_at_unix_ms: u64,
    pub cpu_percent: Option<f32>,
    pub gpu_percent: Option<f32>,
    pub gpu_status: String,
    pub ram_total_bytes: Option<u64>,
    pub ram_used_bytes: Option<u64>,
    pub ram_available_bytes: Option<u64>,
    pub storage_total_bytes: Option<u64>,
    pub storage_free_bytes: Option<u64>,
    pub logical_cores: u32,
    pub uptime_seconds: u64,
    pub ollama_running: bool,
    pub ollama_endpoint: String,
    pub ollama_status: String,
    pub comfy_endpoint: Option<String>,
    pub comfy_status: String,
    pub comfy_pid: Option<u32>,
    pub active_generations: usize,
    pub tokens_per_second: Option<f64>,
    pub last_generation: Option<GenerationRateSample>,
}

#[derive(Debug, Clone, Default)]
pub struct ServerMonitorInput {
    pub comfy_endpoint: Option<String>,
    pub comfy_status: String,
    pub comfy_pid: Option<u32>,
    pub last_generation: Option<GenerationRateSample>,
}

pub fn sample_system_load(
    storage_root: &Path,
    active_generations: usize,
    servers: ServerMonitorInput,
) -> SystemLoadSample {
    let (ram_total_bytes, ram_used_bytes, ram_available_bytes) = ram_snapshot();
    let (storage_total_bytes, storage_free_bytes) = storage_snapshot(storage_root);
    let (gpu_percent, gpu_status) = gpu_snapshot();
    let ollama_running = is_listening();
    let tokens_per_second = servers
        .last_generation
        .as_ref()
        .map(|sample| sample.tokens_per_second);
    SystemLoadSample {
        sampled_at_unix_ms: now_ms(),
        cpu_percent: cpu_snapshot(),
        gpu_percent,
        gpu_status: gpu_status.to_owned(),
        ram_total_bytes,
        ram_used_bytes,
        ram_available_bytes,
        storage_total_bytes,
        storage_free_bytes,
        logical_cores: std::thread::available_parallelism()
            .map(|value| value.get() as u32)
            .unwrap_or(1),
        uptime_seconds: uptime_seconds(),
        ollama_running,
        ollama_endpoint: format!(
            "http://{}:{}",
            crate::ollama_setup::OLLAMA_HOST,
            crate::ollama_setup::OLLAMA_PORT
        ),
        ollama_status: if ollama_running { "online" } else { "offline" }.to_owned(),
        comfy_endpoint: servers.comfy_endpoint,
        comfy_status: servers.comfy_status,
        comfy_pid: servers.comfy_pid,
        active_generations,
        tokens_per_second,
        last_generation: servers.last_generation,
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(windows)]
mod platform {
    use std::ffi::CStr;
    use std::mem::size_of;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use std::sync::{Mutex, OnceLock};

    use std::collections::HashMap;
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    use windows_sys::Win32::System::Performance::{
        PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW,
        PdhOpenQueryW, PDH_CSTATUS_NEW_DATA, PDH_CSTATUS_VALID_DATA, PDH_FMT_COUNTERVALUE_ITEM_W,
        PDH_FMT_DOUBLE, PDH_MORE_DATA,
    };
    use windows_sys::Win32::System::SystemInformation::GetTickCount64;
    use windows_sys::Win32::System::Threading::GetSystemTimes;

    #[derive(Clone, Copy)]
    struct CpuTimes {
        idle: u64,
        kernel: u64,
        user: u64,
    }

    static PREVIOUS_CPU: OnceLock<Mutex<Option<CpuTimes>>> = OnceLock::new();
    static GPU_STATE: OnceLock<Mutex<GpuState>> = OnceLock::new();

    enum GpuState {
        Uninitialized,
        Unavailable,
        Ready {
            query: isize,
            counter: isize,
            primed: bool,
        },
    }

    impl Drop for GpuState {
        fn drop(&mut self) {
            if let GpuState::Ready { query, .. } = self {
                unsafe {
                    PdhCloseQuery(*query);
                }
            }
        }
    }

    fn filetime_to_u64(value: FILETIME) -> u64 {
        ((value.dwHighDateTime as u64) << 32) | value.dwLowDateTime as u64
    }

    fn read_cpu_times() -> Option<CpuTimes> {
        let mut idle = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let mut kernel = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let mut user = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let ok = unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) };
        (ok != 0).then(|| CpuTimes {
            idle: filetime_to_u64(idle),
            kernel: filetime_to_u64(kernel),
            user: filetime_to_u64(user),
        })
    }

    fn usage_percent(previous: CpuTimes, current: CpuTimes) -> Option<f32> {
        let idle = current.idle.checked_sub(previous.idle)?;
        let kernel = current.kernel.checked_sub(previous.kernel)?;
        let user = current.user.checked_sub(previous.user)?;
        let total = kernel.saturating_add(user);
        if total == 0 {
            return None;
        }
        let busy = total.saturating_sub(idle);
        Some(((busy as f64 / total as f64) * 100.0).clamp(0.0, 100.0) as f32)
    }

    pub(super) fn cpu_snapshot() -> Option<f32> {
        let current = read_cpu_times()?;
        let lock = PREVIOUS_CPU.get_or_init(|| Mutex::new(None));
        let mut previous = lock.lock().ok()?;
        let value = previous.and_then(|old| usage_percent(old, current));
        *previous = Some(current);
        value
    }

    /// Reads the same built-in Windows GPU Engine counters that Task Manager
    /// uses. Instances are first summed per adapter/engine type (one process
    /// contributes several counters), then the busiest engine is reported.
    pub(super) fn gpu_snapshot() -> (Option<f32>, &'static str) {
        let state = GPU_STATE.get_or_init(|| Mutex::new(GpuState::Uninitialized));
        let Ok(mut state) = state.lock() else {
            return (None, "unavailable");
        };
        if matches!(*state, GpuState::Uninitialized) {
            let path: Vec<u16> = "\\GPU Engine(*)\\Utilization Percentage"
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            let mut query = 0isize;
            let mut counter = 0isize;
            let opened = unsafe { PdhOpenQueryW(std::ptr::null(), 0, &mut query) };
            let added = unsafe { PdhAddEnglishCounterW(query, path.as_ptr(), 0, &mut counter) };
            if opened != 0 || added != 0 {
                if opened == 0 {
                    unsafe {
                        PdhCloseQuery(query);
                    }
                }
                *state = GpuState::Unavailable;
                return (None, "unavailable");
            }
            let collected = unsafe { PdhCollectQueryData(query) };
            if collected != 0 {
                unsafe {
                    PdhCloseQuery(query);
                }
                *state = GpuState::Unavailable;
                return (None, "unavailable");
            }
            *state = GpuState::Ready {
                query,
                counter,
                primed: true,
            };
            return (None, "measuring");
        }
        let GpuState::Ready {
            query,
            counter,
            primed,
        } = &mut *state
        else {
            return (None, "unavailable");
        };
        if unsafe { PdhCollectQueryData(*query) } != 0 {
            return (None, "unavailable");
        }
        if !*primed {
            *primed = true;
            return (None, "measuring");
        }
        let mut buffer_size = 0u32;
        let mut item_count = 0u32;
        let status = unsafe {
            PdhGetFormattedCounterArrayW(
                *counter,
                PDH_FMT_DOUBLE,
                &mut buffer_size,
                &mut item_count,
                std::ptr::null_mut(),
            )
        };
        if status != PDH_MORE_DATA || buffer_size == 0 || item_count == 0 {
            return (None, "unavailable");
        }
        let count = (buffer_size as usize + size_of::<PDH_FMT_COUNTERVALUE_ITEM_W>() - 1)
            / size_of::<PDH_FMT_COUNTERVALUE_ITEM_W>();
        let mut buffer: Vec<PDH_FMT_COUNTERVALUE_ITEM_W> =
            vec![unsafe { std::mem::zeroed() }; count];
        let status = unsafe {
            PdhGetFormattedCounterArrayW(
                *counter,
                PDH_FMT_DOUBLE,
                &mut buffer_size,
                &mut item_count,
                buffer.as_mut_ptr(),
            )
        };
        if status != 0 {
            return (None, "unavailable");
        }
        let mut engines: HashMap<String, f32> = HashMap::new();
        for item in buffer.into_iter().take(item_count as usize) {
            if item.szName.is_null() {
                continue;
            }
            let status = item.FmtValue.CStatus;
            if status != PDH_CSTATUS_VALID_DATA && status != PDH_CSTATUS_NEW_DATA {
                continue;
            }
            let value = unsafe { item.FmtValue.Anonymous.doubleValue } as f32;
            if !value.is_finite() || value < 0.0 {
                continue;
            }
            let name = unsafe { CStr::from_ptr(item.szName.cast()) }
                .to_string_lossy()
                .to_string();
            let key = name
                .find("luid_")
                .map(|index| name[index..].to_owned())
                .unwrap_or(name);
            let entry = engines.entry(key).or_default();
            *entry = (*entry + value).min(100.0);
        }
        engines
            .values()
            .copied()
            .reduce(f32::max)
            .map_or((None, "unavailable"), |value| (Some(value), "available"))
    }

    pub(super) fn ram_snapshot() -> (Option<u64>, Option<u64>, Option<u64>) {
        let mut memory = MEMORYSTATUSEX {
            dwLength: size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        if unsafe { GlobalMemoryStatusEx(&mut memory) }.is_err() || memory.ullTotalPhys == 0 {
            return (None, None, None);
        }
        let used = memory.ullTotalPhys.saturating_sub(memory.ullAvailPhys);
        (
            Some(memory.ullTotalPhys),
            Some(used),
            Some(memory.ullAvailPhys),
        )
    }

    pub(super) fn storage_snapshot(path: &Path) -> (Option<u64>, Option<u64>) {
        let wide: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let mut available = 0u64;
        let mut total = 0u64;
        let mut free = 0u64;
        let ok =
            unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut available, &mut total, &mut free) };
        if ok == 0 {
            (None, None)
        } else {
            (Some(total), Some(free))
        }
    }

    pub(super) fn uptime_seconds() -> u64 {
        (unsafe { GetTickCount64() } / 1000) as u64
    }
}

#[cfg(not(windows))]
mod platform {
    use std::path::Path;
    use std::sync::OnceLock;
    use std::time::Instant;

    static STARTED: OnceLock<Instant> = OnceLock::new();

    pub(super) fn cpu_snapshot() -> Option<f32> {
        None
    }
    pub(super) fn gpu_snapshot() -> (Option<f32>, &'static str) {
        (None, "unavailable")
    }
    pub(super) fn ram_snapshot() -> (Option<u64>, Option<u64>, Option<u64>) {
        (None, None, None)
    }
    pub(super) fn storage_snapshot(_path: &Path) -> (Option<u64>, Option<u64>) {
        (None, None)
    }
    pub(super) fn uptime_seconds() -> u64 {
        STARTED.get_or_init(Instant::now).elapsed().as_secs()
    }
}

use platform::{cpu_snapshot, gpu_snapshot, ram_snapshot, storage_snapshot, uptime_seconds};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sample_reports_basic_runtime_information() {
        let dir = tempfile::tempdir().expect("tempdir");
        let first = sample_system_load(dir.path(), 2, ServerMonitorInput::default());
        assert!(first.logical_cores >= 1);
        assert_eq!(first.active_generations, 2);
        assert!(first.sampled_at_unix_ms > 0);
        let second = sample_system_load(dir.path(), 0, ServerMonitorInput::default());
        assert_eq!(second.active_generations, 0);
        for sample in [&first, &second] {
            assert!(matches!(
                sample.gpu_status.as_str(),
                "available" | "measuring" | "unavailable"
            ));
            assert_eq!(
                sample.gpu_status == "available",
                sample.gpu_percent.is_some()
            );
            if let Some(value) = sample.gpu_percent {
                assert!((0.0..=100.0).contains(&value));
            }
        }
        #[cfg(windows)]
        {
            assert!(first.ram_total_bytes.is_some());
            assert!(first.storage_total_bytes.is_some());
            // Между двумя замерами должно пройти хотя бы несколько тиков
            // системного таймера, иначе дельта времён CPU может быть нулевой.
            let mut cpu_measured = second.cpu_percent.is_some();
            for _ in 0..10 {
                if cpu_measured {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(30));
                cpu_measured = sample_system_load(dir.path(), 0, ServerMonitorInput::default())
                    .cpu_percent
                    .is_some();
            }
            assert!(
                cpu_measured,
                "CPU usage should be measured after a short interval"
            );
        }
    }
}
