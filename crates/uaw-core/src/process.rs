use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

/// How a helper process is isolated from Rust Core.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SandboxPolicy {
    /// Trusted internal process (Python Orchestrator) inherits the caller token.
    Inherit,
    /// Untrusted helper runs with a restricted LUA token at Low integrity level.
    Restricted,
}

#[derive(Debug, Clone)]
pub struct ProcessSpec {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub env: BTreeMap<String, String>,
    pub sandbox: SandboxPolicy,
}

pub struct ProcessOutput {
    pub status: Option<ExitStatus>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub timed_out: bool,
}

/// Prevents Windows from showing a console window for a helper process.
pub fn hide_console_window(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    {
        let _ = command;
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProcessState {
    Running,
    Exited(Option<i32>),
    Failed(String),
}

pub struct ManagedProcess {
    child: Mutex<ChildKind>,
    job: Option<JobHandle>,
    pid: u32,
}

enum ChildKind {
    Std(Child),
    #[cfg(windows)]
    Restricted(RawChild),
}

impl ChildKind {
    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        match self {
            ChildKind::Std(child) => child.try_wait(),
            #[cfg(windows)]
            ChildKind::Restricted(child) => child.try_wait(),
        }
    }

    fn kill(&mut self) {
        match self {
            ChildKind::Std(child) => {
                let _ = child.kill();
            }
            #[cfg(windows)]
            ChildKind::Restricted(child) => child.kill(),
        }
    }

    fn wait(&mut self) {
        match self {
            ChildKind::Std(child) => {
                let _ = child.wait();
            }
            #[cfg(windows)]
            ChildKind::Restricted(child) => child.wait(),
        }
    }
}

#[cfg(windows)]
struct RawChild {
    process: std::os::windows::io::OwnedHandle,
    stdin: Option<File>,
    stdout: Option<File>,
    stderr: Option<File>,
}

#[cfg(windows)]
impl RawChild {
    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        use std::os::windows::io::AsRawHandle;
        use std::os::windows::process::ExitStatusExt;
        use windows_sys::Win32::Foundation::{HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
        use windows_sys::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};

        let handle = self.process.as_raw_handle() as HANDLE;
        let wait = unsafe { WaitForSingleObject(handle, 0) };
        match wait {
            WAIT_OBJECT_0 => {
                let mut code: u32 = 0;
                if unsafe { GetExitCodeProcess(handle, &mut code) } == 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(Some(ExitStatusExt::from_raw(code)))
            }
            WAIT_TIMEOUT => Ok(None),
            _ => Err(io::Error::last_os_error()),
        }
    }

    fn kill(&mut self) {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::Threading::TerminateProcess;
        unsafe {
            TerminateProcess(self.process.as_raw_handle() as _, 1);
        }
    }

    fn wait(&mut self) {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::Threading::{WaitForSingleObject, INFINITE};
        unsafe {
            WaitForSingleObject(self.process.as_raw_handle() as _, INFINITE);
        }
    }
}

impl ManagedProcess {
    pub fn spawn(spec: &ProcessSpec) -> io::Result<Self> {
        #[cfg(windows)]
        if spec.sandbox == SandboxPolicy::Restricted {
            return Self::spawn_restricted(spec);
        }
        Self::spawn_inherited(spec)
    }

