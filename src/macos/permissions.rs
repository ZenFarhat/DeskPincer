//! Notices when the user grants Accessibility or Screen Recording, and restarts the app if it
//! cannot use the permission otherwise.

use super::{ax, capture, update as system};
use crate::control::Event;
use crate::ui::{on_ui, post};
use crate::update::GRANTED;
use anyhow::{bail, ensure, Context, Result};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::time::{Duration, Instant};

const OFTEN: Duration = Duration::from_secs(1);
/// Once the user seems to have left it for later.
const SELDOM: Duration = Duration::from_secs(10);
const PATIENCE: Duration = Duration::from_secs(600);
const BUNDLE_ID: &str = "local.deskpincer.app";
const RESET_SERVICES: [&str; 2] = ["Accessibility", "ScreenCapture"];

/// A replacement signed ad hoc can leave enabled-looking grants for the old code.
/// CDHash also catches local rebuilds with an unchanged version number. This is only
/// a change detector; macOS and the updater still perform signature verification.
pub fn prepare_build() -> Result<()> {
    let exe = std::env::current_exe()?;
    let Some(app) = exe.ancestors().nth(3).filter(|p| p.extension().is_some_and(|e| e == "app")) else {
        return Ok(());
    };
    let out = Command::new("/usr/bin/codesign").args(["-d", "--verbose=4"]).arg(app).stdin(Stdio::null()).output()?;
    ensure!(out.status.success(), "could not identify the installed build");
    let identity = build_identity(&String::from_utf8_lossy(&out.stderr))?;
    reset_for_build(&crate::settings::Settings::folder()?, &identity, |service| {
        // Always scope the reset to our app and current user; never reset all apps.
        let out = Command::new("/usr/bin/tccutil").args(["reset", service, BUNDLE_ID]).stdin(Stdio::null()).output()?;
        ensure!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr).trim());
        Ok(())
    })
}

fn build_identity(description: &str) -> Result<String> {
    ensure!(description.lines().any(|line| line == format!("Identifier={BUNDLE_ID}")), "unexpected app identifier; no permissions were reset");
    let hash = description.lines().find_map(|line| line.strip_prefix("CDHash=")).context("the app has no code identity")?;
    ensure!(hash.len() == 40 && hash.bytes().all(|b| b.is_ascii_hexdigit()), "invalid code identity");
    Ok(hash.to_ascii_lowercase())
}

fn reset_for_build(folder: &Path, identity: &str, mut reset: impl FnMut(&str) -> Result<()>) -> Result<()> {
    let marker = folder.join("permissions-build");
    match std::fs::read_to_string(&marker) {
        Ok(previous) if previous == identity => return Ok(()),
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).context("could not read the permission reset record"),
    }
    // Record the attempt BEFORE revoking grants. A permission-triggered restart must
    // never revoke the permission the user just granted, even after a partial failure.
    let pending = folder.join("permissions-build.tmp");
    std::fs::write(&pending, identity).context("could not record the permission reset")?;
    std::fs::rename(&pending, &marker).context("could not save the permission reset record")?;
    let mut failures = vec![];
    for service in RESET_SERVICES {
        if let Err(e) = reset(service) {
            failures.push(format!("{service}: {e:#}"));
        }
    }
    if !failures.is_empty() {
        bail!("{}. Remove DeskPincer from the affected Privacy & Security lists and add it again. This reset will not repeat on restart.", failures.join("; "));
    }
    Ok(())
}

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

    fn folder(name: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("deskpincer-permissions-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn replacing_a_build_resets_only_our_two_services_once() {
        let dir = folder("replacement");
        let mut services = vec![];
        reset_for_build(&dir, "build-one", |s| { services.push(s.to_string()); Ok(()) }).unwrap();
        assert_eq!(services, RESET_SERVICES);
        reset_for_build(&dir, "build-one", |_| panic!("a restart must keep the new grants")).unwrap();
        services.clear();
        reset_for_build(&dir, "build-two", |s| { services.push(s.to_string()); Ok(()) }).unwrap();
        assert_eq!(services, RESET_SERVICES);
        reset_for_build(&dir, "build-two", |_| panic!("a normal relaunch must keep the grants")).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_partial_reset_reports_failure_without_repeating_on_restart() {
        let dir = folder("partial");
        let mut services = vec![];
        let error = reset_for_build(&dir, "build-one", |s| {
            // The record must already exist if a reset restarts or kills the app.
            assert_eq!(std::fs::read_to_string(dir.join("permissions-build")).unwrap(), "build-one");
            services.push(s.to_string());
            if s == "Accessibility" { bail!("not allowed") }
            Ok(())
        }).unwrap_err();
        assert_eq!(services, RESET_SERVICES);
        assert!(error.to_string().contains("Accessibility: not allowed"));
        reset_for_build(&dir, "build-one", |_| panic!("must not revoke grants again")).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn no_reset_if_its_record_cannot_be_written() {
        let dir = folder("unwritable");
        std::fs::create_dir(dir.join("permissions-build.tmp")).unwrap();
        assert!(reset_for_build(&dir, "build-one", |_| panic!("must record first")).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn only_a_valid_identity_for_our_app_is_accepted() {
        let hash = "0123456789abcdef0123456789abcdef01234567";
        let description = format!("Executable=/Applications/DeskPincer.app/Contents/MacOS/deskpincer\nIdentifier={BUNDLE_ID}\nCDHash={hash}\nSignature=adhoc\n");
        assert_eq!(build_identity(&description).unwrap(), hash);
        assert!(build_identity(&description.replace(BUNDLE_ID, "another.app")).is_err());
        assert!(build_identity(&description.replace(hash, "short")).is_err());
        assert!(build_identity(&description.replace("CDHash=", "Other=")).is_err());
    }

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
