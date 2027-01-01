//! Автоматическая загрузка и установка внешних компонентов.
//!
//! Первый компонент — Ollama для Windows. Установщик скачивается с
//! официального сайта, проверяется по подписи Authenticode и запускается
//! в тихом режиме. При любой ошибке проверки установка не выполняется.

use reqwest::header::{CONTENT_RANGE, ETAG, IF_RANGE, LAST_MODIFIED, RANGE};
use serde::{Deserialize, Serialize};
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

pub const OLLAMA_DOWNLOAD_URL: &str = "https://ollama.com/download/OllamaSetup.exe";
pub const OLLAMA_INSTALLER_FILE: &str = "OllamaSetup.exe";

/// Свободное место на накопителе, которому принадлежит `path`.
/// `None` означает, что определить объём не удалось; вызывающий код в этом
/// случае не блокирует операцию.
pub(crate) fn free_disk_bytes(path: &Path) -> Option<u64> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
        let wide: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let mut available = 0_u64;
        let mut total = 0_u64;
        let mut free = 0_u64;
        let ok =
            unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut available, &mut total, &mut free) };
        (ok != 0).then_some(available)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        None
    }
}

pub(crate) fn format_bytes_ru(bytes: u64) -> String {
    const GIB: u64 = 1024 * 1024 * 1024;
    const MIB: u64 = 1024 * 1024;
    if bytes >= GIB {
        format!("{:.1} ГБ", bytes as f64 / GIB as f64).replace('.', ",")
    } else {
        format!("{} МБ", bytes.div_ceil(MIB))
    }
}