    fn spawn_inherited(spec: &ProcessSpec) -> io::Result<Self> {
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
        let job = match JobHandle::create(false).and_then(|job| job.assign_pid(pid).map(|()| job)) {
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
            child: Mutex::new(ChildKind::Std(child)),
            job,
            pid,
        })
    }

    /// Starts an untrusted helper with a restricted LUA token at Low integrity
    /// level, an explicit handle list for stdio, and a UI-restricted Job Object.
    #[cfg(windows)]
    fn spawn_restricted(spec: &ProcessSpec) -> io::Result<Self> {
        use std::mem::{size_of, zeroed};
        use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
        use std::ptr::{null, null_mut};
        use windows_sys::Win32::Foundation::HANDLE;
        use windows_sys::Win32::System::Threading::{
            CreateProcessAsUserW, DeleteProcThreadAttributeList, InitializeProcThreadAttributeList,
            ResumeThread, UpdateProcThreadAttribute, CREATE_NO_WINDOW, CREATE_SUSPENDED,
            CREATE_UNICODE_ENVIRONMENT, EXTENDED_STARTUPINFO_PRESENT, LPPROC_THREAD_ATTRIBUTE_LIST,
            PROCESS_INFORMATION, PROC_THREAD_ATTRIBUTE_HANDLE_LIST, STARTF_USESTDHANDLES,
            STARTUPINFOEXW,
        };

        let program = resolve_program(&spec.program, &spec.cwd, &spec.env)?;
        let program_wide = wide_os(program.as_os_str());
        let mut command_line = build_command_line(&program, &spec.args);
        let cwd_wide = wide_os(spec.cwd.as_os_str());
        let env_block = build_environment_block(&spec.env);
        let token = create_restricted_token()?;

        let (stdin_read, stdin_write) = create_inheritable_pipe()?;
        let (stdout_read, stdout_write) = create_inheritable_pipe()?;
        let (stderr_read, stderr_write) = create_inheritable_pipe()?;
        // The parent ends must not be inherited by the child.
        make_non_inheritable(stdin_write)?;
        make_non_inheritable(stdout_read)?;
        make_non_inheritable(stderr_read)?;

        let child_handles: [HANDLE; 3] = [stdin_read, stdout_write, stderr_write];
        let mut attribute_size: usize = 0;
        unsafe {
            InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut attribute_size);
        }
        if attribute_size == 0 {
            close_handle(stdin_read);
            close_handle(stdin_write);
            close_handle(stdout_read);
            close_handle(stdout_write);
            close_handle(stderr_read);
            close_handle(stderr_write);
            return Err(io::Error::last_os_error());
        }
        let mut attribute_storage: Vec<usize> =
            vec![0; attribute_size.div_ceil(size_of::<usize>())];
        let attribute_list = attribute_storage.as_mut_ptr() as LPPROC_THREAD_ATTRIBUTE_LIST;
        if unsafe { InitializeProcThreadAttributeList(attribute_list, 1, 0, &mut attribute_size) }
            == 0
        {
            let error = io::Error::last_os_error();
            close_handle(stdin_read);
            close_handle(stdin_write);
            close_handle(stdout_read);
            close_handle(stdout_write);
            close_handle(stderr_read);
            close_handle(stderr_write);
            return Err(error);
        }
        let updated = unsafe {
            UpdateProcThreadAttribute(
                attribute_list,
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                child_handles.as_ptr().cast(),
                size_of::<[HANDLE; 3]>(),
                null_mut(),
                null(),
            )
        };
        if updated == 0 {
            let error = io::Error::last_os_error();
            unsafe { DeleteProcThreadAttributeList(attribute_list) };
            close_handle(stdin_read);
            close_handle(stdin_write);
            close_handle(stdout_read);
            close_handle(stdout_write);
            close_handle(stderr_read);
            close_handle(stderr_write);
            return Err(error);
        }

        let mut startup: STARTUPINFOEXW = unsafe { zeroed() };
        startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        startup.StartupInfo.hStdInput = stdin_read;
        startup.StartupInfo.hStdOutput = stdout_write;
        startup.StartupInfo.hStdError = stderr_write;
        startup.lpAttributeList = attribute_list;

        let mut process_info: PROCESS_INFORMATION = unsafe { zeroed() };
        let creation_flags = CREATE_SUSPENDED
            | CREATE_NO_WINDOW
            | CREATE_UNICODE_ENVIRONMENT
            | EXTENDED_STARTUPINFO_PRESENT;
        let created = unsafe {
            CreateProcessAsUserW(
                token.as_raw_handle() as HANDLE,
                program_wide.as_ptr(),
                command_line.as_mut_ptr(),
                null(),
                null(),
                1,
                creation_flags,
                env_block.as_ptr().cast(),
                cwd_wide.as_ptr(),
                &startup.StartupInfo,
                &mut process_info,
            )
        };
        let create_error = io::Error::last_os_error();
        unsafe { DeleteProcThreadAttributeList(attribute_list) };
        // Child-side pipe ends are only needed until the process is created.
        close_handle(stdin_read);
        close_handle(stdout_write);
        close_handle(stderr_write);
        if created == 0 {
            close_handle(stdin_write);
            close_handle(stdout_read);
            close_handle(stderr_read);
            return Err(create_error);
        }

        let process = unsafe { OwnedHandle::from_raw_handle(process_info.hProcess as RawHandle) };
        let thread = unsafe { OwnedHandle::from_raw_handle(process_info.hThread as RawHandle) };
        let job = match JobHandle::create(true).and_then(|job| {
            job.assign_handle(process.as_raw_handle() as HANDLE)
                .map(|()| job)
        }) {
            Ok(job) => job,
            Err(error) => {
                unsafe {
                    windows_sys::Win32::System::Threading::TerminateProcess(
                        process.as_raw_handle() as HANDLE,
                        1,
                    );
                }
                close_handle(stdin_write);
                close_handle(stdout_read);
                close_handle(stderr_read);
                return Err(error);
            }
        };
        if unsafe { ResumeThread(thread.as_raw_handle() as HANDLE) } == u32::MAX {
            let error = io::Error::last_os_error();
            let _ = job.terminate();
            close_handle(stdin_write);
            close_handle(stdout_read);
            close_handle(stderr_read);
            return Err(error);
        }
        drop(thread);

        let stdin = unsafe { File::from_raw_handle(stdin_write as RawHandle) };
        let stdout = unsafe { File::from_raw_handle(stdout_read as RawHandle) };
        let stderr = unsafe { File::from_raw_handle(stderr_read as RawHandle) };
        Ok(Self {
            child: Mutex::new(ChildKind::Restricted(RawChild {
                process,
                stdin: Some(stdin),
                stdout: Some(stdout),
                stderr: Some(stderr),
            })),
            job: Some(job),
            pid: process_info.dwProcessId,
        })
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn take_stdin(&mut self) -> Option<File> {
        match self.child.get_mut().ok()? {
            ChildKind::Std(child) => child.stdin.take().map(stdio_to_file),
            #[cfg(windows)]
            ChildKind::Restricted(child) => child.stdin.take(),
        }
    }

    pub fn take_stdout(&mut self) -> Option<File> {
        match self.child.get_mut().ok()? {
            ChildKind::Std(child) => child.stdout.take().map(stdio_to_file),
            #[cfg(windows)]
            ChildKind::Restricted(child) => child.stdout.take(),
        }
    }

    pub fn take_stderr(&mut self) -> Option<File> {
        match self.child.get_mut().ok()? {
            ChildKind::Std(child) => child.stderr.take().map(stdio_to_file),
            #[cfg(windows)]
            ChildKind::Restricted(child) => child.stderr.take(),
        }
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
            self.child.lock().expect("process lock poisoned").kill();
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

/// Environment for sandboxed helpers: the minimal inherited set plus TEMP/TMP
/// redirected to a Low-integrity scratch directory owned by the sandbox.
pub fn sandboxed_environment(sandbox_temp: &Path) -> BTreeMap<String, String> {
    let mut env = minimal_environment();
    let temp = external_path(sandbox_temp).to_string_lossy().into_owned();
    env.insert("TEMP".to_owned(), temp.clone());
    env.insert("TMP".to_owned(), temp);
    env
}

/// Removes the Windows verbatim prefix before passing a path to a helper.
/// Rust's canonical paths use `\\?\C:\...`; Python and some native tools
/// interpret that prefix incorrectly, especially when resolving relative paths.
pub fn external_path(path: &Path) -> std::path::PathBuf {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return std::path::PathBuf::from(format!(r"\\{rest}"));
    }
    if let Some(rest) = text.strip_prefix(r"\\?\") {
        return std::path::PathBuf::from(rest);
    }
    path.to_path_buf()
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
            child.kill();
            child.wait();
        }
    }
}

