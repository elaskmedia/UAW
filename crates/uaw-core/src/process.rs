use std::collections::BTreeMap;
use std::io::{self, Read};
use std::path::PathBuf;
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct ProcessSpec {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub env: BTreeMap<String, String>,
}

pub struct ProcessOutput {
    pub status: Option<ExitStatus>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub timed_out: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProcessState {
    Running,
    Exited(Option<i32>),
    Failed(String),
}

pub struct ManagedProcess {
    child: Mutex<Child>,
    job: Option<JobHandle>,
    pid: u32,
}

/// A kill-on-close Windows Job Object that can be attached to an already spawned
/// helper process. It controls process-tree lifetime and is not a security sandbox.
pub struct ProcessJob {
    handle: JobHandle,
}

impl ProcessJob {
    pub fn attach(pid: u32) -> io::Result<Self> {
        Ok(Self {
            handle: JobHandle::attach(pid)?,
        })
    }

    pub fn terminate(&self) -> io::Result<()> {
        self.handle.terminate()
    }
}

impl ManagedProcess {
    pub fn spawn(spec: &ProcessSpec) -> io::Result<Self> {
        let mut command = Command::new(&spec.program);
        command
            .args(&spec.args)
            .current_dir(&spec.cwd)
            .env_clear()
            .envs(&spec.env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = command.spawn()?;
        let pid = child.id();
        let job = match JobHandle::attach(pid) {
            Ok(job) => Some(job),
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(io::Error::new(
                    error.kind(),
                    format!("failed to assign managed process to a Windows Job Object: {error}"),
                ));
            }
        };
        Ok(Self {
            child: Mutex::new(child),
            job,
            pid,
        })
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn take_stdin(&mut self) -> Option<ChildStdin> {
        self.child.get_mut().ok()?.stdin.take()
    }

    pub fn take_stdout(&mut self) -> Option<ChildStdout> {
        self.child.get_mut().ok()?.stdout.take()
    }

    pub fn take_stderr(&mut self) -> Option<ChildStderr> {
        self.child.get_mut().ok()?.stderr.take()
    }

    pub fn try_wait(&self) -> io::Result<Option<ExitStatus>> {
        self.child.lock().expect("process lock poisoned").try_wait()
    }

    pub fn wait_timeout(&self, timeout: Duration) -> io::Result<Option<ExitStatus>> {
        let started = Instant::now();
        loop {
            if let Some(status) = self.try_wait()? {
                return Ok(Some(status));
            }
            if started.elapsed() >= timeout {
                return Ok(None);
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    pub fn terminate_tree(&self) -> io::Result<()> {
        if let Some(job) = &self.job {
            job.terminate()?;
        } else {
            self.child.lock().expect("process lock poisoned").kill()?;
        }
        let _ = self.wait_timeout(Duration::from_secs(2))?;
        Ok(())
    }
}

/// Runs a bounded helper process, drains both output pipes concurrently, and
/// terminates its complete Windows Job Object if the deadline expires.
pub fn run_bounded(
    spec: &ProcessSpec,
    timeout: Duration,
    output_limit: usize,
) -> io::Result<ProcessOutput> {
    let mut process = ManagedProcess::spawn(spec)?;
    drop(process.take_stdin());
    let stdout = process
        .take_stdout()
        .ok_or_else(|| io::Error::other("managed process stdout unavailable"))?;
    let stderr = process
        .take_stderr()
        .ok_or_else(|| io::Error::other("managed process stderr unavailable"))?;
    let stdout_reader = thread::spawn(move || read_bounded(stdout, output_limit));
    let stderr_reader = thread::spawn(move || read_bounded(stderr, output_limit));
    let mut status = process.wait_timeout(timeout)?;
    let timed_out = status.is_none();
    if timed_out {
        let _ = process.terminate_tree();
        status = process.wait_timeout(Duration::from_secs(2))?;
    }
    let stdout = join_reader(stdout_reader)?;
    let stderr = join_reader(stderr_reader)?;
    Ok(ProcessOutput {
        status,
        stdout,
        stderr,
        timed_out,
    })
}

/// Environment inherited by helper engines. It deliberately excludes arbitrary
/// process environment variables that may contain API keys or credentials.
pub fn minimal_environment() -> BTreeMap<String, String> {
    const ALLOWED: &[&str] = &[
        "SYSTEMROOT",
        "WINDIR",
        "TEMP",
        "TMP",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "PROGRAMDATA",
        "PROGRAMFILES",
        "PROGRAMFILES(X86)",
        "COMMONPROGRAMFILES",
        "COMMONPROGRAMFILES(X86)",
        "NUMBER_OF_PROCESSORS",
        "PROCESSOR_ARCHITECTURE",
        "OS",
        "CUDA_PATH",
        "HIP_PATH",
        "VK_ICD_FILENAMES",
    ];
    ALLOWED
        .iter()
        .filter_map(|name| {
            std::env::var(name)
                .ok()
                .map(|value| ((*name).to_owned(), value))
        })
        .collect()
}

fn read_bounded<R: Read>(mut reader: R, limit: usize) -> io::Result<Vec<u8>> {
    let mut captured = Vec::with_capacity(limit.min(64 * 1024));
    let mut buffer = [0u8; 8192];
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            return Ok(captured);
        }
        let remaining = limit.saturating_sub(captured.len());
        if remaining > 0 {
            captured.extend_from_slice(&buffer[..read.min(remaining)]);
        }
    }
}

fn join_reader(reader: thread::JoinHandle<io::Result<Vec<u8>>>) -> io::Result<Vec<u8>> {
    reader
        .join()
        .map_err(|_| io::Error::other("process output reader panicked"))?
}

impl Drop for ManagedProcess {
    fn drop(&mut self) {
        if let Some(job) = &self.job {
            let _ = job.terminate();
        }
        if let Ok(mut child) = self.child.lock() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[cfg(windows)]
struct JobHandle(windows_sys::Win32::Foundation::HANDLE);

#[cfg(windows)]
unsafe impl Send for JobHandle {}
#[cfg(windows)]
unsafe impl Sync for JobHandle {}

#[cfg(windows)]
impl JobHandle {
    fn attach(pid: u32) -> io::Result<Self> {
        use std::mem::{size_of, zeroed};
        use std::ptr::null;
        use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HANDLE};
        use windows_sys::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
            SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        };
        use windows_sys::Win32::System::Threading::{
            OpenProcess, PROCESS_SET_QUOTA, PROCESS_TERMINATE,
        };

        unsafe {
            let job: HANDLE = CreateJobObjectW(null(), null());
            if job.is_null() {
                return Err(io::Error::last_os_error());
            }
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            if SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const _,
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            ) == 0
            {
                let error = io::Error::last_os_error();
                CloseHandle(job);
                return Err(error);
            }
            let process: HANDLE = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, pid);
            if process.is_null() {
                let error = io::Error::last_os_error();
                CloseHandle(job);
                return Err(error);
            }
            let assigned = AssignProcessToJobObject(job, process);
            let error_code = if assigned == 0 {
                Some(GetLastError())
            } else {
                None
            };
            CloseHandle(process);
            if let Some(code) = error_code {
                CloseHandle(job);
                return Err(io::Error::from_raw_os_error(code as i32));
            }
            Ok(Self(job))
        }
    }

