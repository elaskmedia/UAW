use crate::security::StorageRoot;
use reqwest::blocking::Client;
use reqwest::header::CONTENT_TYPE;
use reqwest::Url;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::RwLock;
use std::time::Duration;

const MAX_COMFY_OUTPUTS: usize = 32;
const MAX_COMFY_OUTPUT_BYTES: u64 = 50 * 1024 * 1024;
const MAX_COMFY_TOTAL_BYTES: u64 = 128 * 1024 * 1024;
const MAX_COMFY_JSON_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Debug, Clone, Serialize)]
pub struct ComfyOutputFile {
    pub relative_path: String,
    pub node_id: String,
    pub content_type: String,
    pub bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ComfyOutputCollection {
    pub prompt_id: String,
    pub files: Vec<ComfyOutputFile>,
    pub warnings: Vec<String>,
}

pub struct ComfyService {
    endpoint: RwLock<Option<Url>>,
    default_endpoint: Option<Url>,
    client: Client,
    storage: Option<StorageRoot>,
}

impl ComfyService {
    pub fn from_environment() -> Result<Self, String> {
        Self::build(environment_endpoint()?, None)
    }

    pub fn from_environment_with_storage(storage_root: &Path) -> Result<Self, String> {
        let storage = StorageRoot::create(storage_root).map_err(|error| error.to_string())?;
        Self::build(environment_endpoint()?, Some(storage))
    }

    pub fn new(endpoint: Option<Url>) -> Result<Self, String> {
        Self::build(endpoint, None)
    }

    pub fn with_storage(endpoint: Option<Url>, storage_root: &Path) -> Result<Self, String> {
        let storage = StorageRoot::create(storage_root).map_err(|error| error.to_string())?;
        Self::build(endpoint, Some(storage))
    }

    fn build(endpoint: Option<Url>, storage: Option<StorageRoot>) -> Result<Self, String> {
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(120))
            .build()
            .map_err(|error| error.to_string())?;
        Ok(Self {
            default_endpoint: endpoint.clone(),
            endpoint: RwLock::new(endpoint),
            client,
            storage,
        })
    }

    pub fn capability(&self) -> Value {
        let endpoint = self
            .endpoint
            .read()
            .ok()
            .and_then(|value| value.as_ref().map(|url| url.as_str().to_owned()));
        json!({"available": endpoint.is_some(), "endpoint": endpoint, "scope": "loopback only"})
    }

    /// Switches the adapter to the loopback endpoint of a server started by
    /// UAW. Passing `None` restores the endpoint supplied at application start.
    pub fn set_managed_endpoint(&self, endpoint: Option<&str>) -> Result<(), String> {
        let validated = endpoint.map(validate_endpoint).transpose()?;
        let mut current = self
            .endpoint
            .write()
            .map_err(|_| "ComfyUI endpoint lock poisoned".to_owned())?;
        *current = validated;
        Ok(())
    }

    pub fn reset_managed_endpoint(&self) {
        if let Ok(mut current) = self.endpoint.write() {
            *current = self.default_endpoint.clone();
        }
    }

    pub fn system_stats(&self) -> Result<Value, String> {
        let url = self.url("system_stats")?;
        let response = self
            .client
            .get(url)
            .send()
            .map_err(|error| format!("ComfyUI connection failed: {error}"))?;
        parse_comfy_json(response, "system_stats")
    }

    pub fn queue(&self) -> Result<Value, String> {
        let url = self.url("queue")?;
        let response = self
            .client
            .get(url)
            .send()
            .map_err(|error| format!("ComfyUI connection failed: {error}"))?;
        parse_comfy_json(response, "queue")
    }

    pub fn submit(&self, workflow: Value) -> Result<Value, String> {
        if !workflow.is_object() {
            return Err("ComfyUI workflow must be a JSON object".to_owned());
        }
        let url = self.url("prompt")?;
        let response = self
            .client
            .post(url)
            .json(&json!({"prompt":workflow,"client_id":"uaw-core"}))
            .send()
            .map_err(|error| format!("ComfyUI connection failed: {error}"))?;
        let value = parse_comfy_json(response, "prompt")?;
        if value.get("prompt_id").and_then(Value::as_str).is_none() {
            return Err("ComfyUI response has no prompt_id".to_owned());
        }
        Ok(value)
    }

