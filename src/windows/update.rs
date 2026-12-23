//! What `update.rs` needs from Windows. Releases have a signed zip for it, but installing one
//! is not written yet, so `installed` turns updates off and nothing else here is reached. Windows
//! cannot exchange two folders in one step, but it can rename a running program, which is enough
//! for `swap`.

use crate::update::Version;
use anyhow::{bail, Result};
use std::path::{Path, PathBuf};

pub const PLATFORM: &str = if cfg!(target_arch = "aarch64") { "windows-arm64" } else { "windows-x86_64" };
const NOT_YET: &str = "automatic updates are not available on Windows yet";

pub fn installed() -> Result<PathBuf> {
    bail!(NOT_YET)
}

pub fn program(app: &Path) -> PathBuf {
    app.join("deskpincer.exe")
}

pub fn unpack(_zip: &Path, _into: &Path) -> Result<PathBuf> {
    bail!(NOT_YET)
}

pub fn copy(_from: &Path, _to: &Path) -> Result<()> {
    bail!(NOT_YET)
}

pub fn check(_app: &Path) -> Result<()> {
    bail!(NOT_YET)
}

pub fn version(_app: &Path) -> Result<Version> {
    bail!(NOT_YET)
}

pub fn swap(_a: &Path, _b: &Path) -> Result<()> {
    bail!(NOT_YET)
}

pub fn ended(_pid: u32) -> bool {
    false
}

pub fn open(_app: &Path, _argument: &str) -> Result<()> {
    bail!(NOT_YET)
}
