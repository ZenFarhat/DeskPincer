//! Keeps the app up to date from its GitHub releases.
//!
//! A release counts only if its zip is signed with the key whose public half is built in here, so
//! control over the GitHub release alone is not enough to get code onto a user's computer.
//! What differs between systems (unpacking, swapping, opening) is in `macos/` and `windows/`.

use crate::platform::update as system;
use crate::settings::Settings;
use crate::talk::Panel;
use crate::ui::{on_ui, Ui};
use crate::{apps, mcp, process};
use anyhow::{bail, ensure, Context, Result};
use base64::Engine;
use ed25519_dalek::{Signature, VerifyingKey};
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::Ordering::SeqCst;
use std::sync::mpsc::channel;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

const REPOSITORY: &str = "zen-builds/DeskPincer";
const PUBLIC_KEY: &str = include_str!("../scripts/update-public-key.pem");

/// Leaves the start of the app alone, and an update that is just being finished.
const FIRST: Duration = Duration::from_secs(15);
const EVERY: Duration = Duration::from_secs(6 * 60 * 60);
/// How long the app must be at rest before it restarts: without a conversation, and with one,
/// which the restart forgets.
const REST: Duration = Duration::from_secs(60);
const LONG_REST: Duration = Duration::from_secs(30 * 60);
const LARGEST: u64 = 300_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(u64, u64, u64);

impl Version {
    /// Three plain numbers. Anything else, such as a beta, is not for automatic updates.
    pub fn parse(text: &str) -> Option<Self> {
        let mut parts = text.split('.').map(|p| p.bytes().all(|b| b.is_ascii_digit()).then(|| p.parse().ok()).flatten());
        let version = Version(parts.next()??, parts.next()??, parts.next()??);
        parts.next().is_none().then_some(version)
    }

