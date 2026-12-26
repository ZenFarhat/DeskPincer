//! Providers that speak the Agent Client Protocol: Gemini CLI, GitHub Copilot CLI and OpenCode.
//! The conversation is the same for all; how to hold each one to our tools is not.

use super::{foreign, text_of, Setup, Signal, Wire, TOOLS};
use crate::provider::Provider;
use crate::usage::Report;
use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::process::Command;

/// Gemini CLI goes on without a policy it cannot read, so change this only with a test against the real
/// program. The full names matter: rules with `mcpName` do not match when a tool is called.
const GEMINI_POLICY: &str = r#"# Written by DeskPincer, which gives Gemini CLI only its own three tools.
[[rule]]
toolName = "*"
decision = "deny"
priority = 10

[[rule]]
toolName = ["mcp_desk_look", "mcp_desk_act", "mcp_desk_point"]
decision = "allow"
priority = 900
"#;

const AUTH_REQUIRED: i64 = -32000;

pub fn prepare(provider: Provider, command: &mut Command, setup: Setup) -> Result<Acp> {
    // Told with the first message where there is no other way.
    let mut preface = None;
    match provider {
        Provider::Gemini => {
            let write = |name: &str, text: &str| {
                let path = setup.folder.join(name);
                std::fs::write(&path, text).with_context(|| format!("Could not write {}", path.display()))?;
                anyhow::Ok(path)
            };
            let policy = write("gemini-policy.toml", GEMINI_POLICY)?;
            let prompt = write("gemini-prompt.md", &setup.prompt)?;
            command
                .args(["--acp", "--skip-trust", "--extensions", "none", "--allowed-mcp-server-names", "desk"])
                // The first is ignored where an administrator has set a policy, the second is not.
                .arg("--admin-policy")
                .arg(&policy)
                .arg("--policy")
                .arg(&policy)
                .env("GEMINI_SYSTEM_MD", prompt);
        }
        Provider::Copilot => {
            command
                .args(["--acp", "--no-auto-update", "--disable-builtin-mcps", "--no-custom-instructions"])
                .args(["--available-tools=desk-look,desk-act,desk-point", "--allow-tool=desk"])
                .env("COPILOT_PLUGIN_DIR_ONLY", "true")
                .env_remove("COPILOT_ALLOW_ALL");
            preface = Some(setup.prompt.clone());
        }
        _ => {
            let only_ours = json!({"*": "deny", "desk_*": "allow"});
            let config = json!({
                "share": "disabled",
                "permission": only_ours,
                "default_agent": "deskpincer",
                "agent": {"deskpincer": {"mode": "primary", "prompt": setup.prompt, "permission": only_ours}},
                // Tools wait while the user is asked something.
                "experimental": {"mcp_timeout": 600_000},
            });
            command.args(["acp", "--pure"]).env("OPENCODE_CONFIG_CONTENT", config.to_string()).env_remove("OPENCODE_PERMISSION");
            for off in ["PROJECT_CONFIG", "AUTOUPDATE", "CLAUDE_CODE", "EXTERNAL_SKILLS", "LSP_DOWNLOAD"] {
                command.env(format!("OPENCODE_DISABLE_{off}"), "1");
            }
        }
    }
    Ok(Acp { provider, setup, preface, next: 0, asked: None, session: None, ready: false, working: false, queue: vec![], said: String::new(), message: Value::Null })
}

pub struct Acp {
    provider: Provider,
    setup: Setup,
    preface: Option<String>,
    next: u64,
    /// The request we wait for. There is only ever one.
    asked: Option<(u64, &'static str)>,
    session: Option<String>,
    ready: bool,
    working: bool,
    /// Written while it was starting or working.
    queue: Vec<String>,
    /// The reply so far; it arrives in pieces.
    said: String,
    message: Value,
}

impl Acp {
    fn send(&self, mut m: Value) -> Signal {
        m["jsonrpc"] = json!("2.0");
        Signal::Send(m)
    }

    fn ask(&mut self, method: &'static str, params: Value) -> Signal {
        self.next += 1;
        self.asked = Some((self.next, method));
        self.send(json!({"id": self.next, "method": method, "params": params}))
    }

    fn cancel(&self) -> Signal {
        self.send(json!({"method": "session/cancel", "params": {"sessionId": self.session}}))
    }

