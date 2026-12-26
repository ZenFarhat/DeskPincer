//! OpenAI's Codex, through its app server: JSON-RPC with threads and turns.

use super::{foreign, longest, text_of, Setup, Signal, Wire, TOOLS};
use crate::provider::Provider;
use crate::usage::{Limit, Report, Tokens};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::process::Command;

/// Codex ignores a feature it does not know, so this can name ones that only some versions have.
const OFF: [&str; 21] = [
    "shell_tool", "unified_exec", "shell_snapshot", "view_image", "image_generation", "plugins", "remote_plugin", "apps", "hooks", "computer_use", "browser_use",
    "browser_use_external", "in_app_browser", "multi_agent", "goals", "memories", "skill_search", "tool_suggest", "sleep_tool", "workspace_dependencies",
    "skill_mcp_dependency_install",
];
const CONFIG: [&str; 6] = [
    "web_search=\"disabled\"",
    "agents.enabled=false",
    "project_doc_max_bytes=0",
    "skills.include_instructions=false",
    // The user's own program to run after each turn.
    "notify=[]",
    // Offers our tools directly instead of only from inside scripts.
    "features.code_mode.direct_only_tool_namespaces=[\"mcp__desk\"]",
];

pub struct Codex {
    setup: Setup,
    next: u64,
    /// What our open requests asked for.
    asked: HashMap<u64, &'static str>,
    models: Vec<Value>,
    thread: Option<String>,
    turn: Option<String>,
    /// Written before the thread was there.
    early: Vec<String>,
    /// Turn requests without an answer yet.
    starting: usize,
    /// Interrupt as soon as we know what the turn is called.
    stop: bool,
    /// The plan's limits as last reported.
    windows: [Value; 2],
}

pub fn prepare(command: &mut Command, setup: Setup) -> Codex {
    for (key, _) in std::env::vars_os() {
        let k = key.to_string_lossy();
        // As with Claude: use the subscription, not a leftover API key.
        if k.starts_with("OPENAI_") || k == "CODEX_API_KEY" {
            command.env_remove(&key);
        }
    }
    command.arg("app-server");
    for feature in OFF {
        command.args(["-c", &format!("features.{feature}=false")]);
    }
    for line in CONFIG {
        command.args(["-c", line]);
    }
    Codex { setup, next: 0, asked: HashMap::new(), models: vec![], thread: None, turn: None, early: vec![], starting: 0, stop: false, windows: [Value::Null, Value::Null] }
}

impl Codex {
    fn ask(&mut self, method: &'static str, params: Value) -> Signal {
        self.next += 1;
        self.asked.insert(self.next, method);
        Signal::Send(json!({"id": self.next, "method": method, "params": params}))
    }

    fn begin(&mut self, text: String) -> Signal {
        let mut params = json!({"threadId": self.thread, "input": [{"type": "text", "text": text}]});
        let model = self.models.iter().find(|m| m["model"].as_str() == self.setup.model.as_deref());
        if model.is_some_and(|m| m["supportedReasoningEfforts"].as_array().into_iter().flatten().any(|e| e["reasoningEffort"] == json!(self.setup.effort))) {
            params["effort"] = json!(self.setup.effort);
        }
        self.starting += 1;
        // While a turn runs, Codex adds this to it.
        self.ask("turn/start", params)
    }

    fn failure(&self, error: &Value) -> String {
        // The user's own limit has a kind and a message of its own. This is the model being refused,
        // which can happen with one model while the others work.
        if error["codexErrorInfo"]["responseTooManyFailedAttempts"]["httpStatusCode"] == json!(429) {
            let model = self.setup.model.as_deref().unwrap_or("this model");
            return format!("OpenAI is turning away requests for {model} right now (error 429). Choose another under Model in the menu, or try again later.");
        }
        plain(error["message"].as_str().unwrap_or("Codex could not finish this."))
    }

    fn offer(&self) -> Signal {
        let title = |m: &Value| Some((m["model"].as_str()?.to_string(), m["displayName"].as_str()?.to_string()));
        Signal::Models(self.models.iter().filter_map(title).collect(), self.setup.model.clone().unwrap_or_default())
    }

    fn open_thread(&mut self, config: &Value) -> Signal {
        let mut ours = json!({"mcp_servers.desk": {
            "command": text_of(&self.setup.bridge),
            "args": ["mcp-bridge", text_of(&self.setup.socket)],
            "default_tools_approval_mode": "approve",
            "required": true,
            // Tools wait while the user is asked something.
            "tool_timeout_sec": 600,
        }});
        // The user's own servers could run programs, so they stay out.
        for name in config["mcp_servers"].as_object().into_iter().flat_map(|s| s.keys()).filter(|n| *n != "desk") {
            ours[format!("mcp_servers.{name}.enabled")] = json!(false);
        }
        ours["model_auto_compact_token_limit"] = json!(longest(self.setup.low));
        let mut params = json!({
            "cwd": text_of(&self.setup.folder),
            "ephemeral": true,
            "approvalPolicy": "never",
            "sandbox": "read-only",
            // No place to run or change anything.
            "environments": [],
            "baseInstructions": self.setup.prompt,
            "config": ours,
        });
        if let Some(model) = &self.setup.model {
            params["model"] = json!(model);
        }
        self.ask("thread/start", params)
    }

