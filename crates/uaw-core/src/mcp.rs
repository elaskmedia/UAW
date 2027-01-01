use crate::process::{
    prepare_sandbox_directory, sandboxed_environment, ManagedProcess, ProcessSpec, SandboxPolicy,
};
use crate::secrets::{protect_secret, unprotect_secret};
use crate::security::StorageRoot;
use crate::tools::{InvokeToolInput, ToolGateway};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const MCP_MAX_RESPONSE_BYTES: usize = 1_048_576;
const MCP_CONTROL_TIMEOUT: Duration = Duration::from_secs(15);
const MCP_CALL_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Debug, Clone, Serialize)]
pub struct McpServerView {
    pub id: i64,
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    pub enabled: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SaveMcpServerInput {
    pub id: Option<i64>,
    pub name: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

fn default_enabled() -> bool {
    true
}

#[derive(Debug, Deserialize)]
pub struct McpCallInput {
    pub server_id: i64,
    pub tool: String,
    #[serde(default)]
    pub arguments: Value,
}

pub struct McpService {
    connection: Mutex<Connection>,
    cancellations: Mutex<HashMap<u64, (i64, Arc<AtomicBool>)>>,
    sequence: AtomicU64,
    workspace: PathBuf,
    sandbox_temp: PathBuf,
}

impl McpService {
    pub fn open(storage_root: &Path) -> Result<Self, String> {
        let root = StorageRoot::create(storage_root).map_err(|error| error.to_string())?;
        let database = root
            .resolve_for_write(Path::new("metadata/uaw.db"))
            .map_err(|error| error.to_string())?;
        let connection = Connection::open(database).map_err(|error| error.to_string())?;
        connection
            .busy_timeout(Duration::from_secs(5))
            .map_err(|error| error.to_string())?;
        connection
            .execute_batch("PRAGMA foreign_keys=ON; PRAGMA journal_mode=WAL;")
            .map_err(|error| error.to_string())?;
        let workspace = root.canonical().to_path_buf();
        let sandbox_temp = workspace.join("sandbox-tmp");
        // Startup must remain available even when the storage directory cannot
        // carry a Low mandatory label. The error is retried on each launch.
        let _ = prepare_sandbox_directory(&sandbox_temp);
        Ok(Self {
            connection: Mutex::new(connection),
            cancellations: Mutex::new(HashMap::new()),
            sequence: AtomicU64::new(1),
            workspace,
            sandbox_temp,
        })
    }

    pub fn list(&self) -> Result<Vec<McpServerView>, String> {
        let connection = self
            .connection
            .lock()
            .map_err(|_| "MCP lock poisoned".to_owned())?;
        let mut statement = connection
            .prepare(
                "SELECT id,name,command,args_json,enabled,args_cipher FROM mcp_servers ORDER BY id",
            )
            .map_err(|error| error.to_string())?;
        let rows = statement
            .query_map([], |row| {
                let args_json: String = row.get(3)?;
                let args_cipher: Option<Vec<u8>> = row.get(5)?;
                let args = args_cipher
                    .and_then(|bytes| unprotect_secret(&bytes).ok())
                    .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                    .or_else(|| serde_json::from_str(&args_json).ok())
                    .unwrap_or_default();
                Ok(McpServerView {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    command: row.get(2)?,
                    args,
                    enabled: row.get::<_, i64>(4)? != 0,
                })
            })
            .map_err(|error| error.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|error| error.to_string())
    }

    pub fn save(&self, input: SaveMcpServerInput) -> Result<McpServerView, String> {
        let name = input.name.trim();
        let command = input.command.trim();
        if name.is_empty() || command.is_empty() {
            return Err("MCP server name and command are required".to_owned());
        }
        if input.args.len() > 64 || input.args.iter().any(|arg| arg.contains('\0')) {
            return Err("invalid MCP server arguments".to_owned());
        }
        let args = serde_json::to_vec(&input.args).map_err(|error| error.to_string())?;
        let args_cipher = protect_secret(&args)?;
        let connection = self
            .connection
            .lock()
            .map_err(|_| "MCP lock poisoned".to_owned())?;
        if let Some(id) = input.id {
            connection
                .execute(
                    "UPDATE mcp_servers SET name=?1,command=?2,args_json='[]',args_cipher=?3,enabled=?4 WHERE id=?5",
                    params![name, command, args_cipher, if input.enabled { 1 } else { 0 }, id],
                )
                .map_err(|error| error.to_string())?;
            drop(connection);
        } else {
            connection.execute("INSERT INTO mcp_servers(name,command,args_json,args_cipher,enabled,created_at_unix_ms) VALUES(?1,?2,'[]',?3,?4,?5)", params![name, command, args_cipher, if input.enabled { 1 } else { 0 }, now_ms()]).map_err(|error| error.to_string())?;
            drop(connection);
        }
        self.list()?
            .into_iter()
            .find(|item| item.name == name)
            .ok_or_else(|| "saved MCP server was not found".to_owned())
    }

    pub fn delete(&self, id: i64) -> Result<(), String> {
        let connection = self
            .connection
            .lock()
            .map_err(|_| "MCP lock poisoned".to_owned())?;
        connection
            .execute("DELETE FROM mcp_servers WHERE id=?1", params![id])
            .map_err(|error| error.to_string())?;
        Ok(())
    }

    pub fn discover_tools(&self, server_id: i64) -> Result<Value, String> {
        let server = self
            .list()?
            .into_iter()
            .find(|item| item.id == server_id)
            .ok_or_else(|| "MCP server not found".to_owned())?;
        if !server.enabled {
            return Err("MCP server is disabled".to_owned());
        }
        let (operation, cancellation) = self.register_cancellation(server_id)?;
        let result = (|| {
            let mut client = McpClient::start(
                &server.command,
                &server.args,
                &self.workspace,
                &self.sandbox_temp,
            )?;
            client.initialize_cancellable(&cancellation)?;
            client.request_cancellable("tools/list", json!({}), MCP_CONTROL_TIMEOUT, &cancellation)
        })();
        self.remove_cancellation(operation);
        result
    }

    pub fn call_tool(&self, input: McpCallInput) -> Result<Value, String> {
        let server = self
            .list()?
            .into_iter()
            .find(|item| item.id == input.server_id)
            .ok_or_else(|| "MCP server not found".to_owned())?;
        if !server.enabled {
            return Err("MCP server is disabled".to_owned());
        }
        let (operation, cancellation) = self.register_cancellation(input.server_id)?;
        let result = (|| {
            let mut client = McpClient::start(
                &server.command,
                &server.args,
                &self.workspace,
                &self.sandbox_temp,
            )?;
            client.initialize_cancellable(&cancellation)?;
            client.request_cancellable(
                "tools/call",
                json!({"name": input.tool, "arguments": input.arguments}),
                MCP_CALL_TIMEOUT,
                &cancellation,
            )
        })();
        self.remove_cancellation(operation);
        result
    }

    /// Requests cooperative cancellation for every active operation of a server.
    /// Dropping the client after cancellation terminates its Job Object.
    pub fn cancel(&self, server_id: i64) -> Result<usize, String> {
        let cancellations = self
            .cancellations
            .lock()
            .map_err(|_| "MCP cancellation lock poisoned".to_owned())?;
        let mut cancelled = 0;
        for (registered_server, token) in cancellations.values() {
            if *registered_server == server_id {
                token.store(true, Ordering::SeqCst);
                cancelled += 1;
            }
        }
        Ok(cancelled)
    }

    fn register_cancellation(&self, server_id: i64) -> Result<(u64, Arc<AtomicBool>), String> {
        let operation = self.sequence.fetch_add(1, Ordering::Relaxed);
        let token = Arc::new(AtomicBool::new(false));
        self.cancellations
            .lock()
            .map_err(|_| "MCP cancellation lock poisoned".to_owned())?
            .insert(operation, (server_id, Arc::clone(&token)));
        Ok((operation, token))
    }

    fn remove_cancellation(&self, operation: u64) {
        if let Ok(mut cancellations) = self.cancellations.lock() {
            cancellations.remove(&operation);
        }
    }
}

struct McpClient {
    process: ManagedProcess,
    stdin: File,
    responses: Receiver<Result<String, String>>,
    sequence: u64,
}

impl McpClient {
    /// Starts an MCP server inside the restricted Low-integrity sandbox. The
    /// server receives a minimal environment, TEMP/TMP in a Low sandbox
    /// directory, the StorageRoot as cwd, and no inherited credentials.
    fn start(
        command: &str,
        args: &[String],
        workspace: &Path,
        sandbox_temp: &Path,
    ) -> Result<Self, String> {
        prepare_sandbox_directory(sandbox_temp)?;
        let mut process = ManagedProcess::spawn(&ProcessSpec {
            program: PathBuf::from(command),
            args: args.to_vec(),
            cwd: workspace.to_path_buf(),
            env: sandboxed_environment(sandbox_temp),
            sandbox: SandboxPolicy::Restricted,
        })
        .map_err(|error| format!("cannot start MCP server: {error}"))?;
        let stdin = process
            .take_stdin()
            .ok_or_else(|| "MCP stdin unavailable".to_owned())?;
        let stdout = process
            .take_stdout()
            .ok_or_else(|| "MCP stdout unavailable".to_owned())?;
        if let Some(mut stderr) = process.take_stderr() {
            // Drain stderr so a chatty server cannot block on a full pipe.
            thread::spawn(move || {
                let mut buffer = [0u8; 8192];
                while matches!(stderr.read(&mut buffer), Ok(read) if read > 0) {}
            });
        }
        let (sender, responses) = mpsc::channel();
        thread::spawn(move || read_mcp_lines(BufReader::new(stdout), sender));
        Ok(Self {
            process,
            stdin,
            responses,
            sequence: 1,
        })
    }

    fn send(&mut self, message: &Value) -> Result<(), String> {
        serde_json::to_writer(&mut self.stdin, message).map_err(|error| error.to_string())?;
        self.stdin
            .write_all(b"\n")
            .and_then(|_| self.stdin.flush())
            .map_err(|error| error.to_string())
    }

    fn request_cancellable(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
        cancellation: &AtomicBool,
    ) -> Result<Value, String> {
        let id = self.sequence;
        self.sequence += 1;
        self.send(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))?;
        loop {
            let line = receive_mcp_line(&self.responses, timeout, cancellation)?;
            let response: Value = serde_json::from_str(line.trim())
                .map_err(|error| format!("invalid MCP response: {error}"))?;
            if response.get("id").and_then(Value::as_u64) != Some(id) {
                continue;
            }
            if let Some(error) = response.get("error") {
                return Err(format!("MCP RPC error: {error}"));
            }
            return response
                .get("result")
                .cloned()
                .ok_or_else(|| "MCP response has no result".to_owned());
        }
    }

    fn initialize_cancellable(&mut self, cancellation: &AtomicBool) -> Result<(), String> {
        self.request_cancellable(
            "initialize",
            json!({"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"uaw","version":env!("CARGO_PKG_VERSION")}}),
            MCP_CONTROL_TIMEOUT,
            cancellation,
        )?;
        self.send(&json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
    }
}

fn receive_mcp_line(
    responses: &Receiver<Result<String, String>>,
    timeout: Duration,
    cancellation: &AtomicBool,
) -> Result<String, String> {
    let deadline = Instant::now() + timeout;
    loop {
        if cancellation.load(Ordering::SeqCst) {
            return Err("MCP operation cancelled by user".to_owned());
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(format!(
                "MCP response timed out after {} seconds",
                timeout.as_secs()
            ));
        }
        match responses.recv_timeout(remaining.min(Duration::from_millis(50))) {
            Ok(result) => return result,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err("MCP server closed stdout before responding".to_owned())
            }
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
        }
    }
}

impl Drop for McpClient {
    fn drop(&mut self) {
        let _ = self.process.terminate_tree();
    }
}

fn read_mcp_lines<R: BufRead>(mut reader: R, sender: mpsc::Sender<Result<String, String>>) {
    loop {
        let mut line = Vec::new();
        loop {
            let available = match reader.fill_buf() {
                Ok(value) => value,
                Err(error) => {
                    let _ = sender.send(Err(error.to_string()));
                    return;
                }
            };
            if available.is_empty() {
                if !line.is_empty() {
                    let _ = sender.send(Err(
                        "MCP server closed stdout in the middle of a response".to_owned(),
                    ));
                }
                return;
            }
            let newline = available.iter().position(|byte| *byte == b'\n');
            let take = newline.unwrap_or(available.len());
            if line.len().saturating_add(take) > MCP_MAX_RESPONSE_BYTES {
                let _ = sender.send(Err("MCP response exceeds 1 MiB limit".to_owned()));
                return;
            }
            line.extend_from_slice(&available[..take]);
            reader.consume(if newline.is_some() { take + 1 } else { take });
            if newline.is_some() {
                break;
            }
        }
        let value = String::from_utf8(line).map_err(|error| error.to_string());
        if sender.send(value).is_err() {
            return;
        }
    }
}

/// Handles one MCP JSON-RPC request. The UAW server exposes only the guarded Tool Gateway.
pub fn handle_server_request(gateway: &ToolGateway, request: &Value) -> Option<Value> {
    let id = request.get("id").cloned();
    let method = request.get("method").and_then(Value::as_str).unwrap_or("");
    id.as_ref()?;
    let result: Result<Value, String> = match method {
        "initialize" => Ok(
            json!({"protocolVersion":"2025-03-26","capabilities":{"tools":{}},"serverInfo":{"name":"uaw-tool-gateway","version":env!("CARGO_PKG_VERSION")}}),
        ),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(
            json!({"tools": gateway.list_tools().into_iter().filter(|tool| tool.permission != "deny").map(|tool| json!({"name":tool.name,"description":tool.description,"inputSchema":{"type":"object","properties":{"path":{"type":"string"},"content":{"type":"string"}}}})).collect::<Vec<_>>()}),
        ),
        "tools/call" => {
            let params = request.get("params").cloned().unwrap_or(Value::Null);
            let arguments = params.get("arguments").cloned().unwrap_or(Value::Null);
            let input = InvokeToolInput {
                tool: params
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                path: arguments
                    .get("path")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned),
                content: arguments
                    .get("content")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned),
            };
            gateway.invoke(input).map(|outcome| json!({"content":[{"type":"text","text":serde_json::to_string(&outcome).unwrap_or_default()}],"isError": outcome.status == "denied"}))
        }
        _ => Err(format!("unknown MCP method: {method}")),
    };
    Some(match result {
        Ok(value) => json!({"jsonrpc":"2.0","id":id,"result":value}),
        Err(message) => json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":message}}),
    })
}

/// Serves newline-delimited MCP JSON-RPC over the supplied streams.
pub fn serve_mcp_stdio<R: BufRead, W: Write>(
    gateway: &ToolGateway,
    reader: &mut R,
    writer: &mut W,
) -> Result<(), String> {
    let mut line = String::new();
    loop {
        line.clear();
        let bytes = reader
            .read_line(&mut line)
            .map_err(|error| error.to_string())?;
        if bytes == 0 {
            return Ok(());
        }
        if line.len() > 1_048_576 {
            return Err("MCP request exceeds 1 MiB".to_owned());
        }
        let request: Value = match serde_json::from_str(line.trim()) {
            Ok(value) => value,
            Err(_) => {
                writeln!(writer, "{}", json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"Parse error"}})).map_err(|error| error.to_string())?;
                writer.flush().map_err(|error| error.to_string())?;
                continue;
            }
        };
        if let Some(response) = handle_server_request(gateway, &request) {
            writeln!(writer, "{}", response).map_err(|error| error.to_string())?;
            writer.flush().map_err(|error| error.to_string())?;
        }
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Database;
    use std::io::Cursor;
    use tempfile::tempdir;

    #[test]
    fn uaw_mcp_server_lists_and_guards_gateway_tools() {
        let directory = tempdir().unwrap();
        let root = directory.path().join("data");
        Database::open(&root.join("metadata/uaw.db")).unwrap();
        let gateway = ToolGateway::open(&root).unwrap();
        let listed = handle_server_request(
            &gateway,
            &json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}),
        )
        .unwrap();
        let names = listed["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|tool| tool["name"].as_str())
            .collect::<Vec<_>>();
        assert!(names.contains(&"project.read_text"));
        assert!(!names.contains(&"command.execute"));
        let denied = handle_server_request(&gateway, &json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"command.execute","arguments":{}}})).unwrap();
        assert_eq!(denied["result"]["isError"], true);
    }

    #[test]
    fn mcp_arguments_are_encrypted_at_rest_and_round_trip() {
        let directory = tempdir().unwrap();
        let root = directory.path().join("data");
        Database::open(&root.join("metadata/uaw.db")).unwrap();
        let service = McpService::open(&root).unwrap();
        let saved = service
            .save(SaveMcpServerInput {
                id: None,
                name: "test".to_owned(),
                command: "example.exe".to_owned(),
                args: vec!["--token=TOP_SECRET_MCP_9182".to_owned()],
                enabled: true,
            })
            .unwrap();
        assert_eq!(saved.args[0], "--token=TOP_SECRET_MCP_9182");
        let connection = service.connection.lock().unwrap();
        let stored: String = connection
            .query_row(
                "SELECT args_json FROM mcp_servers WHERE id=?1",
                params![saved.id],
                |row| row.get(0),
            )
            .unwrap();
        assert!(!stored.contains("TOP_SECRET_MCP_9182"));
    }

    #[test]
    fn mcp_stdio_transport_answers_and_ignores_notifications() {
        let directory = tempdir().unwrap();
        let root = directory.path().join("data");
        Database::open(&root.join("metadata/uaw.db")).unwrap();
        let gateway = ToolGateway::open(&root).unwrap();
        let mut input = Cursor::new(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"ping\"}\n");
        let mut output = Vec::new();
        serve_mcp_stdio(&gateway, &mut input, &mut output).unwrap();
        let lines: Vec<Value> = String::from_utf8(output)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0]["id"], 7);
    }

    #[test]
    fn mcp_reader_rejects_oversized_response_without_unbounded_buffer() {
        let oversized = format!("{}\n", "x".repeat(MCP_MAX_RESPONSE_BYTES + 1));
        let (sender, receiver) = mpsc::channel();
        read_mcp_lines(Cursor::new(oversized.as_bytes()), sender);
        let result = receiver.recv().unwrap();
        assert!(result.unwrap_err().contains("exceeds 1 MiB"));
    }

    #[test]
    fn cancellation_registry_targets_only_the_requested_server() {
        let directory = tempdir().unwrap();
        let root = directory.path().join("data");
        Database::open(&root.join("metadata/uaw.db")).unwrap();
        let service = McpService::open(&root).unwrap();
        let (operation, token) = service.register_cancellation(7).unwrap();

        assert_eq!(service.cancel(8).unwrap(), 0);
        assert!(!token.load(Ordering::SeqCst));
        assert_eq!(service.cancel(7).unwrap(), 1);
        assert!(token.load(Ordering::SeqCst));

        service.remove_cancellation(operation);
        assert_eq!(service.cancel(7).unwrap(), 0);
    }

    #[test]
    fn pending_response_is_interrupted_by_cancellation() {
        let (_sender, responses) = mpsc::channel::<Result<String, String>>();
        let cancellation = Arc::new(AtomicBool::new(false));
        let signal = Arc::clone(&cancellation);
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(30));
            signal.store(true, Ordering::SeqCst);
        });

        let started = Instant::now();
        let error =
            receive_mcp_line(&responses, Duration::from_secs(5), &cancellation).unwrap_err();
        assert!(error.contains("cancelled by user"));
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn unavailable_sandbox_does_not_abort_mcp_service_startup() {
        let directory = tempdir().unwrap();
        let root = directory.path().join("data");
        Database::open(&root.join("metadata/uaw.db")).unwrap();
        std::fs::write(root.join("sandbox-tmp"), b"not a directory").unwrap();
        McpService::open(&root).expect("MCP service still opens");
    }
}
