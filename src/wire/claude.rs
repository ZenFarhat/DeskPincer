//! Claude Code, in its streaming JSON mode.

use super::{foreign, text_of, Setup, Signal, Wire, TOOLS};
use crate::provider::Provider;
use serde_json::{json, Value};
use std::process::Command;

const MODELS: [(&str, &str); 3] = [("sonnet", "Sonnet (recommended)"), ("opus", "Opus (more careful, slower)"), ("haiku", "Haiku (fastest)")];

pub struct Claude {
    model: String,
}

pub fn prepare(command: &mut Command, setup: &Setup) -> Claude {
    for (key, _) in std::env::vars_os() {
        let k = key.to_string_lossy();
        // Leftover API settings would bill an API account instead of using the subscription.
        if k.starts_with("ANTHROPIC_") || k.starts_with("CLAUDE") {
            command.env_remove(&key);
        }
    }
    let model = setup.model.clone().unwrap_or_else(|| MODELS[0].0.into());
    let mcp = json!({"mcpServers": {"desk": {"command": text_of(&setup.bridge), "args": ["mcp-bridge", text_of(&setup.socket)]}}});
    command
        .args(["-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose"])
        // No shell, no file access, none of the user's plugins or hooks: only our three tools.
        .args(["--tools", "", "--strict-mcp-config", "--setting-sources", "", "--disable-slash-commands"])
        .args(["--allowedTools", "mcp__desk", "--permission-mode", "dontAsk", "--no-session-persistence"])
        .args(["--model", &model, "--effort", &setup.effort, "--system-prompt", &setup.prompt])
        .arg("--mcp-config")
        .arg(mcp.to_string())
        // Load our tools up front; searching for them would cost an extra round trip.
        .env("ENABLE_TOOL_SEARCH", "false")
        // Tools wait while the user is asked something.
        .env("MCP_TOOL_TIMEOUT", "600000");
    Claude { model }
}

impl Wire for Claude {
    fn open(&mut self) -> Vec<Signal> {
        let models = MODELS.map(|(id, title)| (id.to_string(), title.to_string())).to_vec();
        vec![Signal::Models(models, self.model.clone())]
    }

    fn prompt(&mut self, text: String) -> Vec<Signal> {
        vec![Signal::Send(json!({"type": "user", "message": {"role": "user", "content": text}}))]
    }

    fn interrupt(&mut self, run: u64) -> Vec<Signal> {
        vec![Signal::Send(json!({"type": "control_request", "request_id": format!("stop-{run}"), "request": {"subtype": "interrupt"}}))]
    }

    fn receive(&mut self, m: &Value) -> Vec<Signal> {
        match m["type"].as_str() {
            Some("assistant") => {
                let mut out = vec![Signal::Active];
                for block in m["message"]["content"].as_array().into_iter().flatten() {
                    if let Some(tool) = block["name"].as_str().filter(|_| block["type"] == "tool_use") {
                        if !tool.strip_prefix("mcp__desk__").is_some_and(|t| TOOLS.contains(&t)) {
                            return vec![foreign(Provider::Claude, tool)];
                        }
                    }
                    if let Some(t) = block["text"].as_str().filter(|t| !t.trim().is_empty()) {
                        out.push(Signal::Say(t.trim().into()));
                    }
                }
                out
            }
            Some("result") if m["is_error"] == json!(true) => {
                vec![Signal::Done(Some(m["result"].as_str().or(m["errors"][0].as_str()).unwrap_or("Claude could not finish this.").into()))]
            }
            Some("result") => vec![Signal::Done(None)],
            _ => vec![],
        }
    }
}