    pub fn current() -> Self {
        Self::parse(env!("CARGO_PKG_VERSION")).expect("Cargo.toml has a version of three numbers")
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

/// The version in a release's tag, if it is newer than `current`.
fn newer(tag: &str, current: Version) -> Option<Version> {
    tag.strip_prefix('v').and_then(Version::parse).filter(|v| *v > current)
}

/// Reads an ed25519 public key as `openssl pkey -pubout` writes it.
fn public_key(pem: &str) -> Result<VerifyingKey> {
    // What comes before the 32 bytes of every such key: "this is ed25519".
    const HEADER: [u8; 12] = [0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00];
    let body = pem.trim().strip_prefix("-----BEGIN PUBLIC KEY-----").and_then(|p| p.strip_suffix("-----END PUBLIC KEY-----"));
    let der = base64::engine::general_purpose::STANDARD.decode(body.context("no update key is built in")?.trim())?;
    let key = der.strip_prefix(&HEADER).context("the update key is not an ed25519 key")?;
    Ok(VerifyingKey::from_bytes(key.try_into()?)?)
}

fn verify(key: &VerifyingKey, data: &[u8], signature: &[u8]) -> Result<()> {
    let signature = Signature::from_slice(signature).context("the signature is malformed")?;
    key.verify_strict(data, &signature).context("the signature does not match")
}

/// A new folder only this user can read, gone when dropped.
struct Temporary(PathBuf);

impl Temporary {
    fn new() -> Result<Self> {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_nanos();
        let dir = std::env::temp_dir().join(format!("deskpincer-update-{}-{nanos}", std::process::id()));
        #[cfg_attr(windows, allow(unused_mut))]
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        // Fails if it exists, so nobody can have prepared it.
        builder.create(&dir)?;
        Ok(Temporary(dir))
    }
}

impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn curl(url: &str, largest: u64) -> Command {
    let mut c = process::curl();
    c.args(["-sfL", "--proto", "=https", "--proto-redir", "=https", "--retry", "2", "--connect-timeout", "20", "--max-time", "900"])
        .args(["--max-filesize", &largest.to_string()])
        .arg(url)
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    c
}

fn download(url: &str, to: &Path, largest: u64) -> Result<Vec<u8>> {
    let status = curl(url, largest).arg("-o").arg(to).stdout(Stdio::null()).status()?;
    ensure!(status.success(), "could not download {url}");
    Ok(std::fs::read(to)?)
}

fn latest_tag() -> Result<String> {
    let url = format!("https://api.github.com/repos/{REPOSITORY}/releases/latest");
    let out = curl(&url, 5_000_000).args(["-H", "Accept: application/vnd.github+json"]).output()?;
    ensure!(out.status.success(), "GitHub did not name a latest release");
    let release: serde_json::Value = serde_json::from_slice(&out.stdout)?;
    Ok(release["tag_name"].as_str().context("the release has no tag")?.to_string())
}

/// A version that did not start here before. Trying it again would only fail again.
fn refused_file() -> Result<PathBuf> {
    Ok(Settings::folder()?.join("update-failed.txt"))
}

fn refused(version: Version) -> bool {
    refused_file().and_then(|f| Ok(std::fs::read_to_string(f)?)).is_ok_and(|t| t.trim() == version.to_string())
}

#[derive(Clone, Copy, PartialEq)]
enum Stage {
    Idle,
    /// Looking, downloading or checking.
    Working,
    /// Next to the app, waiting for a good moment to restart.
    Ready(Version),
}

/// The one update that can go on at a time, whoever began it.
struct Progress {
    stage: Stage,
    /// Whether it may restart the app by itself, see `Settings::auto_update`.
    automatic: bool,
    /// The user asked for an update and has not heard how it went.
    asked: bool,
    /// The user wants the restart without the usual wait.
    now: bool,
}

static PROGRESS: Mutex<Progress> = Mutex::new(Progress { stage: Stage::Idle, automatic: false, asked: false, now: false });

fn progress() -> MutexGuard<'static, Progress> {
    PROGRESS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Moves on, and tells the user if they are waiting to hear.
fn reach(stage: Stage, news: String) {
    let asked = {
        let mut p = progress();
        p.stage = stage;
        p.now = false;
        std::mem::take(&mut p.asked)
    };
    if asked {
        on_ui(move |ui| ui.say(news));
    }
}

/// What the menu item for `check` says.
pub fn menu_title() -> String {
    match progress().stage {
        Stage::Idle => "Check for Updates…".into(),
        Stage::Working => "Checking for Updates…".into(),
        Stage::Ready(version) => format!("Restart to Update to {version}"),
    }
}

/// The user chose the menu item: looks for an update, or restarts into the one that is ready.
pub fn check(ui: &Ui) {
    let before = {
        let mut p = progress();
        p.asked = true;
        let before = p.stage;
        match before {
            Stage::Idle => p.stage = Stage::Working,
            Stage::Working => {}
            Stage::Ready(_) => p.now = true,
        }
        before
    };
    if let Stage::Ready(version) = before {
        return ui.say(format!("Restarting to update to {version} as soon as I have nothing to do."));
    }
    ui.say("Looking for updates…".into());
    if before == Stage::Idle {
        std::thread::spawn(run);
    }
}

/// Checks now and then for as long as the app runs.
pub fn start() {
    // A build from `cargo run` is not an installed app.
    if cfg!(debug_assertions) {
        return;
    }
    progress().automatic = true;
    std::thread::spawn(|| {
        std::thread::sleep(FIRST);
        loop {
            let free = {
                let mut p = progress();
                let free = p.stage == Stage::Idle;
                if free {
                    p.stage = Stage::Working;
                }
                free
            };
            if free {
                run();
            }
            std::thread::sleep(EVERY);
        }
    });
}

/// Only for whoever moved the stage from `Idle` to `Working`.
fn run() {
    let news = update().unwrap_or_else(|e| {
        eprintln!("deskpincer: no update: {e:#}");
        format!("The update did not work: {e:#}.")
    });
    reach(Stage::Idle, news);
}

fn installed() -> Result<PathBuf> {
    ensure!(!cfg!(debug_assertions), "this is a development build");
    system::installed()
}

/// Returns what to tell the user if they asked.
fn update() -> Result<String> {
    let app = match installed() {
        // Nobody would hear of a new version, so there is no need to ask GitHub.
        Err(e) if !progress().asked => return Err(e),
        app => app,
    };
    let tag = latest_tag()?;
    let Some(version) = newer(&tag, Version::current()) else {
        return Ok(format!("You have the latest version, {}.", Version::current()));
    };
    let page = format!("https://github.com/{REPOSITORY}/releases/tag/{tag}");
    if refused(version) {
        return Ok(format!("Version {version} did not start on this computer before, so I am skipping it. It is at {page}"));
    }
    let app = match app {
        Ok(app) => app,
        Err(why) => {
            // A browser in front would get in the way of the work.
            let opened = !ask(|ui| ui.control().busy.load(SeqCst))? && apps::open_url(&page).is_ok();
            let place = if opened { "I opened its download page.".into() } else { format!("You can download it from {page}") };
            return Ok(format!("Version {version} is out, but I cannot install it myself: {why}. {place}"));
        }
    };
    if progress().asked {
        on_ui(move |ui| ui.say(format!("Downloading version {version}…")));
    }

    let key = public_key(PUBLIC_KEY)?;
    let folder = Temporary::new()?;
    let name = format!("DeskPincer-{tag}-{}.zip", system::PLATFORM);
    let url = format!("https://github.com/{REPOSITORY}/releases/download/{tag}/{name}");
    let zip = folder.0.join("update.zip");
    let signature = download(&format!("{url}.sig"), &folder.0.join("update.sig"), 1000)?;
    let data = download(&url, &zip, LARGEST)?;
    // Before anything else touches the zip.
    verify(&key, &data, &signature)?;
    drop(data);
    let new = system::unpack(&zip, &folder.0.join("app"))?;
    let staged = prepare(&new, &app, version)?;
    drop(folder);
    let itself = if progress().automatic { " Otherwise I do it when you have not needed me for a while." } else { "" };
    reach(Stage::Ready(version), format!("Version {version} is ready. Choose “Restart to Update” in the menu to install it now, which forgets this conversation.{itself}"));
    let done = install_at_rest(&app, &staged, version);
    if done.is_err() {
        clear(&staged);
    }
    done.map(|_| format!("Restarting with version {version}."))
}

/// Next to the app, because only a move within one disk is instant.
fn staged_for(app: &Path) -> Result<PathBuf> {
    let (parent, name) = (app.parent().context("the app has no folder")?, app.file_name().context("the app has no name")?);
    Ok(parent.join(".DeskPincer-update").join(name))
}

fn clear(staged: &Path) {
    if let Some(folder) = staged.parent() {
        let _ = std::fs::remove_dir_all(folder);
    }
}

/// Puts a checked copy of the new app next to the installed one.
fn prepare(new: &Path, app: &Path, version: Version) -> Result<PathBuf> {
    let staged = staged_for(app)?;
    // What an update left behind that was cut short.
    clear(&staged);
    let ready = (|| {
        std::fs::create_dir(staged.parent().unwrap()).context("the app's folder cannot be changed")?;
        system::copy(new, &staged)?;
        system::check(&staged)?;
        // The signature covers this number. Without it, an old release could pose as a new one.
        ensure!(system::version(&staged)? == version, "the release holds another version than its tag says");
        starts(&staged, version)
    })();
    if ready.is_err() {
        clear(&staged);
    }
    ready.map(|_| staged)
}

/// Whether the new program runs on this computer at all.
fn starts(app: &Path, version: Version) -> Result<()> {
    let mut child = Command::new(system::program(app)).arg("version").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
    if !within(Duration::from_secs(20), || !matches!(child.try_wait(), Ok(None))) {
        let _ = child.kill();
        let _ = child.wait();
        bail!("the new version hangs");
    }
    let out = child.wait_with_output()?;
    ensure!(out.status.success() && String::from_utf8_lossy(&out.stdout).trim() == version.to_string(), "the new version does not run");
    Ok(())
}

fn within(time: Duration, done: impl FnMut() -> bool) -> bool {
    let (end, mut done) = (Instant::now() + time, done);
    loop {
        if done() {
            return true;
        }
        if Instant::now() > end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// How the panel looks while nothing would be lost by a restart, except perhaps the conversation.
#[derive(Clone, Copy, PartialEq)]
pub struct Rest {
    pub conversation: bool,
    pub visible: bool,
}

/// Starts the argument of a copy that takes over after a permission was granted. The number of the
/// process it takes over from follows.
pub const GRANTED: &str = "--granted=";

/// Waits for the process this one takes over from, if any. Two copies cannot run at once.
pub fn wait_for_predecessor(argument: Option<&str>) {
    if let Some(pid) = argument.and_then(|a| a.strip_prefix(GRANTED)).and_then(|p| p.parse().ok()) {
        within(Duration::from_secs(20), || system::ended(pid));
    }
}

/// How the panel opens.
#[derive(Clone, Copy, PartialEq)]
pub enum Opening {
    /// Ready to type in.
    Focused,
    /// After a restart of our own, without taking the keyboard from anyone.
    Visible,
    Hidden,
}

impl Opening {
    pub fn from_argument(argument: Option<&str>) -> Self {
        match argument {
            Some("--updated-visible") => Opening::Visible,
            Some(a) if a.starts_with(GRANTED) => Opening::Visible,
            Some("--updated-hidden") => Opening::Hidden,
            _ => Opening::Focused,
        }
    }
}

/// Asks the UI's thread something.
fn ask<T: Send + 'static>(f: impl FnOnce(&Ui) -> T + Send + 'static) -> Result<T> {
    let (tx, rx) = channel();
    on_ui(move |ui| {
        let _ = tx.send(f(ui));
    });
    Ok(rx.recv()?)
}

fn install_at_rest(app: &Path, staged: &Path, version: Version) -> Result<()> {
    let mut since = Instant::now();
    loop {
        within(Duration::from_secs(5), || progress().now);
        let (automatic, now) = {
            let p = progress();
            (p.automatic, p.now)
        };
        if !automatic && !now {
            continue;
        }
        let Some(rest) = ask(move |ui| ui.rest(now))? else {
            since = Instant::now();
            // With `now`, the wait above is over at once.
            std::thread::sleep(Duration::from_millis(500));
            continue;
        };
        if !now && since.elapsed() < if rest.conversation { LONG_REST } else { REST } {
            continue;
        }
        let (app, staged) = (app.to_path_buf(), staged.to_path_buf());
        // On the UI's thread, so that no work can begin between the last look and the end.
        let installed = ask(move |ui| {
            let rest = ui.rest(now)?;
            let done = install(&app, &staged, version, rest.visible);
            if done.is_ok() {
                ui.quit();
            }
            Some(done)
        })?;
        match installed {
            Some(done) => return done,
            None => since = Instant::now(),
        }
    }
}

/// Swaps the apps and leaves the rest to the old one, which is then at `staged`.
fn install(app: &Path, staged: &Path, version: Version, visible: bool) -> Result<()> {
    // The user may have replaced it by hand while we waited.
    ensure!(system::version(app)? == Version::current(), "the installed app has changed");
    system::swap(app, staged)?;
    let opening = if visible { "--updated-visible" } else { "--updated-hidden" };
    let mut finish = Command::new(system::program(staged));
    finish.arg("finish-update").arg(std::process::id().to_string()).arg(app).args([&version.to_string(), opening]);
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut finish, 0);
    if let Err(e) = finish.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
        system::swap(app, staged)?;
        return Err(e.into());
    }
    Ok(())
}

/// The `finish-update` subcommand: the old app sees the new one start, or takes its place back.
pub fn finish(args: &[String]) -> Result<()> {
    let [pid, app, version, opening] = args else { bail!("finish-update is only for DeskPincer itself") };
    let (pid, app) = (pid.parse()?, Path::new(app));
    let staged = staged_for(app)?;
    if !within(Duration::from_secs(60), || system::ended(pid)) {
        // It goes on running, so it gets its files back.
        system::swap(app, &staged)?;
        clear(&staged);
        bail!("the old version did not quit");
    }
    let socket = mcp::socket_path();
    let answers = || mcp::already_running(&socket);
    let healthy = || {
        within(Duration::from_secs(30), answers) && {
            std::thread::sleep(Duration::from_secs(3));
            answers()
        }
    };
    if !settle(app, &staged, || system::open(app, opening), healthy)? {
        let _ = refused_file().and_then(|f| Ok(std::fs::write(f, version)?));
        system::open(app, opening)?;
    }
    Ok(())
}

/// Starts the new app. Returns false if that failed and the old one is back in its place.
fn settle(app: &Path, staged: &Path, start: impl Fn() -> Result<()>, healthy: impl Fn() -> bool) -> Result<bool> {
    let good = start().is_ok() && healthy();
    if !good {
        system::swap(app, staged)?;
    }
    clear(staged);
    Ok(good)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Published examples from RFC 8032, section 7.1 (tests 2 and 3): public keys, messages and signatures.
    const KEY: &str = "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c";
    const MESSAGE: &str = "72";
    const SIGNATURE: &str = "92a009a9f0d4cab8720e820b5f642540a2b27b5416503f8fb3762223ebdb69da085ac1e43e15996e458f3613d0f11d8c387b2eaeb4302aeeb00d291612bb0c00";
    const OTHER_KEY: &str = "fc51cd8e6218a1a38da47ed00230f0580816ed13ba3303ac5deb911548908025";
    const OTHER_MESSAGE: &str = "af82";
    const OTHER_SIGNATURE: &str = "6291d657deec24024827e69c3abe01a30ce548a284743a445e3680d7db5ac3ac18ff9b538d16f290ae67f760984dc6594a7c15e9716ed28dc027beceea1ec40a";

    fn hex(text: &str) -> Vec<u8> {
        (0..text.len()).step_by(2).map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap()).collect()
    }

