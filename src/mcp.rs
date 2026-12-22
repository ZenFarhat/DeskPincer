//! Serves the desktop tools to Claude Code over MCP.
//!
//! Claude Code starts `deskcaptain mcp-bridge <socket>`, which only copies bytes to the running
//! app. The app does the work itself, because it is the one with the macOS permissions.

use crate::desktop::{tool_list, Desktop};
use anyhow::Result;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
use std::sync::{Arc, Mutex};

pub fn socket_path() -> PathBuf {
    std::env::temp_dir().join("deskcaptain.sock")
}

pub fn already_running(path: &Path) -> bool {
    UnixStream::connect(path).is_ok()
}

/// `claude_pid` is the process we started. Only its descendants may use the socket: this
/// app can click anywhere, and other programs must not borrow that power.
pub fn serve(path: &Path, desktop: Arc<Desktop>, claude_pid: Arc<AtomicU32>) -> Result<()> {
    let _ = std::fs::remove_file(path);
    let listener = UnixListener::bind(path)?;
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let root = claude_pid.load(SeqCst);
            if root == 0 || !peer_pid(&stream).is_some_and(|p| descends_from(p, root as i32)) {
                eprintln!("deskcaptain: refused a connection from an unknown process");
                continue;
            }
            let desktop = desktop.clone();
            std::thread::spawn(move || talk(stream, desktop));
        }
    });
    Ok(())
}

fn peer_pid(stream: &UnixStream) -> Option<i32> {
    let mut pid: libc::pid_t = 0;
    let mut len = std::mem::size_of_val(&pid) as libc::socklen_t;
    let ok = unsafe { libc::getsockopt(stream.as_raw_fd(), libc::SOL_LOCAL, libc::LOCAL_PEERPID, &mut pid as *mut _ as *mut _, &mut len) };
    (ok == 0 && pid > 0).then_some(pid)
}

fn parent(pid: i32) -> Option<i32> {
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of_val(&info) as i32;
    let got = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, &mut info as *mut _ as *mut _, size) };
    (got == size).then_some(info.pbi_ppid as i32)
}

fn descends_from(mut pid: i32, root: i32) -> bool {
    for _ in 0..12 {
        if pid == root {
            return true;
        }
        match parent(pid) {
            Some(p) if p > 1 => pid = p,
            _ => return false,
        }
    }
    false
}

fn talk(stream: UnixStream, desktop: Arc<Desktop>) {
    let Ok(out) = stream.try_clone() else { return };
    let out = Arc::new(Mutex::new(out));
    for line in BufReader::new(stream).lines() {
        let Ok(line) = line else { break };
        let Ok(message) = serde_json::from_str::<Value>(&line) else { continue };
        let (out, desktop) = (out.clone(), desktop.clone());
        // Tools can take minutes when the user is asked something; pings must still be answered.
        std::thread::spawn(move || {
            if let Some(reply) = answer(&message, &desktop) {
                let _ = writeln!(out.lock().unwrap(), "{reply}");
            }
        });
    }
}

fn answer(message: &Value, desktop: &Desktop) -> Option<Value> {
    let id = message.get("id")?;
    let params = &message["params"];
    let result = match message["method"].as_str()? {
        "initialize" => json!({
            "protocolVersion": params["protocolVersion"].as_str().unwrap_or("2025-06-18"),
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "deskcaptain", "version": env!("CARGO_PKG_VERSION")}
        }),
        "ping" => json!({}),
        "tools/list" => json!({"tools": tool_list()}),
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
        let me = std::process::id() as i32;
        assert!(descends_from(me, me));
        assert!(descends_from(me, parent(me).unwrap()));
        let mut child = std::process::Command::new("/bin/sleep").arg("5").spawn().unwrap();
        assert!(descends_from(child.id() as i32, me));
        assert!(!descends_from(me, child.id() as i32));
        child.kill().unwrap();
        child.wait().unwrap();
    }
}
