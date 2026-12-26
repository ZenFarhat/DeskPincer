//! What the provider says about usage, and how the panel words it.
//!
//! Every number here was reported by the provider. What it does not report is left out or named as
//! missing, never worked out from something else.

use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Tokens {
    /// Input the model read for the first time.
    pub fresh: u64,
    /// Input it read again from the provider's cache, once for every step.
    pub cached: u64,
    /// What it wrote, thinking included.
    pub output: u64,
}

impl Tokens {
    /// Without what came from the cache, which would count the same text over and over.
    pub fn new(&self) -> u64 {
        self.fresh + self.output
    }

    pub fn plus(self, o: Tokens) -> Tokens {
        Tokens { fresh: self.fresh + o.fresh, cached: self.cached + o.cached, output: self.output + o.output }
    }

    fn since(self, o: Tokens) -> Tokens {
        Tokens { fresh: self.fresh.saturating_sub(o.fresh), cached: self.cached.saturating_sub(o.cached), output: self.output.saturating_sub(o.output) }
    }
}

/// One of the plan's limits.
#[derive(Clone, Debug, PartialEq)]
pub struct Limit {
    /// Such as "5-hour".
    pub name: String,
    pub percent: f64,
    /// Seconds since 1970.
    pub resets: Option<i64>,
}