#[cfg(windows)]
fn stdio_to_file<T: Into<std::os::windows::io::OwnedHandle>>(handle: T) -> File {
    File::from(handle.into())
}

#[cfg(unix)]
fn stdio_to_file<T: Into<std::os::unix::io::OwnedFd>>(handle: T) -> File {
    File::from(handle.into())
}

#[cfg(windows)]
fn close_handle(handle: windows_sys::Win32::Foundation::HANDLE) {
    if !handle.is_null() {
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(handle);
        }
    }
}

#[cfg(windows)]
fn wide_os(value: &std::ffi::OsStr) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    value.encode_wide().chain(std::iter::once(0)).collect()
}

/// Applies an inheritable Low mandatory integrity label to a directory so that
/// sandboxed helpers can write there while the rest of the user profile remains
/// read-only for them.
#[cfg(windows)]
pub fn mark_low_integrity_dir(path: &Path) -> io::Result<()> {
    use windows_sys::Win32::Foundation::{LocalFree, BOOL};
    use windows_sys::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SetNamedSecurityInfoW, SE_FILE_OBJECT,
    };
    use windows_sys::Win32::Security::{
        GetSecurityDescriptorSacl, ACL, LABEL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
    };

    if has_required_low_integrity_label(path)? {
        return Ok(());
    }
    // Mandatory label SACL: object and container inheritance, no-write-up, Low level.
    let sddl: Vec<u16> = "S:(ML;OICI;NW;;;LW)\0".encode_utf16().collect();
    let wide = wide_os(path.as_os_str());
    unsafe {
        let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            1,
            &mut descriptor,
            std::ptr::null_mut(),
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let result = (|| -> io::Result<()> {
            let mut sacl_present: BOOL = 0;
            let mut sacl: *mut ACL = std::ptr::null_mut();
            let mut defaulted: BOOL = 0;
            if GetSecurityDescriptorSacl(descriptor, &mut sacl_present, &mut sacl, &mut defaulted)
                == 0
            {
                return Err(io::Error::last_os_error());
            }
            if sacl_present == 0 || sacl.is_null() {
                return Err(io::Error::other("integrity label SDDL produced no SACL"));
            }
            let status = SetNamedSecurityInfoW(
                wide.as_ptr(),
                SE_FILE_OBJECT,
                LABEL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
                sacl as *const ACL,
            );
            if status != 0 {
                return Err(io::Error::from_raw_os_error(status as i32));
            }
            Ok(())
        })();
        LocalFree(descriptor as _);
        result
    }
}

