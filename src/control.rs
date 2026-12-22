//! State shared by the tools, the takeover watcher, the Claude process and the UI.

use core_graphics::geometry::CGRect;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::sync::mpsc::{channel, Sender};
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub struct Mark {
    pub frame: CGRect,
    pub label: String,
}

pub enum Event {
    /// Claude is working; the text says on what.
    Working(String),
    Reply(String),
    Idle,
    Stopped(String),
    Problem(String),
    Confirm(String),
    ConfirmClosed,
    /// The agent is about to use the mouse here (global points).
    Pointer(f64, f64),
    Marks(Vec<Mark>),
    /// Let the agent's click pass through the panel, then stop doing so.
    PassThrough(bool),
    Account(String),
}

pub struct Control {
    /// Rises on every stop. An action list only runs while the number it started with is current.
    run: AtomicU64,
    halted: AtomicBool,
    pub busy: AtomicBool,
    /// True once the current turn has used the mouse or keyboard.
    pub acted: AtomicBool,
    pub confirming: AtomicBool,
    pub panel_has_keyboard: AtomicBool,
    pub panel_frame: Mutex<Option<CGRect>>,
    answer: Mutex<Option<Sender<bool>>>,
    sink: Box<dyn Fn(Event) + Send + Sync>,
}

impl Control {
    pub fn new(sink: impl Fn(Event) + Send + Sync + 'static) -> Self {
        Control {
            run: AtomicU64::new(0),
            halted: AtomicBool::new(false),
            busy: AtomicBool::new(false),
            acted: AtomicBool::new(false),
            confirming: AtomicBool::new(false),
            panel_has_keyboard: AtomicBool::new(false),
            panel_frame: Mutex::new(None),
            answer: Mutex::new(None),
            sink: Box::new(sink),
        }
    }

    pub fn emit(&self, e: Event) {
        (self.sink)(e)
    }

    pub fn run_id(&self) -> u64 {
        self.run.load(SeqCst)
    }

    pub fn live(&self, run: u64) -> bool {
        !self.halted.load(SeqCst) && self.run_id() == run
    }

    /// Ends every running action at once and refuses new ones until `release`.
    pub fn halt(&self) {
        self.halted.store(true, SeqCst);
        self.run.fetch_add(1, SeqCst);
        self.answer(false);
    }

    pub fn release(&self) {
        self.halted.store(false, SeqCst);
        self.acted.store(false, SeqCst);
    }

    /// Sleeps in small steps. Returns false if the run was stopped meanwhile.
    pub fn wait(&self, run: u64, time: Duration) -> bool {
        let end = Instant::now() + time;
        while Instant::now() < end {
            if !self.live(run) {
                return false;
            }
            std::thread::sleep(Duration::from_millis(15).min(end.saturating_duration_since(Instant::now())));
        }
        self.live(run)
    }

    /// Shows the question and blocks until the user answers. No answer means no.
    pub fn confirm(&self, question: &str, patience: Duration) -> bool {
        let (tx, rx) = channel();
        *self.answer.lock().unwrap() = Some(tx);
        self.confirming.store(true, SeqCst);
        self.emit(Event::Confirm(question.into()));
        let yes = rx.recv_timeout(patience).unwrap_or(false);
        *self.answer.lock().unwrap() = None;
        self.confirming.store(false, SeqCst);
        self.emit(Event::ConfirmClosed);
        yes
    }

    pub fn answer(&self, yes: bool) {
        if let Some(tx) = self.answer.lock().unwrap().take() {
            let _ = tx.send(yes);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn halt_ends_waits_and_denies_questions() {
        let c = Arc::new(Control::new(|_| {}));
        let run = c.run_id();
        let c2 = c.clone();
        let asked = std::thread::spawn(move || c2.confirm("Send?", Duration::from_secs(5)));
        while !c.confirming.load(SeqCst) {
            std::thread::yield_now();
        }
        let start = Instant::now();
        c.halt();
        assert!(!asked.join().unwrap());
        assert!(!c.wait(run, Duration::from_secs(5)));
        assert!(start.elapsed() < Duration::from_secs(1));
        // Releasing lets new runs start, but never revives the old one.
        c.release();
        assert!(!c.live(run) && c.live(c.run_id()));
    }

    #[test]
    fn silence_is_no() {
        assert!(!Control::new(|_| {}).confirm("Send?", Duration::from_millis(20)));
    }
}