    /// Hands over everything that waited, as one message: a second one would have to wait for the first to end.
    fn next_turn(&mut self) -> Vec<Signal> {
        if !self.ready || self.working || self.queue.is_empty() {
            return vec![];
        }
        let mut text = std::mem::take(&mut self.queue).join("\n\n");
        if let Some(preface) = self.preface.take() {
            text = format!("<instructions>\n{preface}\n</instructions>\n\nThe user's first message:\n{text}");
        }
        self.working = true;
        let session = self.session.clone();
        vec![Signal::Active, self.ask("session/prompt", json!({"sessionId": session, "prompt": [{"type": "text", "text": text}]}))]
    }

    fn flush(&mut self) -> Option<Signal> {
        let said = std::mem::take(&mut self.said);
        (!said.trim().is_empty()).then(|| Signal::Say(said.trim().into()))
    }

    /// Each provider writes our tools' names in its own way.
    fn is_ours(&self, title: &str) -> bool {
        TOOLS.iter().any(|t| {
            title
                == match self.provider {
                    Provider::Gemini => format!("{t} (desk MCP Server)"),
                    Provider::Copilot => format!("desk-{t}"),
                    _ => format!("desk_{t}"),
                }
        })
    }

    fn opened(&mut self, result: &Value) -> Vec<Signal> {
        self.session = result["sessionId"].as_str().map(Into::into);
        // The newer way to offer models first, then the older one.
        let option = result["configOptions"].as_array().into_iter().flatten().find(|o| o["category"] == "model" || o["id"] == "model");
        let (list, id, title, current) = match option {
            Some(o) => (&o["options"], "value", "name", &o["currentValue"]),
            None => (&result["models"]["availableModels"], "modelId", "name", &result["models"]["currentModelId"]),
        };
        // Options can also come in groups.
        let flat = list.as_array().into_iter().flatten().flat_map(|o| o["options"].as_array().cloned().unwrap_or_else(|| vec![o.clone()]));
        let models: Vec<_> = flat.filter_map(|o| Some((o[id].as_str()?.to_string(), o[title].as_str().or(o[id].as_str())?.to_string()))).collect();
        let current = current.as_str().unwrap_or_default().to_string();
        let mut out = vec![Signal::Account(format!("Using {}", self.provider.name()))];
        match self.setup.model.clone().filter(|m| *m != current) {
            Some(wanted) if models.iter().any(|(id, _)| *id == wanted) => {
                out.push(Signal::Models(models, wanted.clone()));
                let session = self.session.clone();
                out.push(match option {
                    Some(o) => self.ask("session/set_config_option", json!({"sessionId": session, "configId": o["id"], "value": wanted})),
                    None => self.ask("session/set_model", json!({"sessionId": session, "modelId": wanted})),
                });
            }
            gone => {
                if let Some(gone) = gone {
                    out.push(Signal::Note(format!("{} no longer offers the model {gone}, so it uses its default. You can choose another in the menu.", self.provider.name())));
                }
                out.push(Signal::Models(models, current));
                self.ready = true;
                out.extend(self.next_turn());
            }
        }
        out
    }

