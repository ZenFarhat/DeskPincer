//! What the panel does with the microphone, the same on both systems: turning it on and off,
//! downloading a model, and acting on what was said.
//! Everything here runs on the UI's thread.

use crate::agent::Agent;
use crate::control::Control;
use crate::settings::Settings;
use crate::ui::{on_ui, Ui};
use crate::voice::{self, Heard, Listener, Model};
use crate::{apps, mic, process};
use anyhow::{bail, Result};
use std::cell::{Cell, RefCell};
use std::sync::atomic::Ordering::SeqCst;
use std::sync::{Arc, Mutex};

/// What a platform's panel has to offer.
pub trait Panel {
    fn talk(&self) -> &Talk;
    fn control(&self) -> &Control;
    /// Asks in a window of its own, where only `yes` agrees. Waits for the answer.
    fn warn(&self, question: &str, text: &str, yes: &str) -> bool;
    /// Tells the user something without touching the state of the work.
    fn say(&self, text: String);
    /// Shows the panel without taking the keyboard.
    fn appear(&self);
    /// Hands the keyboard back to the app underneath.
    fn let_go(&self);
    fn field_is_empty(&self) -> bool;
    /// Answers the question that is open, as its buttons do.
    fn answer(&self, yes: bool);
    /// Hands over a message, unless the system does not let us work yet.
    fn send(&self, text: String);
    /// The hint, the microphone button, the chosen model or the leave to do everything changed.
    fn show_voice(&self);
}

struct Session {
    /// Dropping it turns the microphone off.
    _listener: Listener,
    /// Tells a late word from an earlier listener apart from the current one's.
    id: u64,
    ready: bool,
    /// The user is speaking; the words so far.
    words: Option<String>,
}

pub struct Talk {
    agent: Arc<Agent>,
    ctl: Arc<Control>,
    settings: Arc<Mutex<Settings>>,
    session: RefCell<Option<Session>>,
    count: Cell<u64>,
    /// Percentage of the download that has arrived.
    downloading: Cell<Option<u64>>,
}

impl Talk {
    pub fn new(agent: Arc<Agent>, ctl: Arc<Control>, settings: Arc<Mutex<Settings>>) -> Self {
        Talk { agent, ctl, settings, session: RefCell::new(None), count: Cell::new(0), downloading: Cell::new(None) }
    }

    pub fn is_on(&self) -> bool {
        self.session.borrow().is_some()
    }

    pub fn is_downloading(&self) -> bool {
        self.downloading.get().is_some()
    }

    pub fn chosen(&self) -> Option<String> {
        self.settings.lock().unwrap().voice_model.clone()
    }

    /// What the empty text field says.
    pub fn hint(&self) -> String {
        const ROOM: usize = 42;
        match (&*self.session.borrow(), self.downloading.get()) {
            (Some(s), _) if !s.ready => "Starting the microphone…".into(),
            (Some(Session { words: None, .. }), _) => "Listening. Just talk.".into(),
            (Some(Session { words: Some(words), .. }), _) => match words.chars().count() {
                0 => "…".into(),
                // The latest words matter most.
                n if n > ROOM => format!("…{}", words.chars().skip(n - ROOM).collect::<String>()),
                _ => words.clone(),
            },
            (None, Some(percent)) => format!("Downloading for voice… {percent}%"),
            (None, None) => "What should I do?".into(),
        }
    }
}

/// Downloads the model if needed, then uses it from now on.
pub fn pick(ui: &Ui, model: &'static Model) {
    let talk = ui.talk();
    if talk.is_downloading() {
        return ui.say("Another voice model is still downloading.".into());
    }
    let settings = talk.settings.lock().unwrap().clone();
    // On a Mac, Homebrew installs the engine; `ready` says so if it is missing.
    let engine = cfg!(target_os = "macos") || process::find_whisper(&settings).is_ok();
    if engine && model.installed() {
        return ready(ui, model);
    }
    talk.downloading.set(Some(0));
    ui.appear();
    ui.show_voice();
    std::thread::spawn(move || {
        let progress = |percent| {
            on_ui(move |ui| {
                if ui.talk().downloading.get().is_some_and(|p| p != percent) {
                    ui.talk().downloading.set(Some(percent));
                    ui.show_voice();
                }
            })
        };
        let engine = if engine { Ok(()) } else { process::install_whisper(progress) };
        let done = engine.and_then(|_| if model.installed() { Ok(()) } else { model.download(progress) });
        on_ui(move |ui| {
            ui.talk().downloading.set(None);
            ui.show_voice();
            match done {
                Ok(()) => ready(ui, model),
                Err(e) => ui.say(e.to_string()),
            }
        });
    });
}