/// Заранее проверяет, что для операции хватает места на диске. Проверка
/// консервативная: к оставшейся загрузке добавляется место под распаковку.
pub(crate) fn ensure_free_space(
    directory: &Path,
    required_bytes: u64,
    subject: &str,
) -> Result<(), String> {
    let Some(available) = free_disk_bytes(directory) else {
        return Ok(());
    };
    if available < required_bytes {
        return Err(format!(
            "Недостаточно места для {subject}: нужно примерно {}, свободно {}. Освободите место и повторите установку.",
            format_bytes_ru(required_bytes),
            format_bytes_ru(available)
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize)]
pub struct InstallProgress {
    pub component: String,
    pub phase: String,
    pub downloaded: u64,
    pub total: Option<u64>,
    pub message: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct DownloadResumeState {
    url: String,
    etag: Option<String>,
    last_modified: Option<String>,
}

fn resume_state_path(target: &Path) -> std::path::PathBuf {
    let mut name: OsString = target.as_os_str().to_owned();
    name.push(".resume.json");
    std::path::PathBuf::from(name)
}

fn read_resume_state(target: &Path) -> Option<DownloadResumeState> {
    let bytes = fs::read(resume_state_path(target)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn write_resume_state(target: &Path, state: &DownloadResumeState) -> Result<(), String> {
    let path = resume_state_path(target);
    let temporary = path.with_extension("json.tmp");
    let bytes = serde_json::to_vec(state).map_err(|error| error.to_string())?;
    fs::write(&temporary, bytes).map_err(|error| format!("cannot save download state: {error}"))?;
    if path.exists() {
        fs::remove_file(&path)
            .map_err(|error| format!("cannot replace download state: {error}"))?;
    }
    fs::rename(&temporary, &path)
        .map_err(|error| format!("cannot finalize download state: {error}"))
}

pub(crate) fn remove_download_files(target: &Path) {
    let _ = fs::remove_file(target);
    let _ = fs::remove_file(resume_state_path(target));
}

fn validate_content_range(value: &str, expected_start: u64) -> Result<Option<u64>, String> {
    let rest = value
        .strip_prefix("bytes ")
        .ok_or_else(|| "server returned an invalid Content-Range unit".to_owned())?;
    let (range, total) = rest
        .split_once('/')
        .ok_or_else(|| "server returned an incomplete Content-Range".to_owned())?;
    let (start, end) = range
        .split_once('-')
        .ok_or_else(|| "server returned an invalid Content-Range".to_owned())?;
    let start: u64 = start
        .parse()
        .map_err(|_| "server returned an invalid Content-Range start".to_owned())?;
    let end: u64 = end
        .parse()
        .map_err(|_| "server returned an invalid Content-Range end".to_owned())?;
    if start != expected_start || end < start {
        return Err("server resumed the download from an unexpected position".to_owned());
    }
    if total == "*" {
        Ok(None)
    } else {
        total
            .parse()
            .map(Some)
            .map_err(|_| "server returned an invalid Content-Range total".to_owned())
    }
}

/// Скачивает файл с продолжением через HTTP Range. Незавершённая часть и
/// ETag/Last-Modified сохраняются рядом с файлом. Если сервер не поддерживает
/// диапазон или ресурс изменился, файл безопасно скачивается заново.
pub(crate) fn download_file_resumable<F: FnMut(u64, Option<u64>)>(
    url: &str,
    target: &Path,
    expected_size: Option<u64>,
    on_progress: F,
) -> Result<u64, String> {
    download_file_resumable_inner(url, target, expected_size, None, on_progress)
}

/// Вариант возобновляемой загрузки с явной отменой. Отмена сохраняет уже
/// полученную часть и служебное состояние, поэтому следующая попытка
/// продолжит файл с прежней позиции.
pub(crate) fn download_file_resumable_cancellable<F: FnMut(u64, Option<u64>)>(
    url: &str,
    target: &Path,
    expected_size: Option<u64>,
    cancel: &AtomicBool,
    on_progress: F,
) -> Result<u64, String> {
    download_file_resumable_inner(url, target, expected_size, Some(cancel), on_progress)
}

fn download_file_resumable_inner<F: FnMut(u64, Option<u64>)>(
    url: &str,
    target: &Path,
    expected_size: Option<u64>,
    cancel: Option<&AtomicBool>,
    mut on_progress: F,
) -> Result<u64, String> {
    let check_cancel = || -> Result<(), String> {
        if cancel.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
            Err("download cancelled".to_owned())
        } else {
            Ok(())
        }
    };
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("cannot create download directory: {error}"))?;
    }
    let client = reqwest::blocking::Client::builder()
        .connect_timeout(Duration::from_secs(20))
        .timeout(Duration::from_secs(6 * 60 * 60))
        .redirect(reqwest::redirect::Policy::limited(10))
        .user_agent("UAW/0.1")
        .build()
        .map_err(|error| format!("HTTP client error: {error}"))?;

    for attempt in 0..2 {
        check_cancel()?;
        let existing_state = read_resume_state(target).filter(|state| state.url == url);
        let existing_len = fs::metadata(target).map(|value| value.len()).unwrap_or(0);
        if existing_len > 0 && existing_state.is_none() {
            remove_download_files(target);
        }
        let mut offset = if existing_state.is_some() {
            fs::metadata(target).map(|value| value.len()).unwrap_or(0)
        } else {
            0
        };
        if expected_size.is_some_and(|size| offset > size) {
            remove_download_files(target);
            offset = 0;
        }
        if expected_size == Some(offset) {
            on_progress(offset, expected_size);
            return Ok(offset);
        }

        let mut request = client.get(url);
        if offset > 0 {
            request = request.header(RANGE, format!("bytes={offset}-"));
            if let Some(state) = &existing_state {
                if let Some(etag) = &state.etag {
                    request = request.header(IF_RANGE, etag);
                } else if let Some(modified) = &state.last_modified {
                    request = request.header(IF_RANGE, modified);
                }
            }
        }
        let mut response = match request.send() {
            Ok(response) => response,
            Err(error) => return Err(format!("download request failed: {error}")),
        };
        if response.status() == reqwest::StatusCode::RANGE_NOT_SATISFIABLE && offset > 0 {
            remove_download_files(target);
            if attempt == 0 {
                continue;
            }
            return Err("server rejected the saved download range".to_owned());
        }
        if !response.status().is_success() {
            return Err(format!(
                "download failed with HTTP status {}",
                response.status()
            ));
        }

        let status = response.status();
        let mut truncate = false;
        let mut total = expected_size;
        if status == reqwest::StatusCode::PARTIAL_CONTENT {
            let Some(value) = response
                .headers()
                .get(CONTENT_RANGE)
                .and_then(|value| value.to_str().ok())
            else {
                remove_download_files(target);
                if attempt == 0 {
                    continue;
                }
                return Err("server omitted Content-Range for a partial response".to_owned());
            };
            match validate_content_range(value, offset) {
                Ok(range_total) => {
                    if total.is_none() {
                        total = range_total;
                    }
                }
                Err(_) if attempt == 0 => {
                    remove_download_files(target);
                    continue;
                }
                Err(error) => return Err(error),
            }
        } else if offset > 0 {
            // Сервер не поддержал Range или ресурс изменился: прежние байты
            // нельзя смешивать с новой версией файла.
            offset = 0;
            truncate = true;
        }
        if total.is_none() {
            total = response.content_length().map(|length| length + offset);
        }
        let etag = response
            .headers()
            .get(ETAG)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned)
            .or_else(|| existing_state.as_ref().and_then(|state| state.etag.clone()));
        let last_modified = response
            .headers()
            .get(LAST_MODIFIED)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned)
            .or_else(|| {
                existing_state
                    .as_ref()
                    .and_then(|state| state.last_modified.clone())
            });
        write_resume_state(
            target,
            &DownloadResumeState {
                url: url.to_owned(),
                etag,
                last_modified,
            },
        )?;

        let mut file = fs::OpenOptions::new()
            .create(true)
            .write(true)
            .append(!truncate)
            .truncate(truncate)
            .open(target)
            .map_err(|error| format!("cannot open download file: {error}"))?;
        let mut buffer = [0u8; 65_536];
        let mut downloaded = offset;
        on_progress(downloaded, total);
        loop {
            check_cancel()?;
            let read = match response.read(&mut buffer) {
                Ok(read) => read,
                Err(error) => {
                    let _ = file.flush();
                    return Err(format!(
                        "download interrupted at {downloaded} bytes: {error}"
                    ));
                }
            };
            if read == 0 {
                break;
            }
            file.write_all(&buffer[..read])
                .map_err(|error| format!("download write failed: {error}"))?;
            downloaded += read as u64;
            if expected_size.is_some_and(|size| downloaded > size) {
                drop(file);
                remove_download_files(target);
                return Err("download exceeded the expected size".to_owned());
            }
            on_progress(downloaded, total);
        }
        file.flush()
            .map_err(|error| format!("download flush failed: {error}"))?;
        if expected_size.is_some_and(|size| downloaded != size) {
            return Err(format!(
                "download ended at {downloaded} bytes; expected {} bytes",
                expected_size.unwrap_or_default()
            ));
        }
        return Ok(downloaded);
    }
    Err("download could not be resumed and did not restart".to_owned())
}

