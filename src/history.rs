//! What was said and done since the app started. Kept in memory only.

use crate::control::{Event, STILL_THINKING, THINKING};

const KEPT: usize = 300;
pub const NOTHING_YET: &str = "Nothing yet. What you ask for and what gets done will show up here.";

#[derive(Clone, Debug, PartialEq)]
pub enum Entry {
    You(String),
    Reply(String),
    /// Something the agent did, or a step that failed.
    Step(String),
    /// A stop, a problem, or an answer to a question.
    Note(String),
    NewConversation,
}

#[derive(Default)]
pub struct History(Vec<Entry>);

impl History {
    pub fn add(&mut self, e: Entry) {
        // Waiting and looking come up again and again; once in a row is enough.
        if self.0.last() == Some(&e) || (e == Entry::NewConversation && self.0.is_empty()) {
            return;
        }
        self.0.push(e);
        if self.0.len() > KEPT {
            self.0.drain(..self.0.len() - KEPT);
        }
    }

    /// Keeps what is worth reading again.
    pub fn record(&mut self, e: &Event) {
        self.add(match e {
            Event::Working(what) if !matches!(what.as_str(), THINKING | STILL_THINKING | "Looking at the screen") => Entry::Step(what.clone()),
            Event::Reply(text) if text.is_empty() => Entry::NewConversation,
            Event::Reply(text) => Entry::Reply(text.clone()),
            Event::Failed(why) => Entry::Step(format!("That did not work: {}", crate::tree::clip(why, 160))),
            Event::Stopped(why) => Entry::Note(why.clone()),
            Event::Problem(text) => Entry::Note(text.clone()),
            _ => return,
        });
    }

    pub fn answered(&mut self, yes: bool, question: Option<&str>) {
        let question = question.unwrap_or_default().replace('\n', " ");
        self.add(Entry::Note(format!("You {}: {question}", if yes { "allowed" } else { "did not allow" })));
    }

    pub fn entries(&self) -> &[Entry] {
        &self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeats_and_old_entries_go() {
        let mut h = History::default();
        h.add(Entry::NewConversation);
        assert!(h.entries().is_empty());
        for _ in 0..3 {
            h.add(Entry::Step("Waiting".into()));
        }
        assert_eq!(h.entries().len(), 1);
        for i in 0..KEPT + 5 {
            h.add(Entry::You(i.to_string()));
        }
        assert_eq!(h.entries().len(), KEPT);
        assert_eq!(h.entries().last(), Some(&Entry::You((KEPT + 4).to_string())));
    }
}