fn ready(ui: &Ui, model: &Model) {
    let settings = {
        let mut s = ui.talk().settings.lock().unwrap();
        s.voice_model = Some(model.id.into());
        let _ = s.save();
        s.clone()
    };
    // The next time it is turned on, it uses the new model.
    stop(ui);
    ui.say(match process::find_whisper(&settings) {
        Ok(_) => "Voice is ready. Click the microphone and just talk. When you pause, I start. Click it again to turn it off.".into(),
        Err(e) => e.to_string(),
    });
}

/// Uses this microphone from now on, or the system's choice.
pub fn pick_input(ui: &Ui, id: Option<String>) {
    {
        let mut s = ui.talk().settings.lock().unwrap();
        s.voice_input = id;
        let _ = s.save();
    }
    // If it is listening, go on with the new one.
    if stop(ui) {
        if let Err(e) = start(ui) {
            ui.say(e.to_string());
        }
    }
}

/// The microphone button and its shortcut: turns listening on or off.
pub fn press(ui: &Ui) {
    ui.appear();
    if stop(ui) {
        return;
    }
    match start(ui) {
        // The agent needs the keyboard for the app underneath.
        Ok(()) => ui.let_go(),
        Err(e) => ui.say(e.to_string()),
    }
}

fn start(ui: &Ui) -> Result<()> {
    let talk = ui.talk();
    if talk.is_downloading() {
        return Ok(());
    }
    let settings = talk.settings.lock().unwrap().clone();
    let engine = process::find_whisper(&settings)?;
    let Some(model) = settings.voice_model.as_deref().and_then(voice::model).filter(|m| m.installed()) else {
        bail!("To speak instead of typing, choose a model under Voice in the DeskPincer icon's menu. It downloads once and then runs on this computer.");
    };
    match mic::allowed() {
        Some(true) => {}
        Some(false) => bail!(mic::NOT_ALLOWED),
        None => {
            mic::request_access(|| {
                on_ui(|ui| {
                    if mic::allowed() == Some(true) && !ui.talk().is_on() {
                        press(ui);
                    }
                })
            });
            return Ok(());
        }
    }
    let id = talk.count.get() + 1;
    talk.count.set(id);
    let names = || format!("DeskPincer, Claude, {}.", apps::front().map(|a| a.name).unwrap_or_default());
    let ctl = talk.ctl.clone();
    let listener = Listener::start(engine, model, settings.voice_language, settings.voice_input, names, move |what| {
        // Before the panel hears of it, so that the mouse holds still at once.
        if matches!(what, Heard::Started) {
            ctl.paused.store(true, SeqCst);
        }
        on_ui(move |ui| heard(ui, id, what));
    });
    talk.session.replace(Some(Session { _listener: listener, id, ready: false, words: None }));
    ui.show_voice();
    Ok(())
}

fn heard(ui: &Ui, id: u64, what: Heard) {
    let talk = ui.talk();
    let mut said = None;
    {
        let mut session = talk.session.borrow_mut();
        let Some(s) = session.as_mut().filter(|s| s.id == id) else {
            // Turned off meanwhile. The last `Started` may have come after that.
            let speaking = session.as_ref().is_some_and(|s| s.words.is_some());
            return talk.ctl.paused.store(speaking, SeqCst);
        };
        match what {
            Heard::Ready => s.ready = true,
            Heard::Started => s.words = Some(String::new()),
            Heard::Partly(words) => s.words = Some(words),
            Heard::Said(text) => {
                s.words = None;
                said = Some(text);
            }
            Heard::Ended(why) => {
                drop(session);
                stop(ui);
                return ui.say(why);
            }
        }
    }
    ui.show_voice();
    if let Some(text) = said {
        if let Some(text) = text {
            obey(ui, text);
        }
        // Only now, so that no step planned before the message slips through.
        talk.ctl.paused.store(false, SeqCst);
    }
}

/// Does what was said.
fn obey(ui: &Ui, text: String) {
    let talk = ui.talk();
    let asking = talk.ctl.confirming.load(SeqCst);
    if voice::means_stop(&text) {
        return talk.agent.stop("Stopped.");
    }
    if !(asking && voice::means_no(&text)) {
        // Unless they are also writing something, the agent needs the keyboard back.
        if ui.field_is_empty() {
            ui.let_go();
        }
        ui.send(text);
    }
    // Anything but a click on yes means not yet.
    if asking {
        talk.ctl.answer(false);
    }
}

/// Turns the microphone off. Returns false if it was not on.
pub fn stop(ui: &Ui) -> bool {
    let was_on = ui.talk().session.replace(None).is_some();
    ui.talk().ctl.paused.store(false, SeqCst);
    ui.show_voice();
    was_on
}