    fn answered(&mut self, method: &str, m: &Value) -> Vec<Signal> {
        let result = &m["result"];
        let error = m["error"]["message"].as_str().map(plain);
        match (method, error) {
            ("initialize", None) => {
                vec![Signal::Send(json!({"method": "initialized"})), self.ask("account/read", json!({})), self.ask("account/rateLimits/read", json!({})), self.ask("model/list", json!({})), self.ask("config/read", json!({}))]
            }
            ("account/read", None) => {
                let account = &result["account"];
                if account.is_null() && result["requiresOpenaiAuth"] == json!(true) {
                    return vec![Signal::Fatal(Provider::Codex.sign_in())];
                }
                vec![Signal::Account(match account["planType"].as_str().filter(|p| *p != "unknown") {
                    Some(plan) => format!("Using your ChatGPT {plan} plan"),
                    None => "Using Codex".into(),
                })]
            }
            ("model/list", None) => {
                let sees = |m: &&Value| m["inputModalities"].as_array().is_none_or(|i| i.contains(&json!("image")));
                self.models = result["data"].as_array().into_iter().flatten().filter(sees).cloned().collect();
                // It may come from the network, after the thread is up.
                if self.thread.is_some() { vec![self.offer()] } else { vec![] }
            }
            // Without the model list we can still work. Without the config we would not know what to switch off.
            ("model/list" | "account/read" | "account/rateLimits/read", Some(_)) => vec![],
            ("account/rateLimits/read", None) => self.limits(&result["rateLimits"]),
            ("config/read", None) => vec![self.open_thread(&result["config"])],
            ("thread/start", None) => {
                self.thread = result["thread"]["id"].as_str().map(Into::into);
                self.setup.model = result["model"].as_str().map(Into::into);
                let mut out = vec![self.offer()];
                for text in std::mem::take(&mut self.early) {
                    out.push(self.begin(text));
                }
                out
            }
            ("turn/start", error) => {
                self.starting = self.starting.saturating_sub(1);
                match error {
                    Some(e) if self.turn.is_none() && self.starting == 0 => {
                        self.stop = false;
                        vec![Signal::Done(Some(e))]
                    }
                    Some(e) => vec![Signal::Note(e)],
                    None => vec![],
                }
            }
            // The turn ended by itself just before; its own message says so.
            ("turn/interrupt", _) => vec![],
            (_, Some(e)) => vec![Signal::Fatal(format!("Codex could not start: {e}"))],
            _ => vec![],
        }
    }

    /// Updates name only what changed, and can be about a limit of another product.
    fn limits(&mut self, now: &Value) -> Vec<Signal> {
        let id = now["limitId"].as_str().unwrap_or("codex");
        if id != "codex" {
            return vec![];
        }
        for (old, key) in self.windows.iter_mut().zip(["primary", "secondary"]) {
            if now[key].is_object() {
                *old = now[key].clone();
            }
        }
        let list: Vec<_> = self.windows.iter().filter_map(|w| {
            let name = match w["windowDurationMins"].as_u64() {
                Some(10_080) => "Weekly".into(),
                Some(m) if m % 1440 == 0 => format!("{}-day", m / 1440),
                Some(m) if m % 60 == 0 => format!("{}-hour", m / 60),
                Some(m) => format!("{m}-minute"),
                None => "Limit".into(),
            };
            Some(Limit { name, percent: w["usedPercent"].as_f64()?, resets: w["resetsAt"].as_i64() })
        }).collect();
        if list.is_empty() { vec![] } else { vec![Signal::Usage(Report::Limits(list))] }
    }

    fn stop_now(&mut self) -> Vec<Signal> {
        match self.turn.clone() {
            Some(turn) => {
                self.stop = false;
                let thread = self.thread.clone();
                vec![self.ask("turn/interrupt", json!({"threadId": thread, "turnId": turn}))]
            }
            None => vec![],
        }
    }
}

/// Errors from the model's server arrive as JSON inside the text.
fn plain(message: &str) -> String {
    let inner: Option<Value> = serde_json::from_str(message).ok();
    inner.and_then(|v| v["error"]["message"].as_str().or(v["detail"].as_str()).map(Into::into)).unwrap_or_else(|| message.into())
}

