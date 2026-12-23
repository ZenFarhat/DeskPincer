//! Finding and starting the providers, and knowing who is on the other end of the socket.

use crate::settings::Settings;
use anyhow::{anyhow, Result};
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
pub use std::os::unix::net::{UnixListener, UnixStream};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

pub fn settings_folder() -> Result<PathBuf> {
    Ok(PathBuf::from(std::env::var("HOME")?).join("Library/Application Support/DeskPincer"))
}

/// Finds programs the way the user's own shell does, since apps do not inherit its PATH.
pub fn find_programs(names: &[&str]) -> Vec<Option<PathBuf>> {
    let script = format!("echo; for p in {}; do echo \"AT_$p=$(whence -p $p)\"; done", names.join(" "));
    let out = Command::new("/bin/zsh").args(["-lic", &script]).stdin(Stdio::null()).stderr(Stdio::null()).output();
    let text = out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    let home = PathBuf::from(std::env::var("HOME").unwrap_or_default());
    let folders = [home.join(".local/bin"), "/opt/homebrew/bin".into(), "/usr/local/bin".into(), home.join(".opencode/bin")];
    names
        .iter()
        .map(|name| {
            let at = format!("AT_{name}=");
            let told = text.lines().find_map(|l| l.strip_prefix(&at)).filter(|p| p.starts_with('/')).map(PathBuf::from);
            told.or_else(|| folders.iter().map(|f| f.join(name)).find(|p| p.is_file()))
        })
        .collect()
}

/// The program to start for a path from the settings.
pub fn behind(path: &Path) -> PathBuf {
    path.into()
}

pub fn agent_command(program: &Path) -> Command {
    let mut c = Command::new(program);
    // It may be a script that needs the `node` next to it.
    let beside = program.parent().map(|p| p.display().to_string()).unwrap_or_default();
    let path = std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".into());
    c.env("PATH", format!("{beside}:{path}"));
    // Some are launchers for the real program, so they are ended as a group.
    c.process_group(0);
    c
}

/// Ends a process we started, along with everything in its group.
pub struct Leash;

impl Leash {
    pub fn on(_: &Child) -> Self {
        Leash
    }

    pub fn end(&self, child: &mut Child) {
        // Once it has been waited for, its number may belong to someone else.
        if let Ok(None) = child.try_wait() {
            unsafe { libc::killpg(child.id() as libc::pid_t, libc::SIGKILL) };
        }
        let _ = child.kill();
    }
}

pub fn peer_pid(stream: &UnixStream) -> Option<u32> {
    let mut pid: libc::pid_t = 0;
    let mut len = std::mem::size_of_val(&pid) as libc::socklen_t;
    let ok = unsafe { libc::getsockopt(stream.as_raw_fd(), libc::SOL_LOCAL, libc::LOCAL_PEERPID, &mut pid as *mut _ as *mut _, &mut len) };
    (ok == 0 && pid > 0).then_some(pid as u32)
}

pub fn parent(pid: u32) -> Option<u32> {
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of_val(&info) as i32;
    let got = unsafe { libc::proc_pidinfo(pid as i32, libc::PROC_PIDTBSDINFO, 0, &mut info as *mut _ as *mut _, size) };
    // Process 1 adopts orphans, so it says nothing about who started them.
    (got == size && info.pbi_ppid > 1).then_some(info.pbi_ppid)
}

pub fn curl() -> Command {
    Command::new("/usr/bin/curl")
}

pub fn sha256(path: &Path) -> Result<String> {
    let out = Command::new("/usr/bin/shasum").args(["-a", "256"]).arg(path).output()?;
    Ok(String::from_utf8_lossy(&out.stdout).split_whitespace().next().unwrap_or_default().to_string())
}

pub const WHISPER_HELP: &str = "Try “brew upgrade whisper-cpp” in Terminal.";

pub fn find_whisper(settings: &Settings) -> Result<PathBuf> {
    settings
        .whisper_path
        .clone()
        .into_iter()
        .chain(["/opt/homebrew/bin/whisper-server".into(), "/usr/local/bin/whisper-server".into()])
        .find(|p| p.exists())
        .ok_or_else(|| anyhow!("Voice needs whisper.cpp. Run “brew install whisper-cpp” in Terminal, then try again."))
}

/// Homebrew does this here.
pub fn install_whisper(_: impl Fn(u64)) -> Result<()> {
    Ok(())
}

/// A program that runs for as long as this value lives.
pub struct Helper(Child);

impl Helper {
    pub fn start<'a>(program: &Path, args: impl Iterator<Item = &'a OsStr>) -> Result<Self> {
        // The shell ends the program when our end of its input closes, so it never outlives us, even after a crash.
        let mut c = Command::new("/bin/sh");
        c.args(["-c", "\"$@\" & helper=$!; read -r _; kill $helper", "sh"]).arg(program).args(args);
        Ok(Helper(c.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()?))
    }

    pub fn running(&mut self) -> bool {
        matches!(self.0.try_wait(), Ok(None))
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        drop(self.0.stdin.take());
        let _ = self.0.wait();
    }
}
