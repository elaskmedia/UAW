//! Автоматическая загрузка и установка внешних компонентов.
//!
//! Первый компонент — Ollama для Windows. Установщик скачивается с
//! официального сайта, проверяется по подписи Authenticode и запускается
//! в тихом режиме. При любой ошибке проверки установка не выполняется.

use serde::Serialize;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::Path;
use std::process::Command;
use std::time::Duration;

pub const OLLAMA_DOWNLOAD_URL: &str = "https://ollama.com/download/OllamaSetup.exe";
pub const OLLAMA_INSTALLER_FILE: &str = "OllamaSetup.exe";

#[derive(Debug, Clone, Serialize)]
pub struct InstallProgress {
    pub component: String,
    pub phase: String,
    pub downloaded: u64,
    pub total: Option<u64>,
    pub message: String,
}

pub(crate) fn download_file<F: FnMut(u64, Option<u64>)>(
    url: &str,
    target: &Path,
    mut on_progress: F,
) -> Result<u64, String> {
    let client = reqwest::blocking::Client::builder()
        .connect_timeout(Duration::from_secs(20))
        .timeout(Duration::from_secs(1800))
        .redirect(reqwest::redirect::Policy::limited(10))
        .user_agent("UAW/0.1")
        .build()
        .map_err(|error| format!("HTTP client error: {error}"))?;
    let mut response = client
        .get(url)
        .send()
        .map_err(|error| format!("download request failed: {error}"))?;
    if !response.status().is_success() {
        return Err(format!(
            "download failed with HTTP status {}",
            response.status()
        ));
    }
    let total = response.content_length();
    let mut file =
        File::create(target).map_err(|error| format!("cannot create download file: {error}"))?;
    let mut buffer = [0u8; 65_536];
    let mut downloaded = 0u64;
    loop {
        let read = response
            .read(&mut buffer)
            .map_err(|error| format!("download read failed: {error}"))?;
        if read == 0 {
            break;
        }
        file.write_all(&buffer[..read])
            .map_err(|error| format!("download write failed: {error}"))?;
        downloaded += read as u64;
        on_progress(downloaded, total);
    }
    file.flush()
        .map_err(|error| format!("download flush failed: {error}"))?;
    Ok(downloaded)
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
    let bytes = download_file(OLLAMA_DOWNLOAD_URL, &target, |downloaded, total| {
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
        let _ = fs::remove_file(&target);
        return Err("downloaded installer is unexpectedly small".to_owned());
    }
    progress("verify", bytes, Some(bytes), "Проверка подписи установщика");
    if let Err(error) = verify_pe(&target).and_then(|()| verify_authenticode(&target)) {
        let _ = fs::remove_file(&target);
        return Err(error);
    }
    progress("install", bytes, Some(bytes), "Установка Ollama");
    let status = Command::new(&target)
        .args(["/VERYSILENT", "/NORESTART", "/SUPPRESSMSGBOXES", "/SP-"])
        .status()
        .map_err(|error| format!("cannot start Ollama installer: {error}"))?;
    if !status.success() {
        return Err(format!(
            "Ollama installer exited with code {:?}",
            status.code()
        ));
    }
    let _ = fs::remove_file(&target);
    progress("done", bytes, Some(bytes), "Установка завершена");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