    fn pem(key: &str) -> String {
        let der = hex(&format!("302a300506032b6570032100{key}"));
        format!("-----BEGIN PUBLIC KEY-----\n{}\n-----END PUBLIC KEY-----\n", base64::engine::general_purpose::STANDARD.encode(der))
    }

    #[test]
    fn versions_compare_as_numbers() {
        let v = |t| Version::parse(t).unwrap();
        assert!(v("0.10.0") > v("0.9.9") && v("1.0.0") > v("0.99.99") && v("0.1.10") > v("0.1.9"));
        assert_eq!(v("1.2.3").to_string(), "1.2.3");
        for bad in ["", "1", "1.2", "1.2.3.4", "1.2.x", "1..3", "+1.2.3", "1.2.3-beta", " 1.2.3", "1.2.99999999999999999999"] {
            assert_eq!(Version::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn only_newer_releases_count() {
        let current = Version(0, 2, 0);
        assert_eq!(newer("v0.2.1", current), Some(Version(0, 2, 1)));
        for tag in ["v0.2.0", "v0.1.9", "0.3.0", "v0.3.0-beta", "v0.3.0/../x", "latest"] {
            assert_eq!(newer(tag, current), None, "{tag}");
        }
        Version::current();
    }

    #[test]
    fn only_the_right_signature_is_accepted() {
        let (key, message, signature) = (public_key(&pem(KEY)).unwrap(), hex(MESSAGE), hex(SIGNATURE));
        verify(&key, &message, &signature).unwrap();
        let other = public_key(&pem(OTHER_KEY)).unwrap();
        verify(&other, &hex(OTHER_MESSAGE), &hex(OTHER_SIGNATURE)).unwrap();

        assert!(verify(&key, b"s", &signature).is_err(), "changed data");
        assert!(verify(&key, b"", &signature).is_err(), "no data");
        assert!(verify(&other, &message, &signature).is_err(), "another key");
        assert!(verify(&key, &message, &hex(OTHER_SIGNATURE)).is_err(), "another signature");
        for i in [0, 31, 32, 63] {
            let mut changed = signature.clone();
            changed[i] ^= 1;
            assert!(verify(&key, &message, &changed).is_err(), "byte {i}");
        }
        assert!(verify(&key, &message, &signature[..63]).is_err(), "cut short");
        assert!(verify(&key, &message, &[]).is_err(), "empty");
    }

    #[test]
    fn keys_that_are_not_ed25519_are_refused() {
        for bad in ["", "No update key yet.", "-----BEGIN PUBLIC KEY-----\n-----END PUBLIC KEY-----", &pem(&KEY[2..]), &pem(KEY).replace("MCow", "MCox")] {
            assert!(public_key(bad).is_err(), "{bad}");
        }
        // The one in the repository is either still missing or a real one, but never a broken one.
        assert!(!PUBLIC_KEY.contains("BEGIN") || public_key(PUBLIC_KEY).is_ok());
        assert!(!PUBLIC_KEY.contains("PRIVATE"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_old_app_returns_if_the_new_one_does_not_start() {
        let folder = Temporary::new().unwrap();
        let app = folder.0.join("DeskPincer.app");
        let staged = staged_for(&app).unwrap();
        let set_up = || {
            let _ = std::fs::remove_dir_all(&app);
            for (dir, text) in [(&app, "new"), (&staged, "old")] {
                std::fs::create_dir_all(dir).unwrap();
                std::fs::write(dir.join("which"), text).unwrap();
            }
        };
        let which = || std::fs::read_to_string(app.join("which")).unwrap();
        for (starts, healthy) in [(true, true), (true, false), (false, true)] {
            set_up();
            let start = || if starts { Ok(()) } else { bail!("no") };
            assert_eq!(settle(&app, &staged, start, || healthy).unwrap(), starts && healthy);
            assert_eq!(which(), if starts && healthy { "new" } else { "old" });
            assert!(!staged.parent().unwrap().exists());
        }
        // A swap that cannot happen changes nothing.
        assert!(system::swap(&app, &staged).is_err());
        assert_eq!(which(), "old");
    }

    /// Everything between the signature and the restart, on a real bundle of this version:
    /// UPDATE_ZIP=… cargo test -- --ignored a_real_zip
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore]
    fn a_real_zip_is_staged_and_swapped() {
        let folder = Temporary::new().unwrap();
        let new = system::unpack(Path::new(&std::env::var("UPDATE_ZIP").unwrap()), &folder.0.join("app")).unwrap();
        let app = folder.0.join("Applications/DeskPincer.app");
        std::fs::create_dir_all(&app).unwrap();
        std::fs::write(app.join("old"), "").unwrap();
        let untouched = || app.join("old").exists() && !staged_for(&app).unwrap().parent().unwrap().exists();

        assert!(prepare(&new, &app, Version(999, 0, 0)).is_err(), "another version than the tag says");
        assert!(untouched());
        let program = system::program(&new);
        let good = std::fs::read(&program).unwrap();
        let mut bad = good.clone();
        bad[good.len() / 2] ^= 1;
        std::fs::write(&program, bad).unwrap();
        assert!(prepare(&new, &app, Version::current()).is_err(), "a damaged program");
        assert!(untouched());
        std::fs::write(&program, good).unwrap();

        let staged = prepare(&new, &app, Version::current()).unwrap();
        system::swap(&app, &staged).unwrap();
        assert!(staged.join("old").exists());
        system::check(&app).unwrap();
        starts(&app, Version::current()).unwrap();
    }
}