    pub fn history(&self, prompt_id: &str) -> Result<Value, String> {
        if prompt_id.is_empty()
            || !prompt_id
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || character == '-')
        {
            return Err("invalid ComfyUI prompt id".to_owned());
        }
        let url = self.url(&format!("history/{prompt_id}"))?;
        let response = self
            .client
            .get(url)
            .send()
            .map_err(|error| format!("ComfyUI connection failed: {error}"))?;
        parse_comfy_json(response, "history")
    }

    pub fn interrupt(&self) -> Result<Value, String> {
        let url = self.url("interrupt")?;
        let response = self
            .client
            .post(url)
            .send()
            .map_err(|error| format!("ComfyUI connection failed: {error}"))?
            .error_for_status()
            .map_err(|error| format!("ComfyUI returned an error: {error}"))?;
        Ok(json!({"interrupted":true,"status":response.status().as_u16()}))
    }

    /// Downloads completed image outputs into the UAW storage root. The ComfyUI
    /// process is not allowed to choose an arbitrary local destination path.
    pub fn collect_outputs(&self, prompt_id: &str) -> Result<ComfyOutputCollection, String> {
        validate_prompt_id(prompt_id)?;
        self.url(&format!("history/{prompt_id}"))?;
        let storage = self.storage.as_ref().ok_or_else(|| {
            "ComfyUI output storage is not configured for this service instance".to_owned()
        })?;
        let history = self.history(prompt_id)?;
        let entry = history
            .get(prompt_id)
            .filter(|value| value.is_object())
            .ok_or_else(|| "ComfyUI history is not ready for this prompt".to_owned())?;
        let outputs = entry
            .get("outputs")
            .and_then(Value::as_object)
            .ok_or_else(|| "ComfyUI history has no outputs object".to_owned())?;

        let mut warnings = Vec::new();
        let mut files = Vec::new();
        let mut seen = BTreeSet::new();
        let mut total_bytes = 0u64;
        let mut candidates = 0usize;
        for (node_id, node_output) in outputs {
            let images = node_output
                .get("images")
                .and_then(Value::as_array)
                .into_iter()
                .flatten();
            for image in images {
                candidates += 1;
                if candidates > MAX_COMFY_OUTPUTS {
                    warnings.push(format!(
                        "output limit reached: only the first {MAX_COMFY_OUTPUTS} images were considered"
                    ));
                    break;
                }
                let filename = image.get("filename").and_then(Value::as_str).unwrap_or("");
                let subfolder = image.get("subfolder").and_then(Value::as_str).unwrap_or("");
                let kind = image
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("output");
                if kind != "output" {
                    continue;
                }
                let label = format!("node {node_id}/{filename}");
                if !safe_node_id(node_id) {
                    warnings.push(format!("{label}: unsafe ComfyUI node id"));
                    continue;
                }
                let output_relative =
                    match safe_output_relative(prompt_id, node_id, subfolder, filename) {
                        Ok(path) => path,
                        Err(error) => {
                            warnings.push(format!("{label}: {error}"));
                            continue;
                        }
                    };
                if let Err(error) = storage.resolve_for_write(&output_relative) {
                    warnings.push(format!("{label}: unsafe destination: {error}"));
                    continue;
                }
                if !seen.insert(output_relative.clone()) {
                    warnings.push(format!("{label}: duplicate output path was skipped"));
                    continue;
                }
                match self.download_output(
                    storage,
                    &output_relative,
                    filename,
                    subfolder,
                    kind,
                    MAX_COMFY_TOTAL_BYTES.saturating_sub(total_bytes),
                ) {
                    Ok((bytes, content_type)) => {
                        total_bytes += bytes;
                        files.push(ComfyOutputFile {
                            relative_path: slash_path(&output_relative),
                            node_id: node_id.clone(),
                            content_type,
                            bytes,
                        });
                    }
                    Err(error) => warnings.push(format!("{label}: {error}")),
                }
            }
        }
        if files.is_empty() {
            return Err(if warnings.is_empty() {
                "ComfyUI history contains no completed output images".to_owned()
            } else {
                format!("no ComfyUI outputs were saved: {}", warnings.join("; "))
            });
        }
        Ok(ComfyOutputCollection {
            prompt_id: prompt_id.to_owned(),
            files,
            warnings,
        })
    }

    fn download_output(
        &self,
        storage: &StorageRoot,
        destination: &Path,
        filename: &str,
        subfolder: &str,
        kind: &str,
        remaining_total: u64,
    ) -> Result<(u64, String), String> {
        let limit = MAX_COMFY_OUTPUT_BYTES.min(remaining_total);
        if limit == 0 {
            return Err("total output download limit reached".to_owned());
        }
        let mut url = self.url("view")?;
        url.query_pairs_mut()
            .append_pair("filename", filename)
            .append_pair("subfolder", subfolder)
            .append_pair("type", kind);
        let mut response = self
            .client
            .get(url)
            .send()
            .map_err(|error| format!("download failed: {error}"))?;
        if !response.status().is_success() {
            return Err(format!("download returned HTTP {}", response.status()));
        }
        let content_type = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if !content_type.starts_with("image/") {
            return Err("ComfyUI output is not an image".to_owned());
        }
        if response
            .content_length()
            .is_some_and(|length| length > limit)
        {
            return Err("ComfyUI output exceeds the download size limit".to_owned());
        }
        let mut bytes = Vec::new();
        (&mut response)
            .take(limit + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| format!("download read failed: {error}"))?;
        if bytes.len() as u64 > limit {
            return Err("ComfyUI output exceeds the download size limit".to_owned());
        }
        let mut file = storage
            .open_write_file(destination, false)
            .map_err(|error| format!("cannot create output file: {error}"))?;
        file.write_all(&bytes)
            .and_then(|_| file.flush())
            .map_err(|error| format!("cannot save output file: {error}"))?;
        Ok((bytes.len() as u64, content_type))
    }

    fn url(&self, suffix: &str) -> Result<Url, String> {
        let endpoint = self
            .endpoint
            .read()
            .map_err(|_| "ComfyUI endpoint lock poisoned".to_owned())?
            .clone()
            .ok_or_else(|| {
                "ComfyUI не настроен. Задайте COMFYUI_URL с loopback-адресом.".to_owned()
            })?;
        let mut base = endpoint.as_str().trim_end_matches('/').to_owned();
        base.push('/');
        base.push_str(suffix);
        Url::parse(&base).map_err(|error| error.to_string())
    }
}