#[cfg(windows)]
fn has_required_low_integrity_label(path: &Path) -> io::Result<bool> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Authorization::{
        ConvertSecurityDescriptorToStringSecurityDescriptorW, GetNamedSecurityInfoW, SE_FILE_OBJECT,
    };
    use windows_sys::Win32::Security::{LABEL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR};

    let wide = wide_os(path.as_os_str());
    unsafe {
        let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        let status = GetNamedSecurityInfoW(
            wide.as_ptr(),
            SE_FILE_OBJECT,
            LABEL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut descriptor,
        );
        if status != 0 {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        let result = (|| -> io::Result<bool> {
            let mut text: *mut u16 = std::ptr::null_mut();
            let mut length = 0u32;
            if ConvertSecurityDescriptorToStringSecurityDescriptorW(
                descriptor,
                1,
                LABEL_SECURITY_INFORMATION,
                &mut text,
                &mut length,
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            let sddl = String::from_utf16_lossy(std::slice::from_raw_parts(text, length as usize));
            LocalFree(text as _);
            Ok(sddl.contains("ML;OICI;NW;;;LW"))
        })();
        LocalFree(descriptor as _);
        result
    }
}

#[cfg(not(windows))]
pub fn mark_low_integrity_dir(_path: &Path) -> io::Result<()> {
    Ok(())
}

/// Prepares a directory for a Low-integrity helper. Startup must not abort if
/// the configured storage folder cannot carry a mandatory label (for example,
/// when the current user has Modify but not Write DACL). Callers retry this
/// immediately before launching the optional helper and surface the returned
/// message to the user instead.
pub fn prepare_sandbox_directory(path: &Path) -> Result<(), String> {
    let failure = |error: io::Error| {
        format!(
            "Не удалось подготовить каталог «{}» для изолированного движка: {error}. \
             Функции, которым нужен этот движок, недоступны. Выберите папку данных, \
             созданную вашей учётной записью, или выдайте ей полный доступ.",
            path.display()
        )
    };
    std::fs::create_dir_all(path).map_err(failure)?;
    mark_low_integrity_dir(path).map_err(failure)
}

#[cfg(windows)]
fn make_non_inheritable(handle: windows_sys::Win32::Foundation::HANDLE) -> io::Result<()> {
    use windows_sys::Win32::Foundation::{SetHandleInformation, HANDLE_FLAG_INHERIT};
    if unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(windows)]
fn create_inheritable_pipe() -> io::Result<(
    windows_sys::Win32::Foundation::HANDLE,
    windows_sys::Win32::Foundation::HANDLE,
)> {
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
    use windows_sys::Win32::System::Pipes::CreatePipe;

    let attributes = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: std::ptr::null_mut(),
        bInheritHandle: 1,
    };
    let mut read: HANDLE = std::ptr::null_mut();
    let mut write: HANDLE = std::ptr::null_mut();
    if unsafe { CreatePipe(&mut read, &mut write, &attributes, 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((read, write))
}

#[cfg(windows)]
fn quote_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '"']) {
        return arg.to_owned();
    }
    let mut quoted = String::with_capacity(arg.len() + 2);
    quoted.push('"');
    let mut backslashes = 0usize;
    for character in arg.chars() {
        if character == '\\' {
            backslashes += 1;
        } else if character == '"' {
            quoted.push_str(&"\\".repeat(backslashes * 2 + 1));
            quoted.push('"');
            backslashes = 0;
        } else {
            quoted.push_str(&"\\".repeat(backslashes));
            backslashes = 0;
            quoted.push(character);
        }
    }
    quoted.push_str(&"\\".repeat(backslashes * 2));
    quoted.push('"');
    quoted
}