/// What a provider's message says about usage.
#[derive(Clone, Debug, PartialEq)]
pub enum Report {
    Limits(Vec<Limit>),
    /// How much the last request held, and how much fits.
    Context(u64, Option<u64>),
    /// Everything since the provider was started.
    Total(Tokens),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Usage {
    pub provider: &'static str,
    pub limits: Vec<Limit>,
    pub context: Option<(u64, Option<u64>)>,
    pub session: Option<Tokens>,
    pub task: Option<Tokens>,
    pub low: bool,
    /// The session's total when the task began.
    before: Tokens,
}

fn short(n: u64) -> String {
    match n {
        0..=999 => n.to_string(),
        1_000..=99_949 => format!("{:.1}k", n as f64 / 1e3),
        99_950..=999_499 => format!("{:.0}k", n as f64 / 1e3),
        _ => format!("{:.1}M", n as f64 / 1e6),
    }
}

fn long(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn span(seconds: i64) -> String {
    let minutes = (seconds + 59) / 60;
    match (minutes / 1440, minutes / 60 % 24, minutes % 60) {
        (0, 0, m) => format!("{m} min"),
        (0, h, m) => format!("{h} h {m} min"),
        (1, h, _) => format!("1 day {h} h"),
        (d, h, _) => format!("{d} days {h} h"),
    }
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

impl Usage {
    /// A new conversation. The plan's limits do not care about that.
    pub fn new_session(&mut self, provider: &'static str, low: bool) {
        let limits = if self.provider == provider { std::mem::take(&mut self.limits) } else { vec![] };
        *self = Usage { provider, limits, low, ..Default::default() };
    }

    pub fn new_task(&mut self) {
        self.before = self.session.unwrap_or_default();
        self.task = self.session.map(|_| Tokens::default());
    }

    pub fn take(&mut self, report: Report) {
        match report {
            Report::Limits(limits) => self.limits = limits,
            Report::Context(used, window) => self.context = Some((used, window.filter(|w| *w > 0).or(self.context.and_then(|c| c.1)))),
            Report::Total(t) => {
                self.session = Some(t);
                self.task = Some(t.since(self.before));
            }
        }
    }

    fn context_percent(&self) -> Option<f64> {
        self.context.and_then(|(used, window)| window.map(|w| used as f64 * 100.0 / w as f64))
    }

    /// The line that is always there.
    pub fn line(&self) -> String {
        let mut parts = vec![];
        if !self.limits.is_empty() {
            let each: Vec<_> = self.limits.iter().map(|l| format!("{} {:.0}%", l.name, l.percent)).collect();
            parts.push(format!("Plan used: {}", each.join(", ")));
        } else if let Some(p) = self.context_percent() {
            parts.push(format!("Context {p:.0}% full"));
        }
        if let (Some(task), Some(session)) = (self.task, self.session) {
            parts.push(format!("Tokens: task {}, session {}", short(task.new()), short(session.new())));
        }
        if parts.is_empty() {
            parts.push("No usage reported yet".into());
        }
        if self.low {
            parts.push("Low".into());
        }
        parts.join(" · ")
    }

    /// The same with every number explained, in Markdown.
    pub fn details(&self) -> String {
        self.details_at(now())
    }

    fn details_at(&self, now: i64) -> String {
        let name = if self.provider.is_empty() { "The provider" } else { self.provider };
        let mut out = String::from("### Usage\n\n**Plan limits**\n");
        if self.limits.is_empty() {
            out += &format!("{name} has not reported how much of your plan is used.\n");
        } else {
            for l in &self.limits {
                let resets = l.resets.filter(|r| *r > now).map(|r| format!(", resets in {}", span(r - now))).unwrap_or_default();
                out += &format!("- {}: {:.0}% used{resets}\n", l.name, l.percent);
            }
            out += &format!("\nReported by {name} for your whole account, so other apps and chats on the same plan count too.\n");
        }
        out += "\n**Context window**\n";
        out += &match (self.context, self.context_percent()) {
            (Some((used, Some(window))), Some(p)) => format!("{p:.0}% full: the last request held {} of {} tokens. This is how much of the conversation the model is holding, not how much of your plan is used.\n", long(used), long(window)),
            (Some((used, _)), _) => format!("The last request held {} tokens. {name} has not said how many fit.\n", long(used)),
            _ => format!("{name} has not reported it yet.\n"),
        };
        out += "\n**Tokens**\n";
        match (self.task, self.session) {
            (Some(task), Some(session)) => {
                for (what, t) in [("This task", task), ("This session", session)] {
                    out += &format!("- {what}: {} ({} new input + {} output), plus {} read again from cache\n", long(t.new()), long(t.fresh), long(t.output), long(t.cached));
                }
                out += "\nA task runs from your message until the reply. A session is the conversation since New Conversation, a change of provider or model, or the start of DeskPincer. \
                    Every step reads the conversation again, mostly from the provider's cache, which usually costs much less than new input, so it is listed apart.\n";
            }
            _ => out += &format!("{name} has not reported token counts.\n"),
        }
        out += if self.low { "\nLow token usage is **on**. Turn it off in the icon's menu." } else { "\nTo use fewer, turn on **Low Token Usage** in the icon's menu." };
        out
    }
}

/// Seconds since 1970 of a time such as "2026-12-26T15:30:00+00:00".
pub fn parse_time(text: &str) -> Option<i64> {
    let (date, time) = text.split_once('T')?;
    let mut d = date.split('-').map(|p| p.parse::<i64>().ok());
    let (y, m, day) = (d.next()??, d.next()??, d.next()??);
    let (clock, offset) = match time.find(['Z', '+', '-']) {
        Some(i) => time.split_at(i),
        None => (time, "Z"),
    };
    let mut c = clock.split(':').map(|p| p.split('.').next().and_then(|p| p.parse::<i64>().ok()));
    let (h, min, s) = (c.next()??, c.next()??, c.next().flatten().unwrap_or(0));
    let shift = match offset.strip_prefix(['+', '-']) {
        Some(o) => {
            let (oh, om) = o.split_once(':')?;
            (oh.parse::<i64>().ok()? * 60 + om.parse::<i64>().ok()?) * if offset.starts_with('-') { -60 } else { 60 }
        }
        None => 0,
    };
    // Counts the days with years that begin in March, so that a leap day comes last.
    let (y, m) = if m <= 2 { (y - 1, m + 9) } else { (y, m - 3) };
    let days = 365 * y + y.div_euclid(4) - y.div_euclid(100) + y.div_euclid(400) + (153 * m + 2) / 5 + day - 1 - 719_468;
    Some(days * 86_400 + h * 3600 + min * 60 + s - shift)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn total(fresh: u64, cached: u64, output: u64) -> Report {
        Report::Total(Tokens { fresh, cached, output })
    }

    #[test]
    fn a_task_counts_from_its_message_and_a_session_from_the_start() {
        let mut u = Usage::default();
        u.new_session("Codex", false);
        assert_eq!(u.line(), "No usage reported yet");
        u.new_task();
        u.take(total(1000, 0, 200));
        u.new_task();
        assert!(u.line().ends_with("task 0, session 1.2k"));
        u.take(total(1500, 9000, 300));
        assert_eq!(u.task, Some(Tokens { fresh: 500, cached: 9000, output: 100 }));
        assert!(u.line().ends_with("Tokens: task 600, session 1.8k"), "{}", u.line());
        assert!(u.details().contains("This task: 600 (500 new input + 100 output), plus 9,000 read again from cache"));
    }

    #[test]
    fn the_plan_comes_before_the_context_and_nothing_is_made_up() {
        let mut u = Usage::default();
        u.new_session("Gemini CLI", false);
        for missing in ["has not reported how much of your plan", "Gemini CLI has not reported it yet", "has not reported token counts"] {
            assert!(u.details().contains(missing), "{missing}");
        }
        u.take(Report::Context(50_000, None));
        assert!(!u.line().contains('%') && u.details().contains("has not said how many fit"));
        u.take(Report::Context(50_000, Some(200_000)));
        assert_eq!(u.line(), "Context 25% full");
        u.take(Report::Limits(vec![Limit { name: "5-hour".into(), percent: 7.8, resets: Some(8_000) }, Limit { name: "Weekly".into(), percent: 13.0, resets: Some(200_000) }]));
        assert_eq!(u.line(), "Plan used: 5-hour 8%, Weekly 13%");
        let d = u.details_at(1_000);
        assert!(d.contains("5-hour: 8% used, resets in 1 h 57 min") && d.contains("Weekly: 13% used, resets in 2 days 7 h"), "{d}");
        assert!(!u.details_at(9_000).contains("resets in 0"));
    }

    #[test]
    fn a_new_session_keeps_the_plan_but_not_another_providers() {
        let mut u = Usage::default();
        u.new_session("Codex", false);
        u.take(Report::Limits(vec![Limit { name: "5-hour".into(), percent: 1.0, resets: None }]));
        u.take(total(5, 5, 5));
        u.new_session("Codex", true);
        assert_eq!(u.line(), "Plan used: 5-hour 1% · Low");
        u.new_session("Claude Code", true);
        assert!(u.limits.is_empty());
    }

    #[test]
    fn times_and_numbers() {
        assert_eq!(parse_time("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_time("2026-12-26T15:30:00+00:00"), Some(1_798_299_000));
        assert_eq!(parse_time("2026-12-26T16:30:00.123+01:00"), Some(1_798_299_000));
        assert_eq!(parse_time("2024-02-29T00:00:00Z"), Some(1_709_164_800));
        assert_eq!(parse_time("soon"), None);
        assert_eq!([short(999), short(12_345), short(99_960), short(2_340_000)], ["999", "12.3k", "100k", "2.3M"]);
        assert_eq!([long(5), long(1_234_567)], ["5", "1,234,567"]);
    }
}
