//! Claude Code, in its streaming JSON mode.

use super::{foreign, longest, text_of, Setup, Signal, Wire, TOOLS};
use crate::provider::Provider;
use crate::usage::{parse_time, Limit, Report, Tokens};
use serde_json::{json, Value};
use std::process::Command;

const MODELS: [(&str, &str); 3] = [("sonnet", "Sonnet (recommended)"), ("opus", "Opus (more careful, slower)"), ("haiku", "Haiku (fastest)")];

pub struct Claude {
    model: String,
    /// Asks for the plan's limits.
    asked: u64,
    /// The turns that are over.
    finished: Tokens,
    /// The answers of this turn by ID. One arrives in several messages, each with its usage so far.
    answers: Vec<(String, Tokens)>,
}

/// What Claude Code sets aside for summing up, which it takes off the window.
const RESERVE: u64 = 33_000;

fn tokens(usage: &Value) -> Option<Tokens> {
    let n = |key: &str| usage[key].as_u64().unwrap_or(0);
    usage["input_tokens"].as_u64().map(|input| Tokens {
        fresh: input + n("cache_creation_input_tokens"),
        cached: n("cache_read_input_tokens"),
        output: n("output_tokens"),
    })
}

/// The windows that both kinds of message know, and what we call them.
const LIMITS: [(&str, &str); 4] = [("five_hour", "5-hour"), ("seven_day", "Weekly"), ("seven_day_opus", "Weekly Opus"), ("seven_day_sonnet", "Weekly Sonnet")];

impl Claude {
    fn ask_limits(&mut self) -> Signal {
        self.asked += 1;
        // Costs no tokens. Versions that do not know it answer with an error, which is ignored.
        Signal::Send(json!({"type": "control_request", "request_id": format!("usage-{}", self.asked), "request": {"subtype": "get_usage"}}))
    }

    fn total(&self) -> Signal {
        Signal::Usage(Report::Total(self.answers.iter().fold(self.finished, |sum, (_, t)| sum.plus(*t))))
    }

    /// The usage in an answer. It counts what was read exactly, and what was written only so far.
    fn count(&mut self, message: &Value) -> Vec<Signal> {
        let (Some(id), Some(t)) = (message["id"].as_str(), tokens(&message["usage"])) else { return vec![] };
        match self.answers.iter_mut().find(|(known, _)| known == id) {
            Some((_, old)) => *old = t,
            None => self.answers.push((id.into(), t)),
        }
        vec![self.total(), Signal::Usage(Report::Context(t.fresh + t.cached + t.output, None))]
    }

    fn end_turn(&mut self, m: &Value) -> Vec<Signal> {
        let counted = self.answers.drain(..).fold(Tokens::default(), |sum, (_, t)| sum.plus(t));
        // The final count, unless the turn broke off without one.
        let turn = tokens(&m["usage"]).filter(|t| *t != Tokens::default()).unwrap_or(counted);
        self.finished = self.finished.plus(turn);
        let mut out = vec![self.total()];
        let window = m["modelUsage"].as_object().and_then(|models| models.values().filter_map(|v| v["contextWindow"].as_u64()).max());
        if let (Some(window), Some(last)) = (window, m["usage"]["iterations"].as_array().and_then(|i| i.last()).and_then(tokens)) {
            out.push(Signal::Usage(Report::Context(last.fresh + last.cached + last.output, Some(window))));
        }
        out.push(self.ask_limits());
        out
    }
}

fn limits(all: &Value, percent: impl Fn(&Value) -> Option<f64>, resets: impl Fn(&Value) -> Option<i64>) -> Vec<Signal> {
    let list: Vec<_> = LIMITS.iter().filter_map(|(key, name)| Some(Limit { name: (*name).into(), percent: percent(&all[key])?, resets: resets(&all[key]) })).collect();
    if list.is_empty() { vec![] } else { vec![Signal::Usage(Report::Limits(list))] }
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
        .env("MCP_TOOL_TIMEOUT", "600000")
        .env("CLAUDE_CODE_AUTO_COMPACT_WINDOW", (longest(setup.low) + RESERVE).to_string());
    Claude { model, asked: 0, finished: Tokens::default(), answers: vec![] }
}

