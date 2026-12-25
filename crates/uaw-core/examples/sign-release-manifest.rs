//! Подписывает манифест полного офлайн-комплекта ключом издателя.
//! Запускается только на машине издателя и не входит в Desktop-сборку.

use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::PathBuf;
use uaw_core::catalog::{canonicalize_json, verify_trusted_p256};
use uaw_core::distribution::{
    validate_distribution_manifest, DistributionManifest, DISTRIBUTION_SCHEMA_VERSION,
    DISTRIBUTION_SIGNATURE_ALGORITHM,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PublisherKey {
    key_id: String,
    x: String,
    y: String,
    d: String,
}

struct Options {
    key: PathBuf,
    input: PathBuf,
    output: PathBuf,
}

fn parse_options() -> Result<Options, String> {
    let mut args = std::env::args().skip(1);
    let mut key = None;
    let mut input = None;
    let mut output = None;
    while let Some(argument) = args.next() {
        let slot = match argument.as_str() {
            "--key" => &mut key,
            "--input" => &mut input,
            "--output" => &mut output,
            _ => return Err(format!("unknown argument: {argument}")),
        };
        *slot = Some(PathBuf::from(
            args.next()
                .ok_or_else(|| format!("missing value for {argument}"))?,
        ));
    }
    Ok(Options {
        key: key.ok_or_else(|| "--key is required".to_owned())?,
        input: input.ok_or_else(|| "--input is required".to_owned())?,
        output: output.ok_or_else(|| "--output is required".to_owned())?,
    })
}

fn decode_fixed_hex<const N: usize>(raw: &str) -> Result<[u8; N], String> {
    if raw.len() != N * 2 || !raw.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("publisher key has an invalid field length".to_owned());
    }
    let mut output = [0u8; N];
    let (chunks, _) = raw.as_bytes().as_chunks::<2>();
    for (index, chunk) in chunks.iter().enumerate() {
        let high = (chunk[0] as char)
            .to_digit(16)
            .ok_or_else(|| "publisher key is not hexadecimal".to_owned())? as u8;
        let low = (chunk[1] as char)
            .to_digit(16)
            .ok_or_else(|| "publisher key is not hexadecimal".to_owned())? as u8;
        output[index] = (high << 4) | low;
    }
    Ok(output)
}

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
fn sign_p256_sha256(key: &PublisherKey, payload: &[u8]) -> Result<[u8; 64], String> {
    use windows_sys::Win32::Security::Cryptography::{
        BCryptCloseAlgorithmProvider, BCryptDestroyKey, BCryptImportKeyPair,
        BCryptOpenAlgorithmProvider, BCryptSignHash, BCRYPT_ECCPRIVATE_BLOB,
        BCRYPT_ECDSA_P256_ALGORITHM, BCRYPT_ECDSA_PRIVATE_P256_MAGIC,
    };
    let x = decode_fixed_hex::<32>(&key.x)?;
    let y = decode_fixed_hex::<32>(&key.y)?;
    let d = decode_fixed_hex::<32>(&key.d)?;
    let digest = Sha256::digest(payload);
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
        return Err(format!("cannot open signing provider: 0x{status:08x}"));
    }
    let mut blob = Vec::with_capacity(104);
    blob.extend_from_slice(&BCRYPT_ECDSA_PRIVATE_P256_MAGIC.to_le_bytes());
    blob.extend_from_slice(&32u32.to_le_bytes());
    blob.extend_from_slice(&x);
    blob.extend_from_slice(&y);
    blob.extend_from_slice(&d);
    let mut key_handle = std::ptr::null_mut();
    let import_status = unsafe {
        BCryptImportKeyPair(
            algorithm,
            std::ptr::null_mut(),
            BCRYPT_ECCPRIVATE_BLOB,
            &mut key_handle,
            blob.as_ptr(),
            blob.len() as u32,
            0,
        )
    };
    if import_status < 0 {
        unsafe { BCryptCloseAlgorithmProvider(algorithm, 0) };
        return Err(format!("cannot import signing key: 0x{import_status:08x}"));
    }
    let mut signature = [0u8; 64];
    let mut written = 0u32;
    let sign_status = unsafe {
        BCryptSignHash(
            key_handle,
            std::ptr::null(),
            digest.as_ptr(),
            digest.len() as u32,
            signature.as_mut_ptr(),
            signature.len() as u32,
            &mut written,
            0,
        )
    };
    unsafe {
        BCryptDestroyKey(key_handle);
        BCryptCloseAlgorithmProvider(algorithm, 0);
    }
    if sign_status < 0 || written != 64 {
        return Err("Windows could not sign the distribution manifest".to_owned());
    }
    Ok(signature)
}

#[cfg(not(windows))]
fn sign_p256_sha256(_key: &PublisherKey, _payload: &[u8]) -> Result<[u8; 64], String> {
    Err("distribution signing currently runs on Windows only".to_owned())
}

fn run() -> Result<(), String> {
    let options = parse_options()?;
    let key: PublisherKey = serde_json::from_slice(
        &fs::read(&options.key).map_err(|error| format!("cannot read key: {error}"))?,
    )
    .map_err(|error| format!("cannot parse key: {error}"))?;
    let payload_value: Value = serde_json::from_slice(
        &fs::read(&options.input).map_err(|error| format!("cannot read payload: {error}"))?,
    )
    .map_err(|error| format!("cannot parse payload: {error}"))?;
    let manifest: DistributionManifest = serde_json::from_value(payload_value.clone())
        .map_err(|error| format!("payload does not match distribution schema: {error}"))?;
    validate_distribution_manifest(&manifest)?;
    if manifest.signing_key_id != key.key_id {
        return Err("manifest signing_key_id does not match the private key".to_owned());
    }
    let canonical = canonicalize_json(&payload_value)?;
    let signature = sign_p256_sha256(&key, &canonical)?;
    let signature_hex = to_hex(&signature);
    verify_trusted_p256(&payload_value, &signature_hex, &key.key_id)?;
    let envelope = serde_json::json!({
        "schema_version": DISTRIBUTION_SCHEMA_VERSION,
        "signature_algorithm": DISTRIBUTION_SIGNATURE_ALGORITHM,
        "payload": payload_value,
        "signature": signature_hex,
    });
    if let Some(parent) = options.output.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("cannot create output folder: {error}"))?;
    }
    fs::write(
        &options.output,
        serde_json::to_vec_pretty(&envelope).map_err(|error| error.to_string())?,
    )
    .map_err(|error| format!("cannot write signed manifest: {error}"))?;
    println!(
        "signed offline distribution {} -> {}",
        manifest.app_version,
        options.output.display()
    );
    Ok(())
}

fn main() {
    if let Err(error) = run() {
        eprintln!("sign-release-manifest: {error}");
        std::process::exit(1);
    }
}
