//! Lets the user switch off the questions that `guard.rs` asks. What it refuses stays refused.
//! Never saved: it ends when DeskPincer does.

use crate::control::Control;
use crate::talk::Panel;
use crate::ui::Ui;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

pub const TITLE: &str = "Dangerously Allow All Actions";
/// The same in the panel: next to "Allow once", and while it is on.
pub const BUTTON: &str = "Dangerously allow all…";
pub const ON: &str = "⚠ All actions are allowed";
pub const OFF: &str = "Turn off";
const QUESTION: &str = "Dangerously allow all actions?";
const DANGER: &str = "DeskPincer will no longer ask before it sends, buys, deletes or runs something. \
A mistake, or text on a web page or in an email that misleads the AI, can then do harm that cannot be undone.\n\n\
It still stays out of password fields, password managers and security settings, and Esc still stops it.\n\n\
This lasts until you turn it off or DeskPincer quits or restarts.";

/// Whether it can be switched. While the AI works, it could click this and the warning itself, so
/// then it only turns off. A question holds the AI still until it is answered, so then it is safe.
pub fn available(ui: &Ui) -> bool {
    let ctl = ui.control();
    ctl.allow_all.load(SeqCst) || !ctl.busy.load(SeqCst) || ctl.asking().is_some()
}

/// Whether the yes to the warning can only have come from the user: nothing ran while it was open.
fn still_safe(ctl: &Control, asked: Option<u64>) -> bool {
    if asked.is_some() { ctl.asking() == asked } else { !ctl.busy.load(SeqCst) }
}

/// The menu item and both buttons in the panel.
pub fn toggle(ui: &Ui) {
    static ASKING: AtomicBool = AtomicBool::new(false);
    let ctl = ui.control();
    if ctl.allow_all.swap(false, SeqCst) {
        ui.show_voice();
        return ui.say("I ask before risky actions again.".into());
    }
    if !available(ui) || ASKING.swap(true, SeqCst) {
        return;
    }
    let asked = ctl.asking();
    let yes = ui.warn(QUESTION, DANGER, "Allow All Actions");
    ASKING.store(false, SeqCst);
    if !yes {
        return;
    }
    // Work may have begun or gone on while the warning was open, and then the click may not be the user's.
    if !still_safe(ctl, asked) {
        return ui.say("I went on working in the meantime, so I still ask before risky actions. Try again when I am done.".into());
    }
    ctl.allow_all.store(true, SeqCst);
    ui.show_voice();
    ui.say("All actions are allowed. I will not ask before risky ones until you turn this off, or I quit or restart.".into());
    if asked.is_some() {
        ui.answer(true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::time::Duration;

    #[test]
    fn a_yes_counts_only_while_the_same_question_holds_the_ai_still() {
        let ctl = Arc::new(Control::new(|_| {}));
        assert!(still_safe(&ctl, None));
        ctl.busy.store(true, SeqCst);
        assert!(!still_safe(&ctl, None), "work began meanwhile");
        let ask = || {
            let c = ctl.clone();
            let asked = std::thread::spawn(move || c.confirm("Send?", Duration::from_secs(5)));
            while ctl.asking().is_none() {
                std::thread::yield_now();
            }
            (asked, ctl.asking())
        };
        let (thread, first) = ask();
        assert!(still_safe(&ctl, first));
        ctl.answer(false);
        thread.join().unwrap();
        assert!(!still_safe(&ctl, first), "the question timed out");
        let (thread, second) = ask();
        assert!(!still_safe(&ctl, first) && still_safe(&ctl, second), "another question");
        ctl.answer(true);
        assert!(thread.join().unwrap());
    }
}
