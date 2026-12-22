//! Notices when the user grants Accessibility or Screen Recording, and restarts the app if it
//! cannot use the permission otherwise.

use super::{ax, capture, update as system};
use crate::control::Event;
use crate::ui::{on_ui, post};
use crate::update::GRANTED;
use anyhow::{Context, Result};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::time::{Duration, Instant};

const OFTEN: Duration = Duration::from_secs(1);
/// Once the user seems to have left it for later.
const SELDOM: Duration = Duration::from_secs(10);
const PATIENCE: Duration = Duration::from_secs(600);

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Access {
    pub control: bool,
    pub see: bool,
}

impl Access {
    /// What this process may do. macOS can go on saying no to Screen Recording until a restart.
    pub fn here() -> Self {
        Access { control: ax::trusted(), see: capture::allowed() }
    }

    /// What the app may do after a restart, by asking from a new process.
    fn afresh() -> Result<Self> {
        let out = Command::new(std::env::current_exe()?).arg("permissions").stdin(Stdio::null()).stderr(Stdio::null()).output()?;
        Self::parse(&String::from_utf8_lossy(&out.stdout)).context("no answer")
    }

    /// The `permissions` subcommand.
    pub fn print() {
        let Access { control, see } = Self::here();
        println!("{control} {see}");
    }

    fn parse(text: &str) -> Option<Self> {
        let (control, see) = text.trim().split_once(' ')?;
        Some(Access { control: control.parse().ok()?, see: see.parse().ok()? })
    }

    pub fn complete(&self) -> bool {
        self.control && self.see
    }

    pub fn request(&self) -> String {
        let missing = match (self.control, self.see) {
            (false, false) => "Accessibility (to click and type) and Screen Recording (to see)",
            (false, true) => "Accessibility (to click and type)",
            _ => "Screen Recording (to see)",
        };
        format!("DeskPincer needs {missing}. Turn it on in System Settings › Privacy & Security. DeskPincer notices by itself and restarts if it has to.")
    }
}

#[derive(Debug, PartialEq)]
enum Next {
    Wait,
    /// Something changed, but something is still missing.
    Tell,
    /// Everything works without a restart.
    Ready,
    Restart,
    /// A restart did not help, or was not possible.
    GiveUp,
}

/// Decides what to do. Every restart needs a grant that came after the last one, so there can be no loop.
struct Watch {
    known: Access,
    /// Something was missing since the last restart, so a complete answer means a new grant.
    was_missing: bool,
    gave_up: bool,
}

impl Watch {
    /// `restarted`: this process is itself the result of such a restart. If something seems to be
    /// missing right away, that is no news, and another restart would not change it.
    fn new(here: Access, restarted: bool) -> Self {
        Watch { known: here, was_missing: !restarted, gave_up: false }
    }

    fn judge(&mut self, here: Access, afresh: Access) -> Next {
        if here.complete() {
            return Next::Ready;
        }
        if !afresh.complete() {
            self.was_missing = true;
            self.gave_up = false;
            let news = self.known != afresh;
            self.known = afresh;
            return if news { Next::Tell } else { Next::Wait };
        }
        if std::mem::take(&mut self.was_missing) {
            return Next::Restart;
        }
        if std::mem::replace(&mut self.gave_up, true) { Next::Wait } else { Next::GiveUp }
    }
}

/// Watches until nothing is missing. Does nothing if that is already going on.
pub fn watch(here: Access) {
    static WATCHING: AtomicBool = AtomicBool::new(false);
    if WATCHING.swap(true, SeqCst) {
        return;
    }
    let restarted = std::env::args().nth(1).is_some_and(|a| a.starts_with(GRANTED));
    std::thread::spawn(move || {
        let begun = Instant::now();
        let mut watch = Watch::new(here, restarted);
        loop {
            std::thread::sleep(if begun.elapsed() < PATIENCE { OFTEN } else { SELDOM });
            let Ok(afresh) = Access::afresh() else { continue };
            match watch.judge(Access::here(), afresh) {
                Next::Wait => {}
                Next::Tell => post(Event::Problem(afresh.request())),
                Next::Ready => {
                    WATCHING.store(false, SeqCst);
                    return post(Event::Problem("DeskPincer is ready. What should I do?".into()));
                }
                Next::Restart => match restart() {
                    Ok(()) => return on_ui(|ui| ui.quit()),
                    Err(e) => eprintln!("deskpincer: could not restart: {e:#}"),
                },
                Next::GiveUp => post(Event::Problem(
                    "The permissions are on, but DeskPincer cannot use them yet. Quit it from the menu bar and open it again. If that does not help, remove it from the lists in Privacy & Security and add it again.".into(),
                )),
            }
        }
    });
}

/// Starts a new copy, which waits for this one to end.
fn restart() -> Result<()> {
    system::open(&system::installed()?, &format!("{GRANTED}{}", std::process::id()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: Access = Access { control: false, see: false };
    const CONTROL: Access = Access { control: true, see: false };
    const ALL: Access = Access { control: true, see: true };

    #[test]
    fn a_grant_restarts_once() {
        let mut w = Watch::new(NONE, false);
        assert_eq!(w.judge(NONE, NONE), Next::Wait);
        assert_eq!(w.judge(CONTROL, CONTROL), Next::Tell);
        assert_eq!(w.judge(CONTROL, CONTROL), Next::Wait);
        assert_eq!(w.judge(CONTROL, ALL), Next::Restart);
        // Only reached if the restart failed.
        assert_eq!(w.judge(CONTROL, ALL), Next::GiveUp);
        assert_eq!(w.judge(CONTROL, ALL), Next::Wait);
    }

    #[test]
    fn a_grant_before_the_first_look_counts() {
        assert_eq!(Watch::new(CONTROL, false).judge(CONTROL, ALL), Next::Restart);
    }

    #[test]
    fn a_restart_that_did_not_help_is_not_repeated() {
        let mut w = Watch::new(CONTROL, true);
        assert_eq!(w.judge(CONTROL, ALL), Next::GiveUp);
        assert_eq!(w.judge(CONTROL, ALL), Next::Wait);
        // Taken away and granted again, which is a new grant.
        assert_eq!(w.judge(CONTROL, CONTROL), Next::Wait);
        assert_eq!(w.judge(CONTROL, ALL), Next::Restart);
    }

    #[test]
    fn no_restart_if_it_works_already() {
        let see = Access { control: false, see: true };
        assert_eq!(Watch::new(see, false).judge(ALL, ALL), Next::Ready);
    }

    #[test]
    fn answers_are_read_back() {
        assert_eq!(Access::parse("true false\n"), Some(CONTROL));
        for bad in ["", "true", "yes no", "true false true"] {
            assert_eq!(Access::parse(bad), None, "{bad}");
        }
    }
}
