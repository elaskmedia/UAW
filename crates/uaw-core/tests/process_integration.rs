use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};
use tempfile::tempdir;
use uaw_core::process::{ManagedProcess, ProcessSpec, SandboxPolicy};

fn python() -> PathBuf {
    std::env::var_os("UAW_PYTHON_EXECUTABLE")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .parent()
                .unwrap()
                .parent()
                .unwrap()
                .join(".venv/Scripts/python.exe")
        })
}

fn base_spec(script: &str) -> ProcessSpec {
    let mut env = BTreeMap::new();
    for key in ["SYSTEMROOT", "WINDIR", "TEMP", "TMP", "COMSPEC", "PATHEXT"] {
        if let Some(value) = std::env::var_os(key) {
            env.insert(key.to_owned(), value.to_string_lossy().into_owned());
        }
    }
    let system_root = env
        .get("SYSTEMROOT")
        .cloned()
        .unwrap_or_else(|| "C:\\Windows".to_owned());
    let python_dir = python().parent().unwrap().to_path_buf();
    env.insert(
        "PATH".to_owned(),
        format!("{};{system_root}\\System32", python_dir.display()),
    );
    env.insert("PYTHONUTF8".to_owned(), "1".to_owned());
    ProcessSpec {
        program: python(),
        args: vec!["-B".to_owned(), "-c".to_owned(), script.to_owned()],
        cwd: std::env::current_dir().unwrap(),
        env,
        sandbox: SandboxPolicy::Inherit,
    }
}

#[test]
fn process_manager_detects_abnormal_exit_code() {
    let process = ManagedProcess::spawn(&base_spec(
        "import time; time.sleep(0.5); raise SystemExit(7)",
    ))
    .unwrap();
    let status = process
        .wait_timeout(Duration::from_secs(5))
        .unwrap()
        .unwrap();
    assert_eq!(status.code(), Some(7));
}

#[test]
fn terminating_job_object_removes_child_process_tree() {
    let directory = tempdir().unwrap();
    let pid_file = directory.path().join("child.pid");
    let script = "import os,pathlib,subprocess,sys,time; p=subprocess.Popen([sys.executable,'-c','import time;time.sleep(60)'],close_fds=True,stdin=subprocess.DEVNULL,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL); pathlib.Path(os.environ['UAW_TEST_PID_FILE']).write_text(str(p.pid)); time.sleep(60)";
    let mut spec = base_spec(script);
    spec.env.insert(
        "UAW_TEST_PID_FILE".to_owned(),
        pid_file.to_string_lossy().into_owned(),
    );
    let process = ManagedProcess::spawn(&spec).unwrap();
    let started = Instant::now();
    while !pid_file.exists() && started.elapsed() < Duration::from_secs(5) {
        thread::sleep(Duration::from_millis(20));
    }
    let child_pid: u32 = fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(process_is_alive(child_pid));
    process.terminate_tree().unwrap();
    let started = Instant::now();
    while process_is_alive(child_pid) && started.elapsed() < Duration::from_secs(3) {
        thread::sleep(Duration::from_millis(20));
    }
    assert!(!process_is_alive(child_pid));
    assert_eq!(
        process.try_wait().unwrap().and_then(|status| status.code()),
        Some(1)
    );
}

#[cfg(windows)]
fn process_is_alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            false
        } else {
            CloseHandle(handle);
            true
        }
    }
}

#[cfg(not(windows))]
fn process_is_alive(_pid: u32) -> bool {
    false
}