fn environment_endpoint() -> Result<Option<Url>, String> {
    std::env::var("COMFYUI_URL")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .map(|value| validate_endpoint(&value))
        .transpose()
}

fn parse_comfy_json(
    mut response: reqwest::blocking::Response,
    operation: &str,
) -> Result<Value, String> {
    if !response.status().is_success() {
        return Err(format!(
            "ComfyUI {operation} returned HTTP {}",
            response.status()
        ));
    }
    let mut bytes = Vec::new();
    (&mut response)
        .take(MAX_COMFY_JSON_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("ComfyUI response read failed: {error}"))?;
    if bytes.len() as u64 > MAX_COMFY_JSON_BYTES {
        return Err("ComfyUI response exceeds 4 MiB".to_owned());
    }
    serde_json::from_slice(&bytes).map_err(|error| format!("invalid ComfyUI response: {error}"))
}

fn validate_prompt_id(prompt_id: &str) -> Result<(), String> {
    if prompt_id.is_empty()
        || prompt_id.len() > 128
        || !prompt_id
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '-')
    {
        return Err("invalid ComfyUI prompt id".to_owned());
    }
    Ok(())
}

fn safe_node_id(node_id: &str) -> bool {
    !node_id.is_empty()
        && node_id.len() <= 64
        && node_id
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '_' | '-'))
}