const DOWNLOAD_ATTEMPTS: u32 = 5;

fn is_transient_download_error(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    if [
        "cannot create",
        "cannot open",
        "cannot save",
        "cannot finalize",
        "cannot replace",
        "download write failed",
        "download flush failed",
        "exceeded the expected size",
        "http status 4",
        "http status 30",
        "server returned an invalid",
        "server returned an incomplete",
        "server resumed the download from an unexpected position",
        "server rejected the saved download range",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
    {
        return false;
    }
    [
        "download request failed",
        "download interrupted",
        "download ended at",
        "download failed with http status 429",
        "download failed with http status 5",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

/// Скачивает файл с автоматическим продолжением после обрыва соединения.
/// Каждая повторная попытка использует сохранённую часть файла и HTTP Range.
pub(crate) fn download_file_with_retries<F: FnMut(u64, Option<u64>)>(
    url: &str,
    target: &Path,
    expected_size: Option<u64>,
    mut on_progress: F,
) -> Result<u64, String> {
    let mut attempt = 0_u32;
    loop {
        attempt += 1;
        match download_file_resumable(url, target, expected_size, &mut on_progress) {
            Ok(bytes) => return Ok(bytes),
            Err(error) => {
                if attempt >= DOWNLOAD_ATTEMPTS || !is_transient_download_error(&error) {
                    return Err(error);
                }
                let shift = (attempt - 1).min(3);
                std::thread::sleep(Duration::from_secs(1_u64 << shift));
            }
        }
    }
}

/// Возобновляемая загрузка с повторами и отменой. Используется для крупных
/// моделей, которые пользователь должен иметь возможность остановить без
/// потери уже скачанной части.
pub(crate) fn download_file_with_retries_cancellable<F: FnMut(u64, Option<u64>)>(
    url: &str,
    target: &Path,
    expected_size: Option<u64>,
    cancel: &AtomicBool,
    mut on_progress: F,
) -> Result<u64, String> {
    let mut attempt = 0_u32;
    loop {
        attempt += 1;
        match download_file_resumable_cancellable(
            url,
            target,
            expected_size,
            cancel,
            &mut on_progress,
        ) {
            Ok(bytes) => return Ok(bytes),
            Err(error) => {
                if cancel.load(Ordering::SeqCst) || error == "download cancelled" {
                    return Err("download cancelled".to_owned());
                }
                if attempt >= DOWNLOAD_ATTEMPTS || !is_transient_download_error(&error) {
                    return Err(error);
                }
                let shift = (attempt - 1).min(3);
                let delay = Duration::from_secs(1_u64 << shift);
                let started = std::time::Instant::now();
                while started.elapsed() < delay {
                    if cancel.load(Ordering::SeqCst) {
                        return Err("download cancelled".to_owned());
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        }
    }
}

fn verify_pe(path: &Path) -> Result<(), String> {
    let mut magic = [0u8; 2];
    File::open(path)
        .and_then(|mut file| file.read_exact(&mut magic))
        .map_err(|error| format!("cannot read installer header: {error}"))?;
    if &magic != b"MZ" {
        return Err("downloaded file is not a Windows executable".to_owned());
    }
    Ok(())
}

#[cfg(windows)]
fn verify_authenticode(path: &Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Security::WinTrust::{
        WinVerifyTrust, WINTRUST_ACTION_GENERIC_VERIFY_V2, WINTRUST_DATA, WINTRUST_DATA_0,
        WINTRUST_FILE_INFO, WTD_CACHE_ONLY_URL_RETRIEVAL, WTD_CHOICE_FILE,
        WTD_REVOCATION_CHECK_NONE, WTD_REVOKE_NONE, WTD_STATEACTION_CLOSE, WTD_STATEACTION_VERIFY,
        WTD_UI_NONE,
    };
    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    wide.push(0);
    let mut file_info = WINTRUST_FILE_INFO {
        cbStruct: std::mem::size_of::<WINTRUST_FILE_INFO>() as u32,
        pcwszFilePath: wide.as_ptr(),
        hFile: std::ptr::null_mut(),
        pgKnownSubject: std::ptr::null_mut(),
    };
    let mut data = WINTRUST_DATA {
        cbStruct: std::mem::size_of::<WINTRUST_DATA>() as u32,
        pPolicyCallbackData: std::ptr::null_mut(),
        pSIPClientData: std::ptr::null_mut(),
        dwUIChoice: WTD_UI_NONE,
        fdwRevocationChecks: WTD_REVOKE_NONE,
        dwUnionChoice: WTD_CHOICE_FILE,
        Anonymous: WINTRUST_DATA_0 {
            pFile: &mut file_info,
        },
        dwStateAction: WTD_STATEACTION_VERIFY,
        hWVTStateData: std::ptr::null_mut(),
        pwszURLReference: std::ptr::null_mut(),
        dwProvFlags: WTD_CACHE_ONLY_URL_RETRIEVAL | WTD_REVOCATION_CHECK_NONE,
        dwUIContext: 0,
        pSignatureSettings: std::ptr::null_mut(),
    };
    let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    // SAFETY: структуры инициализированы по требованиям WinVerifyTrust и живут
    // до завершения вызовов; пути переданы как NUL-терминированные UTF-16.
    let status = unsafe {
        WinVerifyTrust(
            std::ptr::null_mut(),
            &mut action,
            &mut data as *mut WINTRUST_DATA as *mut core::ffi::c_void,
        )
    };
    data.dwStateAction = WTD_STATEACTION_CLOSE;
    unsafe {
        WinVerifyTrust(
            std::ptr::null_mut(),
            &mut action,
            &mut data as *mut WINTRUST_DATA as *mut core::ffi::c_void,
        );
    }
    if status == 0 {
        Ok(())
    } else {
        Err(format!(
            "Authenticode signature was not verified (0x{:08X})",
            status as u32
        ))
    }
}

#[cfg(not(windows))]
fn verify_authenticode(_path: &Path) -> Result<(), String> {
    Ok(())
}

/// Скачивает, проверяет и тихо устанавливает Ollama для Windows.
pub fn install_ollama<F: FnMut(InstallProgress)>(
    storage_root: &Path,
    mut on_progress: F,
) -> Result<(), String> {
    let downloads = storage_root.join("downloads");
    fs::create_dir_all(&downloads)
        .map_err(|error| format!("cannot create downloads dir: {error}"))?;
    let target = downloads.join(OLLAMA_INSTALLER_FILE);
    let mut progress = |phase: &str, downloaded: u64, total: Option<u64>, message: &str| {
        on_progress(InstallProgress {
            component: "ollama".to_owned(),
            phase: phase.to_owned(),
            downloaded,
            total,
            message: message.to_owned(),
        });
    };
    progress("download", 0, None, "Скачивание установщика Ollama");
    let mut last_reported = 0u64;
    let bytes =
        download_file_with_retries(OLLAMA_DOWNLOAD_URL, &target, None, |downloaded, total| {
            let finished = Some(downloaded) == total;
            if finished || downloaded.saturating_sub(last_reported) >= 1024 * 1024 {
                last_reported = downloaded;
                progress(
                    "download",
                    downloaded,
                    total,
                    "Скачивание установщика Ollama",
                );
            }
        })?;
    if bytes < 1_000_000 {
        remove_download_files(&target);
        return Err("downloaded installer is unexpectedly small".to_owned());
    }
    progress("verify", bytes, Some(bytes), "Проверка подписи установщика");
    if let Err(error) = verify_pe(&target).and_then(|()| verify_authenticode(&target)) {
        remove_download_files(&target);
        return Err(error);
    }
    progress("install", bytes, Some(bytes), "Установка Ollama");
    let mut command = Command::new(&target);
    command.args(["/VERYSILENT", "/NORESTART", "/SUPPRESSMSGBOXES", "/SP-"]);
    crate::process::hide_console_window(&mut command);
    let status = command
        .status()
        .map_err(|error| format!("cannot start Ollama installer: {error}"))?;
    if !status.success() {
        return Err(format!(
            "Ollama installer exited with code {:?}",
            status.code()
        ));
    }
    remove_download_files(&target);
    progress("done", bytes, Some(bytes), "Установка завершена");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    fn accept_request(listener: &TcpListener) -> (std::net::TcpStream, String) {
        let (mut stream, _) = listener.accept().expect("accept test request");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("set read timeout");
        let mut request = Vec::new();
        let mut buffer = [0u8; 2048];
        while !request.windows(4).any(|window| window == b"\r\n\r\n") {
            let read = stream.read(&mut buffer).expect("read request");
            if read == 0 {
                break;
            }
            request.extend_from_slice(&buffer[..read]);
        }
        (stream, String::from_utf8_lossy(&request).to_string())
    }

    #[test]
    fn verify_pe_accepts_mz_and_rejects_other_files() {
        let dir = std::env::temp_dir().join(format!("uaw-installer-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        let good = dir.join("good.exe");
        fs::write(&good, b"MZstub").expect("write good");
        assert!(verify_pe(&good).is_ok());
        let bad = dir.join("bad.exe");
        fs::write(&bad, b"<html>").expect("write bad");
        assert!(verify_pe(&bad).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resumable_download_keeps_partial_and_uses_range_after_interruption() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind test server");
        let address = listener.local_addr().expect("test address");
        let server = thread::spawn(move || {
            let (mut first, request) = accept_request(&listener);
            assert!(request.starts_with("GET /fixture "));
            first
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nETag: \"fixture-v1\"\r\nConnection: close\r\n\r\nabcd",
                )
                .expect("write truncated response");
            drop(first);

            let (mut second, request) = accept_request(&listener);
            let lower = request.to_ascii_lowercase();
            assert!(lower.contains("range: bytes=4-"), "{request}");
            assert!(lower.contains("if-range: \"fixture-v1\""), "{request}");
            second
                .write_all(
                    b"HTTP/1.1 206 Partial Content\r\nContent-Length: 6\r\nContent-Range: bytes 4-9/10\r\nETag: \"fixture-v1\"\r\nConnection: close\r\n\r\nefghij",
                )
                .expect("write resumed response");
        });
        let directory = tempfile::tempdir().expect("tempdir");
        let target = directory.path().join("fixture.bin");
        let url = format!("http://{address}/fixture");
        let first = download_file_resumable(&url, &target, Some(10), |_, _| {});
        assert!(first.is_err(), "truncated response must be reported");
        assert_eq!(fs::read(&target).expect("partial file"), b"abcd");
        assert!(read_resume_state(&target).is_some());

        let mut last = 0;
        let second = download_file_resumable(&url, &target, Some(10), |downloaded, _| {
            last = downloaded;
        })
        .expect("resume download");
        assert_eq!(second, 10);
        assert_eq!(last, 10);
        assert_eq!(fs::read(&target).expect("complete file"), b"abcdefghij");
        server.join().expect("test server completed");
    }

    #[test]
    fn resumable_download_restarts_when_server_ignores_range() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind test server");
        let address = listener.local_addr().expect("test address");
        let server = thread::spawn(move || {
            let (mut stream, request) = accept_request(&listener);
            let lower = request.to_ascii_lowercase();
            assert!(lower.contains("range: bytes=4-"), "{request}");
            stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nETag: \"fixture-v2\"\r\nConnection: close\r\n\r\n0123456789",
                )
                .expect("write full response");
        });
        let directory = tempfile::tempdir().expect("tempdir");
        let target = directory.path().join("fixture.bin");
        fs::write(&target, b"abcd").expect("write stale partial");
        let url = format!("http://{address}/fixture");
        write_resume_state(
            &target,
            &DownloadResumeState {
                url: url.clone(),
                etag: Some("\"fixture-v1\"".into()),
                last_modified: None,
            },
        )
        .expect("write resume state");
        let bytes =
            download_file_resumable(&url, &target, Some(10), |_, _| {}).expect("restart download");
        assert_eq!(bytes, 10);
        assert_eq!(fs::read(&target).expect("restarted file"), b"0123456789");
        assert_eq!(
            read_resume_state(&target)
                .and_then(|state| state.etag)
                .as_deref(),
            Some("\"fixture-v2\"")
        );
        server.join().expect("test server completed");
    }

    #[test]
    fn download_with_retries_resumes_after_truncated_response() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind test server");
        let address = listener.local_addr().expect("test address");
        let server = thread::spawn(move || {
            let (mut first, request) = accept_request(&listener);
            assert!(request.starts_with("GET /fixture "));
            first
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nETag: \"fixture-v1\"\r\nConnection: close\r\n\r\nabcd",
                )
                .expect("write truncated response");
            drop(first);

            let (mut second, request) = accept_request(&listener);
            let lower = request.to_ascii_lowercase();
            assert!(lower.contains("range: bytes=4-"), "{request}");
            assert!(lower.contains("if-range: \"fixture-v1\""), "{request}");
            second
                .write_all(
                    b"HTTP/1.1 206 Partial Content\r\nContent-Length: 6\r\nContent-Range: bytes 4-9/10\r\nETag: \"fixture-v1\"\r\nConnection: close\r\n\r\nefghij",
                )
                .expect("write resumed response");
        });
        let directory = tempfile::tempdir().expect("tempdir");
        let target = directory.path().join("fixture.bin");
        let url = format!("http://{address}/fixture");
        let mut progress = Vec::new();
        let bytes = download_file_with_retries(&url, &target, Some(10), |downloaded, _| {
            progress.push(downloaded);
        })
        .expect("download should resume automatically");
        server.join().expect("test server completed");
        assert_eq!(bytes, 10);
        assert_eq!(fs::read(&target).expect("complete file"), b"abcdefghij");
        assert_eq!(progress.last().copied(), Some(10));
        assert!(!is_transient_download_error(
            "download write failed: There is not enough space on the disk. (os error 112)"
        ));
        assert!(is_transient_download_error(
            "download interrupted at 1579460699 bytes: error decoding response body"
        ));
    }

    #[test]
    #[ignore = "requires network and installs Ollama system-wide (~2.1 GB download)"]
    fn real_ollama_install_smoke() {
        let storage = std::env::var_os("LOCALAPPDATA")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join("UAW");
        let mut phases = Vec::new();
        install_ollama(&storage, |progress| {
            let phase = progress.phase.clone();
            if phases.last() != Some(&phase) {
                eprintln!(
                    "[ollama] {} {} {:?}/{:?}",
                    progress.phase, progress.message, progress.downloaded, progress.total
                );
                phases.push(phase);
            }
        })
        .expect("install ollama");

        let exe = crate::ollama_setup::locate_ollama().expect("ollama executable after install");
        assert!(exe.is_file(), "{} must exist", exe.display());
        let state = crate::ollama_setup::ensure_ollama();
        assert!(state.installed && state.running, "{state:?}");

        let response = reqwest::blocking::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(10))
            .build()
            .expect("client")
            .get("http://127.0.0.1:11434/api/version")
            .send()
            .expect("version request");
        assert!(response.status().is_success(), "{}", response.status());
        let body: serde_json::Value = response.json().expect("version json");
        assert!(
            body["version"].as_str().is_some_and(|v| !v.is_empty()),
            "{body}"
        );
    }

    #[test]
    fn free_space_preflight_reports_shortage_before_download() {
        let directory = tempfile::tempdir().expect("tempdir");
        assert!(ensure_free_space(directory.path(), 1, "проверки").is_ok());
        let error = ensure_free_space(directory.path(), u64::MAX / 2, "установки ComfyUI")
            .expect_err("huge requirement must be rejected");
        assert!(error.contains("Недостаточно места"), "{error}");
        assert!(error.contains("установки ComfyUI"), "{error}");
        assert!(error.contains("Освободите место"), "{error}");
        assert!(format_bytes_ru(1536 * 1024 * 1024).contains("1,5 ГБ"));
    }
}
