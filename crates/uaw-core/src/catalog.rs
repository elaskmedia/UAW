//! Подписанный каталог внешних компонентов и безопасная проверка обновлений.
//!
//! Приложение доверяет только каталогам, подписанным ключом издателя UAW.
//! Подпись покрывает каноническое представление поля `payload`; ссылки,
//! версии и SHA-256 невозможно изменить без закрытого ключа.

use crate::components::{component_states, components, ComponentSpec};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const CATALOG_SCHEMA_VERSION: u32 = 1;
pub const CATALOG_SIGNATURE_ALGORITHM: &str = "ecdsa-p256-sha256";
pub const CATALOG_SOURCE_ENV: &str = "UAW_CATALOG_URL";

const MAX_CATALOG_BYTES: usize = 2 * 1024 * 1024;
const MAX_COMPONENTS: usize = 16;
const MAX_VARIANTS: usize = 8;
const MAX_ARTIFACT_BYTES: u64 = 4 * 1024 * 1024 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CatalogPayload {
    pub catalog_schema_version: u32,
    pub release_channel: String,
    pub generated_at: String,
    pub catalog_version: u64,
    pub signing_key_id: String,
    pub components: Vec<ComponentSpec>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SignedCatalogEnvelope {
    schema_version: u32,
    signature_algorithm: String,
    payload: CatalogPayload,
    signature: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct CatalogUpdate {
    pub id: String,
    pub name: String,
    pub current_version: Option<String>,
    pub available_version: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct CatalogStatus {
    pub source_configured: bool,
    pub source_url: Option<String>,
    pub active_source: String,
    pub catalog_version: u64,
    pub generated_at: Option<String>,
    pub checked_at_unix_ms: Option<u64>,
    pub last_error: Option<String>,
    pub updates: Vec<CatalogUpdate>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CatalogCheckResult {
    pub changed: bool,
    pub catalog_version: u64,
    pub generated_at: String,
    pub checked_at_unix_ms: u64,
    pub updates: Vec<CatalogUpdate>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CatalogCheckState {
    checked_at_unix_ms: u64,
    catalog_version: u64,
    last_error: Option<String>,
}

struct TrustedCatalogKey {
    id: &'static str,
    x: &'static str,
    y: &'static str,
}

#[cfg(not(test))]
const TRUSTED_KEYS: &[TrustedCatalogKey] = &[TrustedCatalogKey {
    id: "uaw-catalog-2026-01",
    x: "af8ee025c3b7c6ab04f5cace8f35e4275b292b97048471dc10f9abe530e2fe0b",
    y: "f0640d0a2ababcd3f16268670463c11b9a77a72bf1a1864e819800ac37b4bc4b",
}];

#[cfg(test)]
const TRUSTED_KEYS: &[TrustedCatalogKey] = &[
    TrustedCatalogKey {
        id: "uaw-catalog-2026-01",
        x: "af8ee025c3b7c6ab04f5cace8f35e4275b292b97048471dc10f9abe530e2fe0b",
        y: "f0640d0a2ababcd3f16268670463c11b9a77a72bf1a1864e819800ac37b4bc4b",
    },
    TrustedCatalogKey {
        id: "uaw-catalog-test",
        x: "d60c4b0fb92c1fea0a5c3480af7236a4453d2b7cb3b3c5a69d9badf37fa27988",
        y: "a32d2fa45d75fdcb801af5de3dde0c88c60fb3af157dd68bb666245d020e9394",
    },
];

/// Каноническое представление JSON для подписи: ключи объектов идут по
/// возрастанию, пробелы отсутствуют, порядок элементов массивов сохраняется.
pub fn canonicalize_json(value: &Value) -> Result<Vec<u8>, String> {
    let mut output = Vec::new();
    write_canonical_json(value, &mut output)
        .map_err(|error| format!("catalog-canonicalization-failed: {error}"))?;
    Ok(output)
}

/// Проверяет отдельную подпись JSON-документа доверенным ключом издателя.
/// Используется для подписанного манифеста полного офлайн-комплекта.
pub fn verify_trusted_p256(
    payload: &Value,
    signature_hex: &str,
    signing_key_id: &str,
) -> Result<(), String> {
    let canonical = canonicalize_json(payload)?;
    let key = TRUSTED_KEYS
        .iter()
        .find(|key| key.id == signing_key_id)
        .ok_or_else(|| "distribution-signature:unknown-key".to_owned())?;
    let signature = decode_fixed_hex::<64>(signature_hex)
        .ok_or_else(|| "distribution-signature:invalid".to_owned())?;
    verify_signature(key, &canonical, &signature)
        .map_err(|_| "distribution-signature:invalid".to_owned())
}

fn write_canonical_json(value: &Value, output: &mut Vec<u8>) -> Result<(), String> {
    match value {
        Value::Object(map) => {
            let mut entries: Vec<_> = map.iter().collect();
            entries.sort_by(|left, right| left.0.as_bytes().cmp(right.0.as_bytes()));
            output.push(b'{');
            for (index, (key, child)) in entries.into_iter().enumerate() {
                if index > 0 {
                    output.push(b',');
                }
                serde_json::to_writer(&mut *output, key).map_err(|error| error.to_string())?;
                output.push(b':');
                write_canonical_json(child, output)?;
            }
            output.push(b'}');
        }
        Value::Array(items) => {
            output.push(b'[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    output.push(b',');
                }
                write_canonical_json(item, output)?;
            }
            output.push(b']');
        }
        scalar => {
            serde_json::to_writer(&mut *output, scalar).map_err(|error| error.to_string())?;
        }
    }
    Ok(())
}

/// Проверяет адрес источника каталога. Для рабочих источников разрешён
/// только HTTPS; HTTP допускается лишь для локального сервера разработки.
pub fn validate_source_url(raw: &str) -> Result<(), String> {
    if raw.is_empty() || raw.len() > 2048 || raw.trim() != raw {
        return Err("catalog-source:invalid-url".to_owned());
    }
    let parsed = reqwest::Url::parse(raw).map_err(|_| "catalog-source:invalid-url".to_owned())?;
    if !parsed.username().is_empty() || parsed.password().is_some() || parsed.fragment().is_some() {
        return Err("catalog-source:invalid-url".to_owned());
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| "catalog-source:invalid-url".to_owned())?;
    if parsed.scheme() == "https" {
        return Ok(());
    }
    if parsed.scheme() == "http" {
        let bare = host.trim_matches(|character| character == '[' || character == ']');
        let loopback = bare.eq_ignore_ascii_case("localhost")
            || bare
                .parse::<std::net::IpAddr>()
                .is_ok_and(|address| address.is_loopback());
        if loopback {
            return Ok(());
        }
    }
    Err("catalog-source:insecure-url".to_owned())
}

fn read_limited(path: &Path, limit: usize) -> Result<Option<Vec<u8>>, String> {
    if !path.exists() {
        return Ok(None);
    }
    let metadata = fs::metadata(path).map_err(|error| format!("catalog-io: {error}"))?;
    if metadata.len() > limit as u64 {
        return Err("catalog-too-large".to_owned());
    }
    fs::read(path)
        .map(Some)
        .map_err(|error| format!("catalog-io: {error}"))
}

fn write_bytes_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| "catalog-io: path has no parent".to_owned())?;
    fs::create_dir_all(parent).map_err(|error| format!("catalog-io: {error}"))?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("catalog.json");
    let temporary = parent.join(format!(
        ".{file_name}.tmp-{}-{}",
        std::process::id(),
        now_unix_ms()
    ));
    fs::write(&temporary, bytes).map_err(|error| format!("catalog-io: {error}"))?;
    if path.exists() {
        if let Err(error) = fs::remove_file(path) {
            let _ = fs::remove_file(&temporary);
            return Err(format!("catalog-io: {error}"));
        }
    }
    if let Err(error) = fs::rename(&temporary, path) {
        let _ = fs::remove_file(&temporary);
        return Err(format!("catalog-io: {error}"));
    }
    Ok(())
}

fn write_check_state(storage_root: &Path, state: &CatalogCheckState) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(state).map_err(|error| error.to_string())?;
    write_bytes_atomic(&check_state_path(storage_root), &bytes)
}

fn read_check_state(storage_root: &Path) -> Option<CatalogCheckState> {
    let bytes = read_limited(&check_state_path(storage_root), 128 * 1024).ok()??;
    serde_json::from_slice(&bytes).ok()
}

fn catalog_root(storage_root: &Path) -> PathBuf {
    storage_root.join("catalog")
}

fn active_catalog_path(storage_root: &Path) -> PathBuf {
    catalog_root(storage_root).join("active.json")
}

fn check_state_path(storage_root: &Path) -> PathBuf {
    catalog_root(storage_root).join("last-check.json")
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_millis().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0)
}

