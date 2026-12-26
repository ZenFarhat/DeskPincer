//! State shared by the tools, the takeover watcher, the provider's process and the UI.

use crate::geom::Rect;
use crate::provider::Provider;
use crate::usage::Usage;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const THINKING: &str = "Thinking";
pub const STILL_THINKING: &str = "Still thinking. Press Esc to stop";
const LONG: Duration = Duration::from_secs(10);

pub struct Mark {
    pub frame: Rect,
    pub label: String,
}

pub enum Event {
    /// The provider is working; the text says on what.
    Working(String),
    Reply(String),
    /// A step did not work. The model is told as well and usually finds another way.
    Failed(String),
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
    /// Every provider and whether it is installed, and the one in use.
    Providers(Vec<(Provider, bool)>, Provider),
    /// The provider's models as ID and title, and the one in use.
    Models(Vec<(String, String)>, String),
    Usage(Usage),
}

pub struct Control {
    /// Rises on every stop. An action list only runs while the number it started with is current.
    run: AtomicU64,
    halted: AtomicBool,
    pub busy: AtomicBool,
    /// True once the current turn has used the mouse or keyboard.
    pub acted: AtomicBool,
    pub confirming: AtomicBool,
    /// The user is speaking: hold still until it is clear what they want.
    pub paused: AtomicBool,
    /// The user sent a message that the model has not seen, so steps planned before it may be wrong now.
    pub interrupted: AtomicBool,
    /// Whether any touch of the mouse or keyboard stops the agent, see `Settings::takeover`.
    pub takeover: AtomicBool,
    /// The user chose not to be asked before risky actions, see `trust.rs`.
    pub allow_all: AtomicBool,
    /// See `Settings::low_tokens`.
    pub low_tokens: AtomicBool,
    pub panel_has_keyboard: AtomicBool,
    pub panel_frame: Mutex<Option<Rect>>,
    /// Counts the questions, to tell one from the next.
    question: AtomicU64,
    /// Counts the events that show progress, to notice when there is none.
    progress: AtomicU64,
    stopped: Mutex<Option<Instant>>,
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
            paused: AtomicBool::new(false),
            interrupted: AtomicBool::new(false),
            takeover: AtomicBool::new(false),
            allow_all: AtomicBool::new(false),
            low_tokens: AtomicBool::new(false),
            question: AtomicU64::new(0),
            panel_has_keyboard: AtomicBool::new(false),
            panel_frame: Mutex::new(None),
            progress: AtomicU64::new(0),
            stopped: Mutex::new(None),
            answer: Mutex::new(None),
            sink: Box::new(sink),
        }
    }

    pub fn emit(&self, e: Event) {
        if !matches!(e, Event::Account(_) | Event::Providers(..) | Event::Models(..) | Event::Usage(_)) {
            self.progress.fetch_add(1, SeqCst);
        }
        (self.sink)(e)
    }

    /// It is the model's turn again. Says so, and says it differently if that takes long.
    pub fn thinking(self: &Arc<Self>) {
        self.thinking_for(LONG);
    }

    fn thinking_for(self: &Arc<Self>, long: Duration) {
        self.emit(Event::Working(THINKING.into()));
        let (me, run, since) = (self.clone(), self.run_id(), self.progress.load(SeqCst));
        std::thread::spawn(move || {
            std::thread::sleep(long);
            if me.busy.load(SeqCst) && me.live(run) && me.progress.load(SeqCst) == since {
                me.emit(Event::Working(STILL_THINKING.into()));
            }
        });
    }

    pub fn run_id(&self) -> u64 {
        self.run.load(SeqCst)
    }

    pub fn halted(&self) -> bool {
        self.halted.load(SeqCst)
    }

    pub fn live(&self, run: u64) -> bool {
        !self.halted.load(SeqCst) && self.run_id() == run
    }

    /// Ends every running action at once and refuses new ones until `release`.
    pub fn halt(&self) {
        *self.stopped.lock().unwrap() = Some(Instant::now());
        self.halted.store(true, SeqCst);
        self.run.fetch_add(1, SeqCst);
        self.answer(false);
    }

    /// The Esc that stops the work also reaches the panel, which must not hide because of it.
    pub fn just_stopped(&self) -> bool {
        self.stopped.lock().unwrap().is_some_and(|t| t.elapsed() < Duration::from_millis(600))
    }

    pub fn release(&self) {
        self.halted.store(false, SeqCst);
        self.acted.store(false, SeqCst);
        self.interrupted.store(false, SeqCst);
    }

    /// Holds still while the user speaks. Returns false if the next step should not happen,
    /// because of a stop or because of what they said.
    pub fn go_on(&self, run: u64) -> bool {
        let end = Instant::now() + Duration::from_secs(90);
        while self.paused.load(SeqCst) && self.live(run) && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(15));
        }
        self.live(run) && !self.interrupted.load(SeqCst)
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
        // A stop just before this line found nobody to answer.
        if self.halted() {
            *self.answer.lock().unwrap() = None;
            return false;
        }
        self.question.fetch_add(1, SeqCst);
        self.confirming.store(true, SeqCst);
        self.emit(Event::Confirm(question.into()));
        let yes = rx.recv_timeout(patience).unwrap_or(false);
        *self.answer.lock().unwrap() = None;
        self.confirming.store(false, SeqCst);
        self.emit(Event::ConfirmClosed);
        yes
    }

    /// The question that waits for an answer right now.
    pub fn asking(&self) -> Option<u64> {
        self.confirming.load(SeqCst).then(|| self.question.load(SeqCst))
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
    fn nothing_is_asked_after_a_stop() {
        let c = Control::new(|_| panic!("no question should be shown"));
        c.halt();
        let start = Instant::now();
        assert!(!c.confirm("Send?", Duration::from_secs(5)));
        assert!(start.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn speaking_holds_the_next_step_and_a_message_cancels_it() {
        let c = Arc::new(Control::new(|_| {}));
        let run = c.run_id();
        assert!(c.go_on(run));
        for said in [false, true] {
            c.paused.store(true, SeqCst);
            let c2 = c.clone();
            let step = std::thread::spawn(move || c2.go_on(run));
            std::thread::sleep(Duration::from_millis(60));
            assert!(!step.is_finished());
            c.interrupted.store(said, SeqCst);
            c.paused.store(false, SeqCst);
            assert_eq!(step.join().unwrap(), !said);
        }
        // A stop does not wait for the end of the sentence.
        c.paused.store(true, SeqCst);
        c.halt();
        assert!(!c.go_on(run));
    }

    #[test]
    fn a_long_silence_is_mentioned_but_not_after_progress_or_a_stop() {
        let said = Arc::new(Mutex::new(vec![]));
        let log = said.clone();
        let c = Arc::new(Control::new(move |e| if let Event::Working(w) = e { log.lock().unwrap().push(w) }));
        let wait = || std::thread::sleep(Duration::from_millis(120));
        c.busy.store(true, SeqCst);
        c.thinking_for(Duration::from_millis(30));
        wait();
        assert_eq!(said.lock().unwrap().drain(..).collect::<Vec<_>>(), [THINKING, STILL_THINKING]);
        c.thinking_for(Duration::from_millis(30));
        c.emit(Event::Working("Clicking".into()));
        wait();
        assert_eq!(said.lock().unwrap().drain(..).collect::<Vec<_>>(), [THINKING, "Clicking"]);
        c.thinking_for(Duration::from_millis(30));
        c.halt();
        wait();
        assert_eq!(*said.lock().unwrap(), [THINKING]);
    }

    #[test]
    fn silence_is_no() {
        assert!(!Control::new(|_| {}).confirm("Send?", Duration::from_millis(20)));
    }
}
