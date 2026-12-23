use std::io::{self, BufReader, BufWriter};
use std::path::PathBuf;
use uaw_core::db::Database;
use uaw_core::mcp::serve_mcp_stdio;
use uaw_core::tools::ToolGateway;

fn main() {
    if let Err(error) = run() {
        eprintln!("uaw-mcp-server: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let mut arguments = std::env::args_os().skip(1);
    let flag = arguments
        .next()
        .ok_or_else(|| "usage: uaw-mcp-server --storage-root <absolute-path>".to_owned())?;
    if flag != "--storage-root" {
        return Err("only --storage-root is supported".to_owned());
    }
    let root = PathBuf::from(
        arguments
            .next()
            .ok_or_else(|| "storage root is required".to_owned())?,
    );
    if arguments.next().is_some() || !root.is_absolute() {
        return Err("storage root must be one absolute path".to_owned());
    }
    Database::open(&root.join("metadata/uaw.db")).map_err(|error| error.to_string())?;
    let gateway = ToolGateway::open(&root)?;
    let stdin = io::stdin();
    let stdout = io::stdout();
    serve_mcp_stdio(
        &gateway,
        &mut BufReader::new(stdin.lock()),
        &mut BufWriter::new(stdout.lock()),
    )
}
