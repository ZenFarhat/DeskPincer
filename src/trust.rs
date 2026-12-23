//! Lets the user switch off the questions that `guard.rs` asks. What it refuses stays refused.
//! Never saved: it ends when DeskPincer does.

use crate::talk::Panel;
use crate::ui::Ui;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

pub const TITLE: &str = "Dangerously Allow All Actions";
const QUESTION: &str = "Dangerously allow all actions?";
const DANGER: &str = "DeskPincer will no longer ask before it sends, buys, deletes or runs something. \
A mistake, or text on a web page or in an email that misleads Claude, can then do harm that cannot be undone.\n\n\
It still stays out of password fields, password managers and security settings, and Esc still stops it.\n\n\
This lasts until you turn it off or DeskPincer quits or restarts.";

/// Whether the menu item can be used. While Claude works, it could click the item and its warning
/// itself, so then it only turns off.
pub fn available(ui: &Ui) -> bool {
    ui.control().allow_all.load(SeqCst) || !ui.control().busy.load(SeqCst)
}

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
    let yes = ui.warn(QUESTION, DANGER, "Allow All Actions");
    ASKING.store(false, SeqCst);
    if !yes {
        return;
    }
    // Work may have begun while the warning was open, and then the click may not be the user's.
    if ctl.busy.load(SeqCst) {
        return ui.say("I started working in the meantime, so I still ask before risky actions. Try again when I am done.".into());
    }
    ctl.allow_all.store(true, SeqCst);
    ui.show_voice();
    ui.say("All actions are allowed. I will not ask before risky ones until you turn this off in the menu, or I quit or restart.".into());
}