#[cfg(windows)]
fn build_command_line(program: &Path, args: &[String]) -> Vec<u16> {
    let mut line = quote_arg(&program.to_string_lossy());
    for argument in args {
        line.push(' ');
        line.push_str(&quote_arg(argument));
    }
    let mut wide: Vec<u16> = line.encode_utf16().collect();
    wide.push(0);
    wide
}

#[cfg(windows)]
fn build_environment_block(env: &BTreeMap<String, String>) -> Vec<u16> {
    let mut entries: Vec<(&String, &String)> = env.iter().collect();
    entries.sort_by_key(|(name, _)| name.to_uppercase());
    let mut block = Vec::new();
    for (name, value) in entries {
        block.extend(name.encode_utf16());
        block.push(u16::from(b'='));
        block.extend(value.encode_utf16());
        block.push(0);
    }
    block.push(0);
    block
}

#[cfg(windows)]
fn resolve_program(
    program: &Path,
    cwd: &Path,
    env: &BTreeMap<String, String>,
) -> io::Result<PathBuf> {
    let has_directory = program.is_absolute()
        || program.components().any(|component| {
            matches!(
                component,
                std::path::Component::RootDir | std::path::Component::Prefix(_)
            )
        });
    if has_directory {
        if program.is_absolute() {
            return Ok(program.to_path_buf());
        }
        return Ok(cwd.join(program));
    }
    let name = program.to_string_lossy().into_owned();
    let path_value = env
        .get("PATH")
        .or_else(|| env.get("Path"))
        .cloned()
        .or_else(|| std::env::var("PATH").ok())
        .unwrap_or_default();
    let mut directories: Vec<PathBuf> = Vec::new();
    for directory in std::env::split_paths(&path_value) {
        if directory.is_absolute() {
            directories.push(directory);
        } else {
            directories.push(cwd.join(directory));
        }
    }
    for directory in directories {
        let plain = directory.join(&name);
        if plain.is_file() {
            return Ok(plain);
        }
        if !name.to_ascii_lowercase().ends_with(".exe") {
            let with_extension = directory.join(format!("{name}.exe"));
            if with_extension.is_file() {
                return Ok(with_extension);
            }
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        format!("executable '{name}' was not found in PATH"),
    ))
}