    fn answered(&mut self, method: &str, m: &Value) -> Vec<Signal> {
        let result = &m["result"];
        let error = m.get("error").map(|e| {
            if e["code"] == json!(AUTH_REQUIRED) {
                return self.provider.sign_in();
            }
            // "Internal error" alone helps nobody.
            let detail = e["data"]["details"].as_str().or(e["data"]["message"].as_str()).or(e["data"].as_str());
            detail.or(e["message"].as_str()).unwrap_or("no details given").to_string()
        });
        match (method, error) {
            ("initialize", None) => {
                let name = result["agentInfo"]["name"].as_str().unwrap_or_default().to_lowercase();
                if !name.contains(self.provider.id()) {
                    return vec![Signal::Fatal(format!("The program “{}” on this computer is not {}, or a version that is too old.", self.provider.id(), self.provider.name()))];
                }
                let desk = json!({"name": "desk", "command": text_of(&self.setup.bridge), "args": ["mcp-bridge", text_of(&self.setup.socket)], "env": []});
                let folder = text_of(&self.setup.folder);
                vec![self.ask("session/new", json!({"cwd": folder, "mcpServers": [desk]}))]
            }
            ("session/new", None) => self.opened(result),
            ("session/prompt", error) => {
                self.working = false;
                let mut out: Vec<_> = self.flush().into_iter().collect();
                // Only cancelled to make room for these.
                let next = self.next_turn();
                if !next.is_empty() {
                    out.extend(next);
                    return out;
                }
                let name = self.provider.name();
                out.push(Signal::Done(error.or_else(|| match result["stopReason"].as_str() {
                    Some("refusal") => Some(format!("{name} declined to do this.")),
                    Some("max_tokens" | "max_turn_requests") => Some(format!("{name} reached its limit for one request. Say “go on” to continue.")),
                    _ => None,
                })));
                out
            }
            ("session/set_model" | "session/set_config_option", error) => {
                self.ready = true;
                // Working with another model than the menu shows would be wrong.
                if let Some(e) = error {
                    return vec![Signal::Fatal(format!("{} could not switch to this model: {e}", self.provider.name()))];
                }
                self.next_turn()
            }
            (_, Some(e)) => vec![Signal::Fatal(e)],
            _ => vec![],
        }
    }
}

impl Wire for Acp {
    fn open(&mut self) -> Vec<Signal> {
        let us = json!({"name": "deskpincer", "title": "DeskPincer", "version": env!("CARGO_PKG_VERSION")});
        // No files and no terminal from us.
        let nothing = json!({"fs": {"readTextFile": false, "writeTextFile": false}, "terminal": false});
        vec![self.ask("initialize", json!({"protocolVersion": 1, "clientCapabilities": nothing, "clientInfo": us}))]
    }

    fn prompt(&mut self, text: String) -> Vec<Signal> {
        self.queue.push(text);
        if self.working {
            // It cannot take a message in the middle of its work, so it starts again with this one. It remembers the rest.
            return vec![self.cancel()];
        }
        self.next_turn()
    }

    fn interrupt(&mut self, _: u64) -> Vec<Signal> {
        self.queue.clear();
        vec![if self.working { self.cancel() } else { Signal::Done(None) }]
    }