fn safe_output_relative(
    prompt_id: &str,
    node_id: &str,
    subfolder: &str,
    filename: &str,
) -> Result<PathBuf, String> {
    if filename.is_empty() || filename.len() > 255 {
        return Err("invalid output filename".to_owned());
    }
    let mut filename_components = Path::new(filename).components();
    if !matches!(filename_components.next(), Some(Component::Normal(_)))
        || filename_components.next().is_some()
    {
        return Err("output filename must be a single path component".to_owned());
    }
    let subfolder = Path::new(subfolder);
    if subfolder.is_absolute() {
        return Err("output subfolder must be relative".to_owned());
    }
    let relative = Path::new("media")
        .join("comfy")
        .join(prompt_id)
        .join(node_id)
        .join(subfolder)
        .join(filename);
    if relative
        .components()
        .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err("unsafe output path".to_owned());
    }
    Ok(relative)
}

fn slash_path(path: &Path) -> String {
    path.components()
        .filter_map(|component| match component {
            Component::Normal(value) => Some(value.to_string_lossy()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

pub fn validate_endpoint(value: &str) -> Result<Url, String> {
    let url = Url::parse(value.trim()).map_err(|error| format!("invalid ComfyUI URL: {error}"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("ComfyUI URL must use HTTP or HTTPS".to_owned());
    }
    if !matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "::1")) {
        return Err("ComfyUI URL must use a loopback host".to_owned());
    }
    if url.username() != "" || url.password().is_some() {
        return Err("credentials are not allowed in ComfyUI URL".to_owned());
    }
    Ok(url)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;
    #[test]
    fn comfy_adapter_is_loopback_only_and_fails_cleanly_without_endpoint() {
        assert!(validate_endpoint("http://127.0.0.1:8188").is_ok());
        assert!(validate_endpoint("http://192.168.1.20:8188").is_err());
        assert!(validate_endpoint("file:///C:/secret").is_err());
        let service = ComfyService::new(None).unwrap();
        assert!(service
            .submit(json!({"1":{}}))
            .unwrap_err()
            .contains("не настроен"));
    }

    #[test]
    fn completed_images_are_saved_inside_storage_and_bad_paths_are_reported() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::thread;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let history = json!({
                "prompt-1": {
                    "outputs": {
                        "1": {"images": [{"filename": "result.png", "subfolder": "nested", "type": "output"}]},
                        "2": {"images": [{"filename": "../escape.png", "subfolder": "", "type": "output"}]}
                    }
                }
            })
            .to_string();
            for expected in ["/history/prompt-1", "/view?"] {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = Vec::new();
                let mut buffer = [0u8; 4096];
                while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                    let read = stream.read(&mut buffer).unwrap();
                    if read == 0 {
                        break;
                    }
                    request.extend_from_slice(&buffer[..read]);
                }
                let text = String::from_utf8_lossy(&request);
                let request_line = text.lines().next().unwrap();
                assert!(request_line.contains(expected), "{request_line}");
                let (content_type, body): (&str, &[u8]) = if expected == "/view?" {
                    ("image/png", b"\x89PNG\r\n\x1a\n")
                } else {
                    ("application/json", history.as_bytes())
                };
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                )
                .unwrap();
                stream.write_all(body).unwrap();
                stream.flush().unwrap();
            }
        });

        let directory = tempdir().unwrap();
        let root = directory.path().join("data");
        let service = ComfyService::with_storage(
            Some(validate_endpoint(&format!("http://{address}")).unwrap()),
            &root,
        )
        .unwrap();
        let collected = service.collect_outputs("prompt-1").unwrap();
        server.join().unwrap();

        assert_eq!(collected.files.len(), 1);
        assert_eq!(collected.files[0].content_type, "image/png");
        assert_eq!(
            collected.files[0].relative_path,
            "media/comfy/prompt-1/1/nested/result.png"
        );
        assert_eq!(
            std::fs::read(root.join("media/comfy/prompt-1/1/nested/result.png")).unwrap(),
            b"\x89PNG\r\n\x1a\n"
        );
        assert_eq!(collected.warnings.len(), 1);
        assert!(collected.warnings[0].contains("output filename"));
        assert!(!root.join("media/comfy/prompt-1/escape.png").exists());
    }
}