#[cfg(windows)]
fn create_restricted_token() -> io::Result<std::os::windows::io::OwnedHandle> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
    use windows_sys::Win32::Foundation::{LocalFree, HANDLE};
    use windows_sys::Win32::Security::Authorization::ConvertStringSidToSidW;
    use windows_sys::Win32::Security::{
        CreateRestrictedToken, GetLengthSid, SetTokenInformation, TokenIntegrityLevel,
        DISABLE_MAX_PRIVILEGE, LUA_TOKEN, PSID, SID_AND_ATTRIBUTES, TOKEN_ADJUST_DEFAULT,
        TOKEN_ADJUST_GROUPS, TOKEN_ADJUST_SESSIONID, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE,
        TOKEN_MANDATORY_LABEL, TOKEN_QUERY,
    };
    use windows_sys::Win32::System::SystemServices::SE_GROUP_INTEGRITY;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    const LOW_INTEGRITY_SID: &str = "S-1-16-4096";
    unsafe {
        let mut base: HANDLE = std::ptr::null_mut();
        let desired = TOKEN_QUERY
            | TOKEN_DUPLICATE
            | TOKEN_ASSIGN_PRIMARY
            | TOKEN_ADJUST_DEFAULT
            | TOKEN_ADJUST_GROUPS
            | TOKEN_ADJUST_SESSIONID;
        if OpenProcessToken(GetCurrentProcess(), desired, &mut base) == 0 {
            return Err(io::Error::last_os_error());
        }
        let base = OwnedHandle::from_raw_handle(base as RawHandle);
        let mut restricted: HANDLE = std::ptr::null_mut();
        if CreateRestrictedToken(
            base.as_raw_handle() as HANDLE,
            DISABLE_MAX_PRIVILEGE | LUA_TOKEN,
            0,
            std::ptr::null(),
            0,
            std::ptr::null(),
            0,
            std::ptr::null(),
            &mut restricted,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let restricted = OwnedHandle::from_raw_handle(restricted as RawHandle);

        let sid_text: Vec<u16> = LOW_INTEGRITY_SID
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let mut sid: PSID = std::ptr::null_mut();
        if ConvertStringSidToSidW(sid_text.as_ptr(), &mut sid) == 0 {
            return Err(io::Error::last_os_error());
        }
        let label = TOKEN_MANDATORY_LABEL {
            Label: SID_AND_ATTRIBUTES {
                Sid: sid,
                Attributes: SE_GROUP_INTEGRITY as u32,
            },
        };
        let info_length = std::mem::size_of::<TOKEN_MANDATORY_LABEL>() as u32 + GetLengthSid(sid);
        let updated = SetTokenInformation(
            restricted.as_raw_handle() as HANDLE,
            TokenIntegrityLevel,
            (&label as *const TOKEN_MANDATORY_LABEL).cast(),
            info_length,
        );
        let error = io::Error::last_os_error();
        LocalFree(sid as _);
        if updated == 0 {
            return Err(error);
        }
        Ok(restricted)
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
    fn create(restrict_ui: bool) -> io::Result<Self> {
        use std::mem::{size_of, zeroed};
        use std::ptr::null;
        use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
        use windows_sys::Win32::System::JobObjects::{
            CreateJobObjectW, JobObjectBasicUIRestrictions, JobObjectExtendedLimitInformation,
            SetInformationJobObject, JOBOBJECT_BASIC_UI_RESTRICTIONS,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOB_OBJECT_UILIMIT_DESKTOP, JOB_OBJECT_UILIMIT_DISPLAYSETTINGS,
            JOB_OBJECT_UILIMIT_EXITWINDOWS, JOB_OBJECT_UILIMIT_GLOBALATOMS,
            JOB_OBJECT_UILIMIT_HANDLES, JOB_OBJECT_UILIMIT_READCLIPBOARD,
            JOB_OBJECT_UILIMIT_SYSTEMPARAMETERS, JOB_OBJECT_UILIMIT_WRITECLIPBOARD,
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
            if restrict_ui {
                let mut ui: JOBOBJECT_BASIC_UI_RESTRICTIONS = zeroed();
                ui.UIRestrictionsClass = JOB_OBJECT_UILIMIT_HANDLES
                    | JOB_OBJECT_UILIMIT_READCLIPBOARD
                    | JOB_OBJECT_UILIMIT_WRITECLIPBOARD
                    | JOB_OBJECT_UILIMIT_SYSTEMPARAMETERS
                    | JOB_OBJECT_UILIMIT_DISPLAYSETTINGS
                    | JOB_OBJECT_UILIMIT_GLOBALATOMS
                    | JOB_OBJECT_UILIMIT_DESKTOP
                    | JOB_OBJECT_UILIMIT_EXITWINDOWS;
                if SetInformationJobObject(
                    job,
                    JobObjectBasicUIRestrictions,
                    &ui as *const _ as *const _,
                    size_of::<JOBOBJECT_BASIC_UI_RESTRICTIONS>() as u32,
                ) == 0
                {
                    let error = io::Error::last_os_error();
                    CloseHandle(job);
                    return Err(error);
                }
            }
            Ok(Self(job))
        }
    }

    fn assign_handle(&self, process: windows_sys::Win32::Foundation::HANDLE) -> io::Result<()> {
        use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;
        if unsafe { AssignProcessToJobObject(self.0, process) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn assign_pid(&self, pid: u32) -> io::Result<()> {
        use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
        use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;
        use windows_sys::Win32::System::Threading::{
            OpenProcess, PROCESS_SET_QUOTA, PROCESS_TERMINATE,
        };
        unsafe {
            let process: HANDLE = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, pid);
            if process.is_null() {
                return Err(io::Error::last_os_error());
            }
            let assigned = AssignProcessToJobObject(self.0, process);
            let error = if assigned == 0 {
                Some(io::Error::last_os_error())
            } else {
                None
            };
            CloseHandle(process);
            match error {
                Some(error) => Err(error),
                None => Ok(()),
            }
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
    fn create(_restrict_ui: bool) -> io::Result<Self> {
        Ok(Self)
    }

    fn assign_pid(&self, _pid: u32) -> io::Result<()> {
        Ok(())
    }

    fn terminate(&self) -> io::Result<()> {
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

    fn inherited(program: PathBuf, args: Vec<String>, cwd: PathBuf) -> ProcessSpec {
        ProcessSpec {
            program,
            args,
            cwd,
            env: minimal_environment(),
            sandbox: SandboxPolicy::Inherit,
        }
    }

    #[test]
    fn bounded_output_is_truncated_but_pipe_is_fully_drained() {
        let directory = tempdir().unwrap();
        let output = run_bounded(
            &inherited(
                system_executable("cmd.exe"),
                vec!["/C".to_owned(), "echo 0123456789".to_owned()],
                directory.path().to_path_buf(),
            ),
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
            &inherited(
                system_executable("ping.exe"),
                vec!["-n".to_owned(), "10".to_owned(), "127.0.0.1".to_owned()],
                directory.path().to_path_buf(),
            ),
            Duration::from_millis(100),
            1024,
        )
        .unwrap();
        assert!(output.timed_out);
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn restricted_process_runs_with_redirected_stdio() {
        let directory = tempdir().unwrap();
        let output = run_bounded(
            &ProcessSpec {
                program: system_executable("cmd.exe"),
                args: vec!["/C".to_owned(), "echo sandbox-ok".to_owned()],
                cwd: directory.path().to_path_buf(),
                env: sandboxed_environment(directory.path()),
                sandbox: SandboxPolicy::Restricted,
            },
            Duration::from_secs(10),
            1024,
        )
        .unwrap();
        assert!(
            output.status.is_some_and(|status| status.success()),
            "exit code: {:?}; stdout: {}; stderr: {}",
            output.status.and_then(|status| status.code()),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "sandbox-ok");
    }

    #[test]
    fn restricted_process_cannot_write_to_medium_integrity_directory() {
        let directory = tempdir().unwrap();
        let target = directory.path().join("blocked.txt");
        let output = run_bounded(
            &ProcessSpec {
                program: system_executable("cmd.exe"),
                args: vec!["/C".to_owned(), "echo denied>blocked.txt".to_owned()],
                cwd: directory.path().to_path_buf(),
                env: sandboxed_environment(directory.path()),
                sandbox: SandboxPolicy::Restricted,
            },
            Duration::from_secs(10),
            4096,
        )
        .unwrap();
        assert!(!output.status.is_some_and(|status| status.success()));
        assert!(!target.exists());
    }

    #[test]
    fn external_path_removes_windows_verbatim_prefixes() {
        assert_eq!(
            external_path(Path::new(r"\\?\C:\Users\example\model.safetensors")),
            PathBuf::from(r"C:\Users\example\model.safetensors")
        );
        assert_eq!(
            external_path(Path::new(r"\\?\UNC\server\share\model.safetensors")),
            PathBuf::from(r"\\server\share\model.safetensors")
        );
        assert_eq!(
            external_path(Path::new(r"C:\Users\example\model.safetensors")),
            PathBuf::from(r"C:\Users\example\model.safetensors")
        );
    }

    #[test]
    fn restricted_process_can_write_to_low_integrity_directory() {
        let directory = tempdir().unwrap();
        let low_directory = directory.path().join("low");
        std::fs::create_dir(&low_directory).unwrap();
        mark_low_integrity_dir(&low_directory).unwrap();
        // A repeated preparation must accept the label that is already present.
        mark_low_integrity_dir(&low_directory).unwrap();
        let target = low_directory.join("allowed.txt");
        let output = run_bounded(
            &ProcessSpec {
                program: system_executable("cmd.exe"),
                args: vec!["/C".to_owned(), "echo allowed>allowed.txt".to_owned()],
                cwd: low_directory.clone(),
                env: sandboxed_environment(directory.path()),
                sandbox: SandboxPolicy::Restricted,
            },
            Duration::from_secs(10),
            4096,
        )
        .unwrap();
        assert!(
            output.status.is_some_and(|status| status.success()),
            "exit code: {:?}; stdout: {}; stderr: {}",
            output.status.and_then(|status| status.code()),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let content = std::fs::read_to_string(&target).unwrap();
        assert_eq!(content.trim(), "allowed");
    }
}