    fn receive(&mut self, m: &Value) -> Vec<Signal> {
        let params = &m["params"];
        let Some(method) = m["method"].as_str() else {
            return match self.asked {
                Some((id, method)) if m["id"] == json!(id) => {
                    self.asked = None;
                    self.answered(method, m)
                }
                _ => vec![],
            };
        };
        if let Some(id) = m.get("id") {
            if method != "session/request_permission" {
                return vec![self.send(json!({"id": id, "error": {"code": -32601, "message": "DeskPincer does not allow this."}}))];
            }
            let ours = params["toolCall"]["title"].as_str().is_some_and(|t| self.is_ours(t));
            let option = params["options"].as_array().into_iter().flatten().find(|o| o["kind"] == if ours { "allow_once" } else { "reject_once" });
            let outcome = match option {
                Some(o) => json!({"outcome": "selected", "optionId": o["optionId"]}),
                None => json!({"outcome": "cancelled"}),
            };
            return vec![self.send(json!({"id": id, "result": {"outcome": outcome}}))];
        }
        let update = &params["update"];
        match update["sessionUpdate"].as_str() {
            Some("agent_message_chunk") => {
                let earlier = if update["messageId"] != self.message { self.flush() } else { None };
                self.message = update["messageId"].clone();
                self.said += update["content"]["text"].as_str().unwrap_or_default();
                earlier.into_iter().collect()
            }
            // The only usage that the protocol settles: how full the context is.
            Some("usage_update") => update["used"].as_u64().map(|used| Signal::Usage(Report::Context(used, update["size"].as_u64()))).into_iter().collect(),
            Some("tool_call") => {
                let title = update["title"].as_str().unwrap_or("unknown");
                if !self.is_ours(title) {
                    return vec![foreign(self.provider, title)];
                }
                self.flush().into_iter().collect()
            }
            _ => vec![],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn acp(provider: Provider, model: Option<&str>) -> Acp {
        let folder = std::env::temp_dir();
        let setup = Setup { bridge: "/app".into(), socket: "/sock".into(), folder, prompt: "P".into(), model: model.map(Into::into), effort: "medium".into(), low: false };
        prepare(provider, &mut Command::new("x"), setup).unwrap()
    }

    fn reply(a: &mut Acp, result: Value) -> Vec<Signal> {
        let id = a.asked.expect("a request").0;
        a.receive(&json!({"id": id, "result": result}))
    }

    fn sent(s: &Signal) -> &Value {
        match s {
            Signal::Send(m) => m,
            other => panic!("{other:?}"),
        }
    }

    fn open(a: &mut Acp, name: &str, session: Value) -> Vec<Signal> {
        a.open();
        reply(a, json!({"agentInfo": {"name": name}}));
        reply(a, session)
    }

    #[test]
    fn a_message_during_work_starts_it_again_without_an_end_in_between() {
        let mut a = acp(Provider::Copilot, None);
        a.prompt("one".into());
        let out = open(&mut a, "Copilot", json!({"sessionId": "s"}));
        let first = sent(out.last().unwrap())["params"]["prompt"][0]["text"].as_str().unwrap().to_string();
        assert!(first.contains("<instructions>\nP\n") && first.ends_with("one"));
        assert_eq!(sent(&a.prompt("two".into())[0])["method"], "session/cancel");
        let out = reply(&mut a, json!({"stopReason": "cancelled"}));
        assert_eq!(sent(&out[1])["params"]["prompt"][0]["text"], "two");
        // A stop drops what waited and then ends for good.
        a.prompt("three".into());
        a.interrupt(1);
        assert_eq!(reply(&mut a, json!({"stopReason": "cancelled"})), [Signal::Done(None)]);
        assert_eq!(a.interrupt(2), [Signal::Done(None)]);
    }

    #[test]
    fn the_chosen_model_is_set_before_the_first_message() {
        let mut a = acp(Provider::OpenCode, Some("b"));
        a.prompt("one".into());
        let options = json!([{"id": "model", "category": "model", "currentValue": "a", "options": [{"value": "a", "name": "A"}, {"value": "b", "name": "B"}]}]);
        let out = open(&mut a, "OpenCode", json!({"sessionId": "s", "configOptions": options}));
        assert_eq!(out[1], Signal::Models(vec![("a".into(), "A".into()), ("b".into(), "B".into())], "b".into()));
        assert_eq!(sent(&out[2])["params"], json!({"sessionId": "s", "configId": "model", "value": "b"}));
        assert_eq!(sent(&reply(&mut a, json!({}))[1])["method"], "session/prompt");
    }

    #[test]
    fn pieces_become_one_reply_and_other_tools_end_it() {
        let mut a = acp(Provider::Gemini, None);
        let mut update = |u: Value| a.receive(&json!({"method": "session/update", "params": {"update": u}}));
        for text in ["Hel", "lo "] {
            assert!(update(json!({"sessionUpdate": "agent_message_chunk", "content": {"text": text}})).is_empty());
        }
        assert_eq!(update(json!({"sessionUpdate": "tool_call", "title": "look (desk MCP Server)"})), [Signal::Say("Hello".into())]);
        for title in ["run_shell_command", "look", "look (evil MCP Server)"] {
            assert!(matches!(update(json!({"sessionUpdate": "tool_call", "title": title}))[..], [Signal::Fatal(_)]));
        }
        assert_eq!(a.receive(&json!({"method": "session/update", "params": {"update": {"sessionUpdate": "usage_update", "used": 5, "size": 10}}})), [Signal::Usage(Report::Context(5, Some(10)))]);
        let options = json!([{"optionId": "y", "kind": "allow_once"}, {"optionId": "n", "kind": "reject_once"}]);
        for (title, answer) in [("act (desk MCP Server)", "y"), ("rm -rf", "n")] {
            let out = a.receive(&json!({"id": 5, "method": "session/request_permission", "params": {"toolCall": {"title": title}, "options": options}}));
            assert_eq!(sent(&out[0])["result"]["outcome"]["optionId"], answer);
        }
    }

    #[test]
    fn a_namesake_or_a_missing_sign_in_is_explained() {
        let mut a = acp(Provider::Gemini, None);
        a.open();
        assert!(matches!(&reply(&mut a, json!({"agentInfo": {"name": "other"}}))[..], [Signal::Fatal(_)]));
        a.open();
        reply(&mut a, json!({"agentInfo": {"name": "gemini-cli"}}));
        let id = a.asked.unwrap().0;
        let out = a.receive(&json!({"id": id, "error": {"code": AUTH_REQUIRED, "message": "Authentication required"}}));
        assert_eq!(out, [Signal::Fatal(Provider::Gemini.sign_in())]);
    }
}
