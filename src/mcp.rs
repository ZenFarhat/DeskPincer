//! Serves the desktop tools to the provider over MCP.
//!
//! The provider starts `deskpincer mcp-bridge <socket>`, which only copies bytes to the running
//! app. The app does the work itself, because it is the one with the system permissions.

use crate::process::{parent, peer_pid, UnixListener, UnixStream};
use anyhow::Result;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
use std::sync::{Arc, Mutex};

pub fn socket_path() -> PathBuf {
    std::env::temp_dir().join("deskpincer.sock")
}

pub fn already_running(path: &Path) -> bool {
    UnixStream::connect(path).is_ok()
}

/// What answers the provider's calls.
pub trait Tools: Send + Sync {
    /// A provider connected, which knows nothing yet.
    fn begin(&self) {}
    fn list(&self) -> Value;
    /// Runs a tool and returns an MCP tool result.
    fn call(&self, name: &str, args: Value) -> Value;
}

/// `provider_pid` is the process we started. Only its descendants may use the socket: this
/// app can click anywhere, and other programs must not borrow that power.
pub fn serve(path: &Path, desktop: Arc<dyn Tools>, provider_pid: Arc<AtomicU32>) -> Result<()> {
    let _ = std::fs::remove_file(path);
    let listener = UnixListener::bind(path)?;
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let root = provider_pid.load(SeqCst);
            if root == 0 || !peer_pid(&stream).is_some_and(|p| descends_from(p, root)) {
                eprintln!("deskpincer: refused a connection from an unknown process");
                continue;
            }
            let desktop = desktop.clone();
            std::thread::spawn(move || talk(stream, desktop));
        }
    });
    Ok(())
}

fn descends_from(mut pid: u32, root: u32) -> bool {
    for _ in 0..12 {
        if pid == root {
            return true;
        }
        match parent(pid) {
            Some(p) => pid = p,
            None => return false,
        }
    }
    false
}

fn talk(stream: UnixStream, desktop: Arc<dyn Tools>) {
    let Ok(out) = stream.try_clone() else { return };
    let out = Arc::new(Mutex::new(out));
    for line in BufReader::new(stream).lines() {
        let Ok(line) = line else { break };
        let Ok(message) = serde_json::from_str::<Value>(&line) else { continue };
        let (out, desktop) = (out.clone(), desktop.clone());
        // Tools can take minutes when the user is asked something; pings must still be answered.
        std::thread::spawn(move || {
            if let Some(reply) = answer(&message, &*desktop) {
                let _ = writeln!(out.lock().unwrap(), "{reply}");
            }
        });
    }
}

fn answer(message: &Value, desktop: &dyn Tools) -> Option<Value> {
    let id = message.get("id")?;
    let params = &message["params"];
    let result = match message["method"].as_str()? {
        "initialize" => {
            desktop.begin();
            json!({
                "protocolVersion": params["protocolVersion"].as_str().unwrap_or("2025-06-18"),
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "deskpincer", "version": env!("CARGO_PKG_VERSION")}
            })
        }
        "ping" => json!({}),
        "tools/list" => json!({"tools": desktop.list()}),
        "tools/call" => {
            let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
            desktop.call(params["name"].as_str().unwrap_or(""), args)
        }
        other => return Some(json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": format!("Unknown method {other}")}})),
    };
    Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

/// The `mcp-bridge` subcommand.
pub fn bridge(path: &str) -> Result<()> {
    let mut to_app = UnixStream::connect(path)?;
    let mut from_app = to_app.try_clone()?;
    std::thread::spawn(move || {
        let _ = std::io::copy(&mut std::io::stdin().lock(), &mut to_app);
        std::process::exit(0);
    });
    let mut reader = BufReader::new(&mut from_app);
    let mut stdout = std::io::stdout().lock();
    let mut line = Vec::new();
    while reader.read_until(b'\n', &mut line)? > 0 {
        stdout.write_all(&line)?;
        stdout.flush()?;
        line.clear();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ancestry() {
        let me = std::process::id();
        assert!(descends_from(me, me));
        assert!(descends_from(me, parent(me).unwrap()));
        let mut child = if cfg!(windows) {
            std::process::Command::new("ping").args(["-n", "5", "127.0.0.1"]).stdout(std::process::Stdio::null()).spawn()
        } else {
            std::process::Command::new("/bin/sleep").arg("5").spawn()
        }
        .unwrap();
        assert!(descends_from(child.id(), me));
        assert!(!descends_from(me, child.id()));
        child.kill().unwrap();
        child.wait().unwrap();
    }
}