fn decode_fixed_hex<const N: usize>(raw: &str) -> Option<[u8; N]> {
    if raw.len() != N * 2 || !raw.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let mut output = [0u8; N];
    let (chunks, _) = raw.as_bytes().as_chunks::<2>();
    for (index, chunk) in chunks.iter().enumerate() {
        let high = (chunk[0] as char).to_digit(16)? as u8;
        let low = (chunk[1] as char).to_digit(16)? as u8;
        output[index] = (high << 4) | low;
    }
    Some(output)
}

fn verify_signature(
    key: &TrustedCatalogKey,
    message: &[u8],
    signature: &[u8; 64],
) -> Result<(), String> {
    let x =
        decode_fixed_hex::<32>(key.x).ok_or_else(|| "catalog-invalid: trusted key x".to_owned())?;
    let y =
        decode_fixed_hex::<32>(key.y).ok_or_else(|| "catalog-invalid: trusted key y".to_owned())?;
    let digest = Sha256::digest(message);
    #[cfg(windows)]
    {
        use windows_sys::Win32::Security::Cryptography::{
            BCryptCloseAlgorithmProvider, BCryptDestroyKey, BCryptImportKeyPair,
            BCryptOpenAlgorithmProvider, BCryptVerifySignature, BCRYPT_ECCPUBLIC_BLOB,
            BCRYPT_ECDSA_P256_ALGORITHM, BCRYPT_ECDSA_PUBLIC_P256_MAGIC,
        };

        let mut algorithm = std::ptr::null_mut();
        let status = unsafe {
            BCryptOpenAlgorithmProvider(
                &mut algorithm,
                BCRYPT_ECDSA_P256_ALGORITHM,
                std::ptr::null(),
                0,
            )
        };
        if status < 0 {
            return Err(format!("catalog-signature:provider-error:0x{status:08x}"));
        }
        let mut key_handle = std::ptr::null_mut();
        let mut blob = Vec::with_capacity(72);
        blob.extend_from_slice(&BCRYPT_ECDSA_PUBLIC_P256_MAGIC.to_le_bytes());
        blob.extend_from_slice(&32u32.to_le_bytes());
        blob.extend_from_slice(&x);
        blob.extend_from_slice(&y);
        let import_status = unsafe {
            BCryptImportKeyPair(
                algorithm,
                std::ptr::null_mut(),
                BCRYPT_ECCPUBLIC_BLOB,
                &mut key_handle,
                blob.as_ptr(),
                blob.len() as u32,
                0,
            )
        };
        if import_status < 0 {
            unsafe {
                BCryptCloseAlgorithmProvider(algorithm, 0);
            }
            return Err(format!(
                "catalog-signature:key-import:0x{import_status:08x}"
            ));
        }
        let verify_status = unsafe {
            BCryptVerifySignature(
                key_handle,
                std::ptr::null(),
                digest.as_ptr(),
                digest.len() as u32,
                signature.as_ptr(),
                signature.len() as u32,
                0,
            )
        };
        unsafe {
            BCryptDestroyKey(key_handle);
            BCryptCloseAlgorithmProvider(algorithm, 0);
        }
        if verify_status < 0 {
            return Err("catalog-signature:invalid".to_owned());
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = (message, signature, digest);
        Err("catalog-signature:unsupported-platform".to_owned())
    }
}

fn verify_with_trusted_keys(raw: &[u8]) -> Result<CatalogPayload, String> {
    if raw.len() > MAX_CATALOG_BYTES {
        return Err("catalog-too-large".to_owned());
    }
    let root: Value =
        serde_json::from_slice(raw).map_err(|_| "catalog-invalid: json".to_owned())?;
    let payload_value = root
        .get("payload")
        .ok_or_else(|| "catalog-invalid: payload".to_owned())?;
    let canonical = canonicalize_json(payload_value)?;
    let envelope: SignedCatalogEnvelope = serde_json::from_value(root)
        .map_err(|error| format!("catalog-invalid: envelope: {error}"))?;
    if envelope.schema_version != CATALOG_SCHEMA_VERSION {
        return Err("catalog-invalid: schema_version".to_owned());
    }
    if envelope.signature_algorithm != CATALOG_SIGNATURE_ALGORITHM {
        return Err("catalog-signature:unsupported-algorithm".to_owned());
    }
    let key = TRUSTED_KEYS
        .iter()
        .find(|key| key.id == envelope.payload.signing_key_id)
        .ok_or_else(|| "catalog-signature:unknown-key".to_owned())?;
    let signature = decode_fixed_hex::<64>(&envelope.signature)
        .ok_or_else(|| "catalog-invalid: signature".to_owned())?;
    verify_signature(key, &canonical, &signature)?;
    validate_catalog_payload(&envelope.payload)?;
    Ok(envelope.payload)
}

pub fn validate_catalog_payload(payload: &CatalogPayload) -> Result<(), String> {
    if payload.catalog_schema_version != CATALOG_SCHEMA_VERSION {
        return Err("catalog-invalid: catalog_schema_version".to_owned());
    }
    if !matches!(payload.release_channel.as_str(), "stable" | "beta") {
        return Err("catalog-invalid: release_channel".to_owned());
    }
    if payload.catalog_version == 0 {
        return Err("catalog-invalid: catalog_version".to_owned());
    }
    validate_timestamp(&payload.generated_at)?;
    validate_identifier(&payload.signing_key_id, 64, "signing_key_id")?;
    if payload.components.is_empty() || payload.components.len() > MAX_COMPONENTS {
        return Err("catalog-invalid: components".to_owned());
    }

    let builtin = components();
    let known: HashSet<&str> = builtin.iter().map(|item| item.id.as_str()).collect();
    let mut component_ids = HashSet::new();
    for component in &payload.components {
        if !known.contains(component.id.as_str()) || !component_ids.insert(component.id.as_str()) {
            return Err(format!("catalog-invalid: component id {}", component.id));
        }
        validate_text(&component.id, 32, "component.id")?;
        validate_text(&component.name, 120, "component.name")?;
        validate_text(&component.description, 600, "component.description")?;
        validate_text(&component.version, 64, "component.version")?;
        validate_text(&component.note, 600, "component.note")?;
        validate_https_url(&component.homepage, "component.homepage")?;
        if component.variants.is_empty() || component.variants.len() > MAX_VARIANTS {
            return Err(format!("catalog-invalid: variants for {}", component.id));
        }
        let mut variant_ids = HashSet::new();
        for variant in &component.variants {
            validate_identifier(&variant.id, 32, "variant.id")?;
            if !variant_ids.insert(variant.id.as_str()) {
                return Err(format!("catalog-invalid: duplicate variant {}", variant.id));
            }
            validate_text(&variant.label, 100, "variant.label")?;
            validate_https_url(&variant.url, "variant.url")?;
            if variant.sha256.len() != 64
                || !variant.sha256.bytes().all(|byte| byte.is_ascii_hexdigit())
            {
                return Err(format!("catalog-invalid: sha256 for {}", component.id));
            }
            if variant.size_bytes == 0 || variant.size_bytes > MAX_ARTIFACT_BYTES {
                return Err(format!("catalog-invalid: size for {}", component.id));
            }
        }
    }
    for item in &builtin {
        if !component_ids.contains(item.id.as_str()) {
            return Err(format!("catalog-invalid: missing component {}", item.id));
        }
    }
    Ok(())
}

fn validate_identifier(value: &str, max: usize, field: &str) -> Result<(), String> {
    if value.is_empty()
        || value.len() > max
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    {
        return Err(format!("catalog-invalid: {field}"));
    }
    Ok(())
}

fn validate_text(value: &str, max: usize, field: &str) -> Result<(), String> {
    if value.trim().is_empty() || value.len() > max || value.chars().any(char::is_control) {
        return Err(format!("catalog-invalid: {field}"));
    }
    Ok(())
}

fn validate_timestamp(value: &str) -> Result<(), String> {
    let bytes = value.as_bytes();
    let shape_ok = bytes.len() == 20
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes[10] == b'T'
        && bytes[13] == b':'
        && bytes[16] == b':'
        && bytes[19] == b'Z'
        && bytes.iter().enumerate().all(|(index, byte)| {
            !matches!(index, 4 | 7 | 10 | 13 | 16 | 19) == byte.is_ascii_digit()
        });
    if !shape_ok {
        return Err("catalog-invalid: generated_at".to_owned());
    }
    Ok(())
}

fn validate_https_url(raw: &str, field: &str) -> Result<(), String> {
    if raw.is_empty() || raw.len() > 2048 || raw.trim() != raw {
        return Err(format!("catalog-invalid: {field}"));
    }
    let parsed = reqwest::Url::parse(raw).map_err(|_| format!("catalog-invalid: {field}"))?;
    if parsed.scheme() != "https"
        || parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.fragment().is_some()
    {
        return Err(format!("catalog-invalid: {field}"));
    }
    Ok(())
}

fn fetch_catalog_bytes(source_url: &str) -> Result<Vec<u8>, String> {
    validate_source_url(source_url)?;
    let client = reqwest::blocking::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(20))
        .user_agent(format!("UAW/{}", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|_| "catalog-network:client".to_owned())?;
    let response = client
        .get(source_url)
        .header(reqwest::header::ACCEPT, "application/json")
        .header(reqwest::header::CACHE_CONTROL, "no-cache")
        .send()
        .map_err(|_| "catalog-network:request".to_owned())?;
    if !response.status().is_success() {
        return Err(format!("catalog-http:{}", response.status().as_u16()));
    }
    if response
        .content_length()
        .is_some_and(|length| length > MAX_CATALOG_BYTES as u64)
    {
        return Err("catalog-too-large".to_owned());
    }
    let mut bytes = Vec::new();
    response
        .take((MAX_CATALOG_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| "catalog-network:read".to_owned())?;
    if bytes.len() > MAX_CATALOG_BYTES {
        return Err("catalog-too-large".to_owned());
    }
    Ok(bytes)
}

fn load_active_payload(storage_root: &Path) -> Option<(Vec<u8>, CatalogPayload)> {
    let raw = read_limited(&active_catalog_path(storage_root), MAX_CATALOG_BYTES).ok()??;
    let payload = verify_with_trusted_keys(&raw).ok()?;
    Some((raw, payload))
}

/// Возвращает активный проверенный каталог. Повреждённый, просроченный по
/// подписи или отсутствующий кэш безопасно заменяется встроенным списком.
pub fn active_components(storage_root: &Path) -> Vec<ComponentSpec> {
    load_active_payload(storage_root)
        .map(|(_, payload)| payload.components)
        .unwrap_or_else(components)
}

fn collect_updates(storage_root: &Path, specs: &[ComponentSpec]) -> Vec<CatalogUpdate> {
    let states = component_states(storage_root);
    let mut updates = Vec::new();
    for spec in specs {
        let Some(state) = states.iter().find(|state| state.id == spec.id) else {
            continue;
        };
        if !state.installed
            || state.integrity != "ok"
            || state.version.as_deref() == Some(spec.version.as_str())
        {
            continue;
        }
        let size_bytes = state
            .variant
            .as_deref()
            .and_then(|variant| spec.variants.iter().find(|item| item.id == variant))
            .or_else(|| spec.variants.first())
            .map(|variant| variant.size_bytes)
            .unwrap_or(0);
        updates.push(CatalogUpdate {
            id: spec.id.clone(),
            name: spec.name.clone(),
            current_version: state.version.clone(),
            available_version: spec.version.clone(),
            size_bytes,
        });
    }
    updates
}

/// Возвращает состояние обновлений без сетевого запроса.
pub fn catalog_status(storage_root: &Path, source_url: Option<&str>) -> CatalogStatus {
    let active = load_active_payload(storage_root);
    let (catalog_version, generated_at, specs) = active
        .as_ref()
        .map(|(_, payload)| {
            (
                payload.catalog_version,
                Some(payload.generated_at.clone()),
                payload.components.as_slice(),
            )
        })
        .unwrap_or((0, None, &[][..]));
    let builtin;
    let specs = if specs.is_empty() {
        builtin = components();
        builtin.as_slice()
    } else {
        specs
    };
    let state =
        read_check_state(storage_root).filter(|state| state.catalog_version == catalog_version);
    CatalogStatus {
        source_configured: source_url.is_some(),
        source_url: source_url.map(str::to_owned),
        active_source: if catalog_version > 0 {
            "signed"
        } else {
            "builtin"
        }
        .to_owned(),
        catalog_version,
        generated_at,
        checked_at_unix_ms: state.as_ref().map(|item| item.checked_at_unix_ms),
        last_error: state.and_then(|item| item.last_error),
        updates: collect_updates(storage_root, specs),
    }
}

fn record_check_result(
    storage_root: &Path,
    catalog_version: u64,
    error: Option<String>,
) -> Result<u64, String> {
    let checked_at_unix_ms = now_unix_ms();
    write_check_state(
        storage_root,
        &CatalogCheckState {
            checked_at_unix_ms,
            catalog_version,
            last_error: error,
        },
    )?;
    Ok(checked_at_unix_ms)
}

/// Загружает подписанный каталог, проверяет подпись и схему, защищает от
/// отката версии и атомарно сохраняет принятый результат.
pub fn check_catalog(
    storage_root: &Path,
    source_url: Option<&str>,
) -> Result<CatalogCheckResult, String> {
    let source_url = source_url.ok_or_else(|| "catalog-source:not-configured".to_owned())?;
    let current = load_active_payload(storage_root);
    let fetched = match fetch_catalog_bytes(source_url)
        .and_then(|raw| verify_with_trusted_keys(&raw).map(|payload| (raw, payload)))
    {
        Ok(value) => value,
        Err(error) => {
            let version = current
                .as_ref()
                .map(|(_, payload)| payload.catalog_version)
                .unwrap_or(0);
            let _ = record_check_result(storage_root, version, Some(error.clone()));
            return Err(error);
        }
    };
    let (raw, payload) = fetched;
    if let Some((_, cached)) = &current {
        if payload.catalog_version < cached.catalog_version {
            let error = format!(
                "catalog-downgrade:{}:{}",
                cached.catalog_version, payload.catalog_version
            );
            let _ = record_check_result(storage_root, cached.catalog_version, Some(error.clone()));
            return Err(error);
        }
        if payload.catalog_version == cached.catalog_version && payload != *cached {
            let error = "catalog-conflict:same-version-different-payload".to_owned();
            let _ = record_check_result(storage_root, cached.catalog_version, Some(error.clone()));
            return Err(error);
        }
    }
    let changed = current
        .as_ref()
        .is_none_or(|(_, cached)| payload.catalog_version > cached.catalog_version);
    if changed {
        write_bytes_atomic(&active_catalog_path(storage_root), &raw)?;
    }
    let checked_at_unix_ms = record_check_result(storage_root, payload.catalog_version, None)?;
    let updates = collect_updates(storage_root, &payload.components);
    Ok(CatalogCheckResult {
        changed,
        catalog_version: payload.catalog_version,
        generated_at: payload.generated_at,
        checked_at_unix_ms,
        updates,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::net::TcpListener;
    use tempfile::TempDir;

    const TEST_PRIVATE_KEY: &str =
        "a62414c1d10d55b3f0345b1d864bd7a9d8a4d7177cc9e2e74fa9b22027de8c56";
    const TEST_X: &str = "d60c4b0fb92c1fea0a5c3480af7236a4453d2b7cb3b3c5a69d9badf37fa27988";
    const TEST_Y: &str = "a32d2fa45d75fdcb801af5de3dde0c88c60fb3af157dd68bb666245d020e9394";

    fn payload(version: u64) -> CatalogPayload {
        let mut specs = components();
        if let Some(ffmpeg) = specs.iter_mut().find(|item| item.id == "ffmpeg") {
            ffmpeg.version = format!("{version}.0.0");
        }
        CatalogPayload {
            catalog_schema_version: 1,
            release_channel: "stable".to_owned(),
            generated_at: "2026-12-24T12:00:00Z".to_owned(),
            catalog_version: version,
            signing_key_id: "uaw-catalog-test".to_owned(),
            components: specs,
        }
    }

    #[cfg(windows)]
    fn sign_test_hash(hash: &[u8]) -> [u8; 64] {
        use windows_sys::Win32::Security::Cryptography::{
            BCryptCloseAlgorithmProvider, BCryptDestroyKey, BCryptImportKeyPair,
            BCryptOpenAlgorithmProvider, BCryptSignHash, BCRYPT_ECCPRIVATE_BLOB,
            BCRYPT_ECDSA_P256_ALGORITHM, BCRYPT_ECDSA_PRIVATE_P256_MAGIC,
        };
        let x = decode_fixed_hex::<32>(TEST_X).unwrap();
        let y = decode_fixed_hex::<32>(TEST_Y).unwrap();
        let d = decode_fixed_hex::<32>(TEST_PRIVATE_KEY).unwrap();
        let mut algorithm = std::ptr::null_mut();
        assert!(
            unsafe {
                BCryptOpenAlgorithmProvider(
                    &mut algorithm,
                    BCRYPT_ECDSA_P256_ALGORITHM,
                    std::ptr::null(),
                    0,
                )
            } >= 0
        );
        let mut blob = Vec::with_capacity(104);
        blob.extend_from_slice(&BCRYPT_ECDSA_PRIVATE_P256_MAGIC.to_le_bytes());
        blob.extend_from_slice(&32u32.to_le_bytes());
        blob.extend_from_slice(&x);
        blob.extend_from_slice(&y);
        blob.extend_from_slice(&d);
        let mut key = std::ptr::null_mut();
        assert!(
            unsafe {
                BCryptImportKeyPair(
                    algorithm,
                    std::ptr::null_mut(),
                    BCRYPT_ECCPRIVATE_BLOB,
                    &mut key,
                    blob.as_ptr(),
                    blob.len() as u32,
                    0,
                )
            } >= 0
        );
        let mut signature = [0u8; 64];
        let mut written = 0u32;
        let status = unsafe {
            BCryptSignHash(
                key,
                std::ptr::null(),
                hash.as_ptr(),
                hash.len() as u32,
                signature.as_mut_ptr(),
                signature.len() as u32,
                &mut written,
                0,
            )
        };
        unsafe {
            BCryptDestroyKey(key);
            BCryptCloseAlgorithmProvider(algorithm, 0);
        }
        assert!(status >= 0);
        assert_eq!(written, 64);
        signature
    }

    #[cfg(windows)]
    fn to_hex(bytes: &[u8]) -> String {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut output = String::with_capacity(bytes.len() * 2);
        for byte in bytes {
            output.push(HEX[(byte >> 4) as usize] as char);
            output.push(HEX[(byte & 0x0f) as usize] as char);
        }
        output
    }

    #[cfg(windows)]
    fn signed_catalog(payload: &CatalogPayload) -> Vec<u8> {
        let payload_value = serde_json::to_value(payload).unwrap();
        let canonical = canonicalize_json(&payload_value).unwrap();
        let digest = Sha256::digest(&canonical);
        let signature = sign_test_hash(&digest);
        serde_json::to_vec(&serde_json::json!({
            "schema_version": 1,
            "signature_algorithm": CATALOG_SIGNATURE_ALGORITHM,
            "payload": payload_value,
            "signature": to_hex(&signature),
        }))
        .unwrap()
    }

    #[test]
    fn canonical_json_sorts_nested_keys() {
        let value = serde_json::json!({"z": 1, "a": {"y": 2, "b": [3, {"d": 4, "c": 5}]}});
        assert_eq!(
            String::from_utf8(canonicalize_json(&value).unwrap()).unwrap(),
            r#"{"a":{"b":[3,{"c":5,"d":4}],"y":2},"z":1}"#
        );
    }

    #[test]
    fn published_example_catalog_has_a_valid_production_signature() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../catalog/examples/components.catalog.json");
        let raw = fs::read(path).unwrap();
        let payload = verify_with_trusted_keys(&raw).unwrap();
        assert_eq!(payload.catalog_version, 2_026_122_401);
        assert_eq!(payload.signing_key_id, "uaw-catalog-2026-01");
    }

    #[test]
    fn source_urls_require_https_except_loopback_development_servers() {
        assert!(validate_source_url("https://updates.example/uaw/catalog.json").is_ok());
        assert!(validate_source_url("http://127.0.0.1:8080/catalog.json").is_ok());
        assert!(validate_source_url("http://localhost:8080/catalog.json").is_ok());
        assert!(validate_source_url("http://updates.example/catalog.json").is_err());
        assert!(validate_source_url("https://user:pass@updates.example/catalog.json").is_err());
    }

    #[cfg(windows)]
    #[test]
    fn signed_catalog_is_accepted_and_tampering_is_rejected() {
        let mut raw = signed_catalog(&payload(7));
        let verified = verify_with_trusted_keys(&raw).unwrap();
        assert_eq!(verified.catalog_version, 7);

        let position = raw
            .windows(5)
            .position(|window| window == b"7.0.0")
            .unwrap();
        raw[position] = b'6';
        assert!(verify_with_trusted_keys(&raw)
            .unwrap_err()
            .contains("catalog-signature:invalid"));
    }

    #[cfg(windows)]
    #[test]
    fn invalid_component_metadata_is_rejected_even_with_a_valid_signature() {
        let mut bad = payload(8);
        bad.components[0].variants[0].url = "http://example.com/archive.zip".to_owned();
        let error = verify_with_trusted_keys(&signed_catalog(&bad)).unwrap_err();
        assert!(error.contains("catalog-invalid: variant.url"));

        let mut duplicate = payload(9);
        duplicate.components[1].id = duplicate.components[0].id.clone();
        assert!(verify_with_trusted_keys(&signed_catalog(&duplicate)).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn active_catalog_changes_component_states_and_downgrade_is_rejected() {
        let root = TempDir::new().unwrap();
        let storage = root.path().join("data");
        fs::create_dir_all(storage.join("component-state")).unwrap();
        fs::create_dir_all(storage.join("engines").join("ffmpeg")).unwrap();
        fs::write(
            storage.join("engines").join("ffmpeg").join("ffmpeg.exe"),
            b"fixture",
        )
        .unwrap();
        fs::write(
            storage.join("component-state").join("ffmpeg.json"),
            serde_json::to_vec(&serde_json::json!({
                "id": "ffmpeg",
                "version": "9.0.2",
                "variant": "default",
                "sha256": "1".repeat(64),
                "executable": "ffmpeg.exe",
                "installed_at_unix_ms": 1,
                "previous": null
            }))
            .unwrap(),
        )
        .unwrap();

        let newer = signed_catalog(&payload(10));
        write_bytes_atomic(&active_catalog_path(&storage), &newer).unwrap();
        let specs = active_components(&storage);
        assert_eq!(
            specs
                .iter()
                .find(|item| item.id == "ffmpeg")
                .unwrap()
                .version,
            "10.0.0"
        );
        let status = catalog_status(&storage, None);
        assert_eq!(status.catalog_version, 10);
        assert_eq!(status.updates.len(), 1);
        assert_eq!(status.updates[0].id, "ffmpeg");

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let older = signed_catalog(&payload(9));
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 2048];
            let _ = stream.read(&mut request);
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                older.len()
            );
            stream.write_all(header.as_bytes()).unwrap();
            stream.write_all(&older).unwrap();
        });
        let error =
            check_catalog(&storage, Some(&format!("http://{address}/catalog.json"))).unwrap_err();
        server.join().unwrap();
        assert!(error.starts_with("catalog-downgrade:"));
        assert_eq!(active_components(&storage)[0].version, "10.0.0");
    }

    #[cfg(windows)]
    #[test]
    fn corrupt_cached_catalog_falls_back_to_builtin_catalog() {
        let root = TempDir::new().unwrap();
        let storage = root.path();
        write_bytes_atomic(&active_catalog_path(storage), b"not signed").unwrap();
        let specs = active_components(storage);
        assert_eq!(specs, components());
        let status = catalog_status(storage, None);
        assert_eq!(status.active_source, "builtin");
        assert_eq!(status.catalog_version, 0);
    }
}