impl Wire for Claude {
    fn open(&mut self) -> Vec<Signal> {
        let models = MODELS.map(|(id, title)| (id.to_string(), title.to_string())).to_vec();
        vec![Signal::Models(models, self.model.clone()), self.ask_limits()]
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
                out.extend(self.count(&m["message"]));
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
            Some("result") => {
                let mut out = self.end_turn(m);
                let failed = m["is_error"] == json!(true);
                out.push(Signal::Done(failed.then(|| m["result"].as_str().or(m["errors"][0].as_str()).unwrap_or("Claude could not finish this.").into())));
                out
            }
            Some("rate_limit_event") => limits(&m["rate_limit_info"]["unifiedWindows"], |l| l["utilization"].as_f64().map(|u| u * 100.0), |l| l["resetsAt"].as_i64()),
            Some("control_response") => limits(
                &m["response"]["response"]["rate_limits"],
                |l| l["utilization_precise"].as_f64().or(l["utilization"].as_f64()),
                |l| l["resets_at"].as_str().and_then(parse_time),
            ),
            _ => vec![],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claude() -> Claude {
        let setup = Setup { bridge: "/app".into(), socket: "/sock".into(), folder: "/dir".into(), prompt: "P".into(), model: None, effort: "medium".into(), low: false };
        prepare(&mut Command::new("claude"), &setup)
    }

    fn totals(signals: &[Signal]) -> Vec<Tokens> {
        signals.iter().filter_map(|s| if let Signal::Usage(Report::Total(t)) = s { Some(*t) } else { None }).collect()
    }

    /// Shortened from what Claude Code 2.1.358 sent.
    #[test]
    fn an_answer_in_several_messages_counts_once_and_the_result_settles_it() {
        let mut c = claude();
        let part = |id: &str, read: u64, out: u64| {
            json!({"type": "assistant", "message": {"id": id, "content": [], "usage": {"input_tokens": 2, "cache_creation_input_tokens": 45, "cache_read_input_tokens": read, "output_tokens": out}}})
        };
        c.receive(&part("a", 0, 1));
        assert_eq!(totals(&c.receive(&part("a", 0, 6))), [Tokens { fresh: 47, cached: 0, output: 6 }]);
        assert_eq!(totals(&c.receive(&part("b", 47, 3))), [Tokens { fresh: 94, cached: 47, output: 9 }]);
        let last = json!({"input_tokens": 2, "output_tokens": 12, "cache_read_input_tokens": 47, "cache_creation_input_tokens": 45});
        let result = json!({"type": "result", "is_error": false, "usage": {"input_tokens": 4, "cache_creation_input_tokens": 90, "cache_read_input_tokens": 47, "output_tokens": 30, "iterations": [last]},
            "modelUsage": {"claude-x": {"contextWindow": 1000}}});
        let out = c.receive(&result);
        assert_eq!(totals(&out), [Tokens { fresh: 94, cached: 47, output: 30 }]);
        assert!(out.contains(&Signal::Usage(Report::Context(106, Some(1000)))) && out.last() == Some(&Signal::Done(None)));
        // The next turn adds to it. One that broke off without a count keeps what is known.
        c.receive(&part("c", 100, 5));
        let out = c.receive(&json!({"type": "result", "is_error": true, "errors": ["Broke"]}));
        assert_eq!(totals(&out), [Tokens { fresh: 141, cached: 147, output: 35 }]);
        assert_eq!(out.last(), Some(&Signal::Done(Some("Broke".into()))));
    }

    #[test]
    fn the_plans_limits_come_from_both_kinds_of_message() {
        let mut c = claude();
        let limit = |name: &str, percent, resets| Limit { name: name.into(), percent, resets: Some(resets) };
        let answer = json!({"type": "control_response", "response": {"subtype": "success", "response": {"rate_limits": {
            "five_hour": {"utilization": 8, "utilization_precise": 7.5, "resets_at": "2026-12-26T15:30:00+00:00"}, "seven_day": {"utilization": 13, "resets_at": "2026-12-28T19:00:00+00:00"}, "seven_day_opus": null}}}});
        assert_eq!(c.receive(&answer), [Signal::Usage(Report::Limits(vec![limit("5-hour", 7.5, 1_798_299_000), limit("Weekly", 13.0, 1_798_484_400)]))]);
        let event = json!({"type": "rate_limit_event", "rate_limit_info": {"unifiedWindows": {"five_hour": {"utilization": 0.25, "resetsAt": 1_798_299_000}}}});
        assert_eq!(c.receive(&event), [Signal::Usage(Report::Limits(vec![limit("5-hour", 25.0, 1_798_299_000)]))]);
        for other in [json!({"type": "control_response", "response": {"subtype": "error", "error": "Unsupported"}}), json!({"type": "rate_limit_event", "rate_limit_info": {"status": "allowed"}})] {
            assert!(c.receive(&other).is_empty());
        }
    }
}
