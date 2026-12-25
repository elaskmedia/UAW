//! Подписанный полный офлайн-комплект UAW.
//!
//! Каталог комплекта содержит установщик приложения, необязательный установщик
//! Ollama, модель изображений и служебные документы. Каждый файл описан
//! размером и SHA-256, а весь манифест подписан тем же ключом издателя, что и
//! каталог компонентов.

use crate::catalog::verify_trusted_p256;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Component, Path, PathBuf};

pub const DISTRIBUTION_SCHEMA_VERSION: u32 = 1;
pub const DISTRIBUTION_KIND: &str = "uaw-offline-distribution";
pub const DISTRIBUTION_SIGNATURE_ALGORITHM: &str = "ecdsa-p256-sha256";
const MAX_MANIFEST_BYTES: u64 = 2 * 1024 * 1024;
const MAX_FILES: usize = 512;
const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DistributionFile {
    pub path: String,
    pub role: String,
    pub size_bytes: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DistributionManifest {
    pub schema_version: u32,
    pub kind: String,
    pub app_version: String,
    pub min_app_version: String,
    pub created_at_unix_ms: u64,
    pub signing_key_id: String,
    pub profile: String,
    pub files: Vec<DistributionFile>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DistributionVerification {
    pub manifest: DistributionManifest,
    pub root: String,
    pub verified_files: usize,
    pub verified_bytes: u64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SignedDistributionEnvelope {
    schema_version: u32,
    signature_algorithm: String,
    payload: serde_json::Value,
    signature: String,
}

fn valid_sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn safe_role(value: &str) -> bool {
    matches!(
        value,
        "installer" | "ollama-installer" | "image-model" | "readme" | "license" | "runtime"
    )
}

pub fn validate_distribution_manifest(manifest: &DistributionManifest) -> Result<(), String> {
    if manifest.schema_version != DISTRIBUTION_SCHEMA_VERSION || manifest.kind != DISTRIBUTION_KIND
    {
        return Err("distribution-invalid: unsupported manifest".to_owned());
    }
    if manifest.app_version.is_empty()
        || manifest.app_version.len() > 64
        || manifest.min_app_version.is_empty()
        || manifest.min_app_version.len() > 64
        || manifest.signing_key_id.is_empty()
        || manifest.signing_key_id.len() > 64
        || !matches!(manifest.profile.as_str(), "base" | "full" | "custom")
    {
        return Err("distribution-invalid: metadata".to_owned());
    }
    if manifest.files.is_empty() || manifest.files.len() > MAX_FILES {
        return Err("distribution-invalid: files".to_owned());
    }
    let mut seen = HashSet::new();
    let mut has_installer = false;
    for file in &manifest.files {
        let relative = Path::new(&file.path);
        if file.path.is_empty()
            || file.path.len() > 1024
            || relative.is_absolute()
            || relative
                .components()
                .any(|part| !matches!(part, Component::Normal(_)))
        {
            return Err("distribution-invalid: unsafe file path".to_owned());
        }
        let key = file.path.to_ascii_lowercase();
        if !seen.insert(key) {
            return Err("distribution-invalid: duplicate file path".to_owned());
        }
        if !safe_role(&file.role)
            || file.size_bytes == 0
            || file.size_bytes > MAX_FILE_BYTES
            || !valid_sha256(&file.sha256)
        {
            return Err("distribution-invalid: file metadata".to_owned());
        }
        if file.role == "installer" {
            has_installer = true;
        }
    }
    if !has_installer {
        return Err("distribution-invalid: installer is missing".to_owned());
    }
    Ok(())
}

fn parse_version(value: &str) -> Option<(u64, u64, u64)> {
    let mut parts = value.trim().trim_start_matches('v').split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

/// Проверяет подпись и схему манифеста, не читая файлы комплекта.
pub fn verify_signed_manifest(raw: &[u8]) -> Result<DistributionManifest, String> {
    if raw.len() as u64 > MAX_MANIFEST_BYTES {
        return Err("distribution-invalid: manifest is too large".to_owned());
    }
    let envelope: SignedDistributionEnvelope = serde_json::from_slice(raw)
        .map_err(|error| format!("distribution-invalid: manifest: {error}"))?;
    if envelope.schema_version != DISTRIBUTION_SCHEMA_VERSION {
        return Err("distribution-invalid: envelope schema".to_owned());
    }
    if envelope.signature_algorithm != DISTRIBUTION_SIGNATURE_ALGORITHM {
        return Err("distribution-signature:unsupported-algorithm".to_owned());
    }
    let manifest: DistributionManifest = serde_json::from_value(envelope.payload.clone())
        .map_err(|error| format!("distribution-invalid: payload: {error}"))?;
    validate_distribution_manifest(&manifest)?;
    verify_trusted_p256(
        &envelope.payload,
        &envelope.signature,
        &manifest.signing_key_id,
    )?;
    Ok(manifest)
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file = File::open(path)
        .map_err(|error| format!("distribution-invalid: cannot open file: {error}"))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| format!("distribution-invalid: checksum failed: {error}"))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

fn is_reparse_or_symlink(metadata: &fs::Metadata) -> bool {
    if metadata.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    false
}

/// Проверяет подписанный манифест и каждый заявленный файл в каталоге.
pub fn verify_distribution_directory(
    root: &Path,
    manifest_path: &Path,
) -> Result<DistributionVerification, String> {
    let raw = fs::read(manifest_path)
        .map_err(|error| format!("distribution-invalid: cannot read manifest: {error}"))?;
    let manifest = verify_signed_manifest(&raw)?;
    let root = root
        .canonicalize()
        .map_err(|error| format!("distribution-invalid: cannot open folder: {error}"))?;
    let current = env!("CARGO_PKG_VERSION");
    if let (Some(required), Some(actual)) = (
        parse_version(&manifest.min_app_version),
        parse_version(current),
    ) {
        if actual < required {
            return Err(format!(
                "distribution-incompatible: требуется UAW {} или новее",
                manifest.min_app_version
            ));
        }
    }
    let mut verified_bytes = 0u64;
    let mut verified_files = 0usize;
    for item in &manifest.files {
        let relative: PathBuf = item.path.split('/').collect();
        let path = root.join(&relative);
        let metadata = fs::symlink_metadata(&path).map_err(|error| {
            format!("distribution-invalid: missing file {}: {error}", item.path)
        })?;
        if !metadata.is_file() || is_reparse_or_symlink(&metadata) {
            return Err(format!(
                "distribution-invalid: links and non-files are not allowed: {}",
                item.path
            ));
        }
        if metadata.len() != item.size_bytes {
            return Err(format!(
                "distribution-integrity: size mismatch: {}",
                item.path
            ));
        }
        let canonical = path
            .canonicalize()
            .map_err(|error| format!("distribution-invalid: cannot resolve file: {error}"))?;
        if !canonical.starts_with(&root) {
            return Err("distribution-invalid: file escaped the distribution folder".to_owned());
        }
        let digest = sha256_file(&canonical)?;
        if !digest.eq_ignore_ascii_case(&item.sha256) {
            return Err(format!(
                "distribution-integrity: checksum mismatch: {}",
                item.path
            ));
        }
        verified_bytes = verified_bytes.saturating_add(metadata.len());
        verified_files += 1;
    }
    Ok(DistributionVerification {
        manifest,
        root: root.to_string_lossy().to_string(),
        verified_files,
        verified_bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest() -> DistributionManifest {
        DistributionManifest {
            schema_version: 1,
            kind: DISTRIBUTION_KIND.to_owned(),
            app_version: "0.1.0".to_owned(),
            min_app_version: "0.1.0".to_owned(),
            created_at_unix_ms: 1,
            signing_key_id: "uaw-catalog-2026-01".to_owned(),
            profile: "full".to_owned(),
            files: vec![DistributionFile {
                path: "UAW_0.1.0_x64-setup.exe".to_owned(),
                role: "installer".to_owned(),
                size_bytes: 12,
                sha256: "a".repeat(64),
            }],
        }
    }

    #[test]
    fn manifest_requires_an_installer_and_safe_paths() {
        assert!(validate_distribution_manifest(&manifest()).is_ok());
        let mut bad = manifest();
        bad.files[0].path = "../escape.exe".to_owned();
        assert!(validate_distribution_manifest(&bad).is_err());
        let mut bad = manifest();
        bad.files[0].role = "runtime".to_owned();
        assert!(validate_distribution_manifest(&bad).is_err());
        let mut bad = manifest();
        bad.files[0].sha256 = "short".to_owned();
        assert!(validate_distribution_manifest(&bad).is_err());
    }

    #[test]
    fn semantic_versions_are_compared_numerically() {
        assert!(parse_version("0.10.0") > parse_version("0.2.9"));
        assert_eq!(parse_version("v0.1.0"), Some((0, 1, 0)));
        assert!(parse_version("dev").is_none());
    }

    #[test]
    fn unsigned_or_malformed_distribution_envelopes_are_rejected() {
        let payload = serde_json::to_value(manifest()).unwrap();
        let unsigned = serde_json::json!({
            "schema_version": 1,
            "signature_algorithm": DISTRIBUTION_SIGNATURE_ALGORITHM,
            "payload": payload,
            "signature": "00".repeat(64)
        });
        let error = verify_signed_manifest(&serde_json::to_vec(&unsigned).unwrap()).unwrap_err();
        assert!(error.contains("distribution-signature"));
        assert!(verify_signed_manifest(b"not json").is_err());
        let mut bad_algorithm = unsigned;
        bad_algorithm["signature_algorithm"] = serde_json::json!("none");
        let error =
            verify_signed_manifest(&serde_json::to_vec(&bad_algorithm).unwrap()).unwrap_err();
        assert!(error.contains("unsupported-algorithm"));
    }
}