    fn terminate(&self) -> io::Result<()> {
        use windows_sys::Win32::System::JobObjects::TerminateJobObject;
        unsafe {
            if TerminateJobObject(self.0, 1) == 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn system_executable(name: &str) -> PathBuf {
        PathBuf::from(std::env::var_os("SystemRoot").expect("SystemRoot is set on Windows"))
            .join("System32")
            .join(name)
    }

    #[test]
    fn bounded_output_is_truncated_but_pipe_is_fully_drained() {
        let directory = tempdir().unwrap();
        let output = run_bounded(
            &ProcessSpec {
                program: system_executable("cmd.exe"),
                args: vec!["/C".to_owned(), "echo 0123456789".to_owned()],
                cwd: directory.path().to_path_buf(),
                env: minimal_environment(),
            },
            Duration::from_secs(5),
            4,
        )
        .unwrap();
        assert!(output.status.is_some_and(|status| status.success()));
        assert_eq!(output.stdout, b"0123");
    }

    #[test]
    fn deadline_terminates_the_process_tree() {
        let directory = tempdir().unwrap();
        let started = Instant::now();
        let output = run_bounded(
            &ProcessSpec {
                program: system_executable("ping.exe"),
                args: vec!["-n".to_owned(), "10".to_owned(), "127.0.0.1".to_owned()],
                cwd: directory.path().to_path_buf(),
                env: minimal_environment(),
            },
            Duration::from_millis(100),
            1024,
        )
        .unwrap();
        assert!(output.timed_out);
        assert!(started.elapsed() < Duration::from_secs(3));
    }
}

#[cfg(windows)]
impl Drop for JobHandle {
    fn drop(&mut self) {
        use windows_sys::Win32::Foundation::CloseHandle;
        unsafe {
            CloseHandle(self.0);
        }
    }
}

#[cfg(not(windows))]
struct JobHandle;

#[cfg(not(windows))]
impl JobHandle {
    fn attach(_pid: u32) -> io::Result<Self> {
        Ok(Self)
    }

    fn terminate(&self) -> io::Result<()> {
        Ok(())
    }
}
