//! What `update.rs` needs from macOS.

use crate::update::Version;
use anyhow::{ensure, Context, Result};
use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// As in the names of the release files.
pub const PLATFORM: &str = if cfg!(target_arch = "aarch64") { "macos-arm64" } else { "macos-x86_64" };

fn run(program: &str, args: &[&dyn AsRef<std::ffi::OsStr>]) -> Result<String> {
    let out = Command::new(program).args(args.iter().map(|a| a.as_ref())).stdin(Stdio::null()).output()?;
    ensure!(out.status.success(), "{program} failed: {}", String::from_utf8_lossy(&out.stderr).trim());
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// The app we run from.
pub fn installed() -> Result<PathBuf> {
    let exe = std::env::current_exe()?;
    let app = exe.ancestors().nth(3).filter(|a| a.extension().is_some_and(|e| e == "app")).context("not running as an app")?;
    // macOS runs a fresh download from a read-only copy until the user moves it.
    ensure!(!app.to_string_lossy().contains("/AppTranslocation/"), "move DeskPincer to the Applications folder first");
    Ok(app.into())
}

pub fn program(app: &Path) -> PathBuf {
    app.join("Contents/MacOS/deskpincer")
}

pub fn unpack(zip: &Path, into: &Path) -> Result<PathBuf> {
    run("/usr/bin/ditto", &[&"-x", &"-k", &zip, &into])?;
    Ok(into.join("DeskPincer.app"))
}

pub fn copy(from: &Path, to: &Path) -> Result<()> {
    run("/usr/bin/ditto", &[&from, &to]).map(|_| ())
}

/// Whether the app is complete and undamaged.
pub fn check(app: &Path) -> Result<()> {
    run("/usr/bin/codesign", &[&"--verify", &"--deep", &"--strict", &app]).map(|_| ())
}

pub fn version(app: &Path) -> Result<Version> {
    let text = run("/usr/bin/plutil", &[&"-extract", &"CFBundleShortVersionString", &"raw", &app.join("Contents/Info.plist")])?;
    Version::parse(&text).context("the app has no usable version")
}

/// Exchanges two apps in one step, so that there is a whole one in place at every moment.
pub fn swap(a: &Path, b: &Path) -> Result<()> {
    let (a, b) = (CString::new(a.as_os_str().as_bytes())?, CString::new(b.as_os_str().as_bytes())?);
    let done = unsafe { libc::renamex_np(a.as_ptr(), b.as_ptr(), libc::RENAME_SWAP) };
    ensure!(done == 0, "the app could not be replaced: {}", std::io::Error::last_os_error());
    Ok(())
}

pub fn ended(pid: u32) -> bool {
    unsafe { libc::kill(pid as i32, 0) != 0 }
}

/// Starts the app without bringing it to the front.
pub fn open(app: &Path, argument: &str) -> Result<()> {
    run("/usr/bin/open", &[&"-n", &"-g", &app, &"--args", &argument]).map(|_| ())
}