impl Wire for Codex {
    fn open(&mut self) -> Vec<Signal> {
        let us = json!({"name": "deskpincer", "title": "DeskPincer", "version": env!("CARGO_PKG_VERSION")});
        // `environments` is not in the stable part of the protocol yet.
        vec![self.ask("initialize", json!({"clientInfo": us, "capabilities": {"experimentalApi": true}}))]
    }

    fn prompt(&mut self, text: String) -> Vec<Signal> {
        if self.thread.is_none() {
            self.early.push(text);
            return vec![];
        }
        vec![self.begin(text)]
    }

    fn interrupt(&mut self, _: u64) -> Vec<Signal> {
        self.early.clear();
        if self.turn.is_none() && self.starting == 0 {
            return vec![Signal::Done(None)];
        }
        self.stop = true;
        self.stop_now()
    }

    fn receive(&mut self, m: &Value) -> Vec<Signal> {
        let params = &m["params"];
        let Some(method) = m["method"].as_str() else {
            let method = m["id"].as_u64().and_then(|id| self.asked.remove(&id));
            return method.map(|method| self.answered(method, m)).unwrap_or_default();
        };
        if let Some(id) = m.get("id") {
            // Permission to do something else, or a question we have no place for.
            return vec![Signal::Send(json!({"id": id, "error": {"code": -32601, "message": "DeskPincer does not allow this."}}))];
        }
        match method {
            "turn/started" => {
                self.turn = params["turn"]["id"].as_str().map(Into::into);
                let mut out = vec![Signal::Active];
                if self.stop {
                    out.extend(self.stop_now());
                }
                out
            }
            "item/started" | "item/completed" => {
                let item = &params["item"];
                match item["type"].as_str().unwrap_or_default() {
                    "agentMessage" if method == "item/completed" => {
                        item["text"].as_str().map(str::trim).filter(|t| !t.is_empty()).map(|t| Signal::Say(t.into())).into_iter().collect()
                    }
                    "mcpToolCall" if item["server"] == "desk" && item["tool"].as_str().is_some_and(|t| TOOLS.contains(&t)) => vec![],
                    "mcpToolCall" => vec![foreign(Provider::Codex, item["tool"].as_str().unwrap_or("unknown"))],
                    kind @ ("commandExecution" | "fileChange" | "dynamicToolCall" | "collabAgentToolCall" | "webSearch" | "imageView" | "imageGeneration") => {
                        vec![foreign(Provider::Codex, kind)]
                    }
                    _ => vec![],
                }
            }
            "account/rateLimits/updated" => self.limits(&params["rateLimits"]),
            "thread/tokenUsage/updated" if self.thread.is_none() || params["threadId"].as_str() == self.thread.as_deref() => {
                let usage = &params["tokenUsage"];
                let n = |of: &Value, key: &str| of[key].as_u64().unwrap_or(0);
                let mut out = vec![];
                if let Some(input) = usage["total"]["inputTokens"].as_u64() {
                    // Its input includes what came from the cache.
                    let cached = n(&usage["total"], "cachedInputTokens");
                    out.push(Signal::Usage(Report::Total(Tokens { fresh: input.saturating_sub(cached), cached, output: n(&usage["total"], "outputTokens") })));
                }
                if let Some(held) = usage["last"]["totalTokens"].as_u64() {
                    out.push(Signal::Usage(Report::Context(held, usage["modelContextWindow"].as_u64())));
                }
                out
            }
            "turn/completed" => {
                self.turn = None;
                self.stop = false;
                let turn = &params["turn"];
                let failed = turn["status"] == "failed";
                vec![Signal::Done(failed.then(|| self.failure(&turn["error"])))]
            }
            _ => vec![],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn codex() -> Codex {
        let setup = Setup { bridge: "/app".into(), socket: "/sock".into(), folder: "/dir".into(), prompt: "P".into(), model: None, effort: "medium".into(), low: false };
        prepare(&mut Command::new("codex"), setup)
    }

    /// Answers the request for `method` among the signals.
    fn answer(c: &mut Codex, signals: &[Signal], method: &str, result: Value) -> Vec<Signal> {
        let id = signals.iter().find_map(|s| match s {
            Signal::Send(m) if m["method"] == method => Some(m["id"].clone()),
            _ => None,
        });
        c.receive(&json!({"id": id.unwrap_or_else(|| panic!("no {method}")), "result": result}))
    }

    fn started(c: &mut Codex) -> Vec<Signal> {
        let first = c.open();
        let next = answer(c, &first, "initialize", json!({}));
        answer(c, &next, "model/list", json!({"data": [{"model": "m1", "displayName": "M1", "supportedReasoningEfforts": [{"reasoningEffort": "medium"}]},
            {"model": "blind", "displayName": "Blind", "inputModalities": ["text"]}]}));
        let thread = answer(c, &next, "config/read", json!({"config": {"mcp_servers": {"node_repl": {}}}}));
        let Signal::Send(sent) = &thread[0] else { panic!() };
        assert_eq!(sent["params"]["config"]["mcp_servers.node_repl.enabled"], json!(false));
        assert_eq!(sent["params"]["environments"], json!([]));
        answer(c, &thread, "thread/start", json!({"thread": {"id": "t"}, "model": "m1"}))
    }

    #[test]
    fn early_messages_wait_for_the_thread() {
        let mut c = codex();
        assert!(c.prompt("one".into()).is_empty());
        let out = started(&mut c);
        assert_eq!(out[0], Signal::Models(vec![("m1".into(), "M1".into())], "m1".into()));
        let Signal::Send(turn) = &out[1] else { panic!() };
        assert_eq!((&turn["method"], &turn["params"]["effort"]), (&json!("turn/start"), &json!("medium")));
    }

    #[test]
    fn a_stop_reaches_a_turn_that_has_no_name_yet() {
        let mut c = codex();
        started(&mut c);
        assert_eq!(c.interrupt(1), [Signal::Done(None)], "nothing to stop");
        c.prompt("one".into());
        assert!(c.interrupt(2).is_empty());
        let out = c.receive(&json!({"method": "turn/started", "params": {"turn": {"id": "u"}}}));
        assert!(matches!(&out[1], Signal::Send(m) if m["method"] == "turn/interrupt" && m["params"]["turnId"] == "u"));
        let done = c.receive(&json!({"method": "turn/completed", "params": {"turn": {"id": "u", "status": "interrupted"}}}));
        assert_eq!(done, [Signal::Done(None)]);
    }

    #[test]
    fn other_tools_end_it() {
        let mut c = codex();
        let mut item = |item: Value| c.receive(&json!({"method": "item/started", "params": {"item": item}}));
        assert!(item(json!({"type": "mcpToolCall", "server": "desk", "tool": "act"})).is_empty());
        for other in [json!({"type": "commandExecution"}), json!({"type": "mcpToolCall", "server": "node_repl", "tool": "js"}), json!({"type": "mcpToolCall", "server": "x", "tool": "look"})] {
            assert!(matches!(item(other)[..], [Signal::Fatal(_)]));
        }
        let asked = c.receive(&json!({"id": 9, "method": "item/commandExecution/requestApproval", "params": {}}));
        assert!(matches!(&asked[..], [Signal::Send(m)] if m["error"].is_object()));
    }

    #[test]
    fn usage_is_read_and_sparse_updates_keep_the_rest() {
        let mut c = codex();
        started(&mut c);
        let window = |mins: u64, used: u64| json!({"usedPercent": used, "windowDurationMins": mins, "resetsAt": 99});
        let limit = |name: &str, percent| Limit { name: name.into(), percent, resets: Some(99) };
        assert_eq!(c.limits(&json!({"primary": window(300, 20), "secondary": window(10_080, 5)})), [Signal::Usage(Report::Limits(vec![limit("5-hour", 20.0), limit("Weekly", 5.0)]))]);
        let update = |limits: Value| json!({"method": "account/rateLimits/updated", "params": {"rateLimits": limits}});
        assert_eq!(c.receive(&update(json!({"limitId": "codex", "primary": window(300, 21), "secondary": null}))), [Signal::Usage(Report::Limits(vec![limit("5-hour", 21.0), limit("Weekly", 5.0)]))]);
        assert!(c.receive(&update(json!({"limitId": "other", "primary": window(300, 90)}))).is_empty());
        let usage = json!({"total": {"inputTokens": 1000, "cachedInputTokens": 700, "outputTokens": 50, "totalTokens": 1050}, "last": {"totalTokens": 400}, "modelContextWindow": 2000});
        let out = c.receive(&json!({"method": "thread/tokenUsage/updated", "params": {"threadId": "t", "turnId": "u", "tokenUsage": usage}}));
        assert_eq!(out, [Signal::Usage(Report::Total(Tokens { fresh: 300, cached: 700, output: 50 })), Signal::Usage(Report::Context(400, Some(2000)))]);
    }

    #[test]
    fn a_refused_model_is_named() {
        let mut c = codex();
        started(&mut c);
        let mut fail = |error: Value| match &c.receive(&json!({"method": "turn/completed", "params": {"turn": {"status": "failed", "error": error}}}))[..] {
            [Signal::Done(Some(why))] => why.clone(),
            other => panic!("{other:?}"),
        };
        let refused = fail(json!({"message": "exceeded retry limit, last status: 429 Too Many Requests", "codexErrorInfo": {"responseTooManyFailedAttempts": {"httpStatusCode": 429}}}));
        assert!(refused.contains("m1") && refused.contains("another"));
        assert_eq!(fail(json!({"message": "You've hit your usage limit.", "codexErrorInfo": "usageLimitExceeded"})), "You've hit your usage limit.");
    }
}
