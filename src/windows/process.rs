//! Finding and starting the providers, and knowing who is on the other end of the socket.

use crate::settings::Settings;
use crate::voice::{self, Download};
use anyhow::{anyhow, bail, Result};
use std::ffi::OsStr;
use std::os::windows::io::{AsRawHandle, AsRawSocket};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
pub use uds_windows::{UnixListener, UnixStream};
use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
use windows::Win32::Networking::WinSock::{WSAIoctl, SOCKET};
use windows::Win32::System::Diagnostics::ToolHelp::*;
use windows::Win32::System::JobObjects::*;
use windows::Win32::System::Threading::{GetProcessTimes, OpenProcess, CREATE_NO_WINDOW, PROCESS_QUERY_LIMITED_INFORMATION};

pub fn settings_folder() -> Result<PathBuf> {
    Ok(PathBuf::from(std::env::var("APPDATA")?).join("DeskPincer"))
}

/// npm installs a `.cmd` file, which cannot take a prompt with line breaks. Use what it starts.
fn behind_shim(folder: &Path, name: &str) -> Option<PathBuf> {
    let package = folder.join("node_modules").join(match name {
        "claude" => "@anthropic-ai/claude-code",
        "codex" => "@openai/codex",
        "gemini" => "@google/gemini-cli",
        "copilot" => "@github/copilot",
        "opencode" => "opencode-ai",
        _ => return None,
    });
    let about: serde_json::Value = serde_json::from_slice(&std::fs::read(package.join("package.json")).ok()?).ok()?;
    let start = about["bin"][name].as_str().or(about["bin"].as_str())?;
    Some(package.join(start)).filter(|p| p.is_file())
}

fn in_folder(folder: &Path, name: &str) -> Option<PathBuf> {
    let exe = folder.join(format!("{name}.exe"));
    if exe.is_file() {
        return Some(exe);
    }
    folder.join(format!("{name}.cmd")).is_file().then(|| behind_shim(folder, name)).flatten()
}

pub fn find_programs(names: &[&str]) -> Vec<Option<PathBuf>> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let home = |var: &str, rest: &str| std::env::var_os(var).map(|h| PathBuf::from(h).join(rest));
    let folders: Vec<_> = std::env::split_paths(&path)
        // An empty or relative entry would mean whatever folder we happen to be in.
        .filter(|p| p.is_absolute())
        .chain(home("USERPROFILE", ".local\\bin"))
        .chain(home("APPDATA", "npm"))
        .collect();
    names.iter().map(|name| folders.iter().find_map(|f| in_folder(f, name))).collect()
}

/// The program to start for a path from the settings.
pub fn behind(path: &Path) -> PathBuf {
    let shim = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("ps1"));
    let name = path.file_stem().and_then(|n| n.to_str()).filter(|_| shim);
    name.zip(path.parent()).and_then(|(name, folder)| behind_shim(folder, name)).unwrap_or_else(|| path.into())
}

pub fn agent_command(program: &Path) -> Command {
    let script = program.extension().is_some_and(|e| ["js", "mjs", "cjs"].iter().any(|s| e.eq_ignore_ascii_case(s)));
    let mut c = Command::new(if script { Path::new("node") } else { program });
    if script {
        c.arg(program);
    }
    c.creation_flags(CREATE_NO_WINDOW.0);
    c
}

/// Holds a process and everything it starts. Windows does not end children along with their
/// parent, so without this a stopped provider could leave helpers behind.
pub struct Leash(Option<HANDLE>);
unsafe impl Send for Leash {}

impl Leash {
    pub fn on(child: &Child) -> Self {
        unsafe {
            let Ok(job) = CreateJobObjectW(None, None) else { return Leash(None) };
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            // Also covers us crashing: Windows closes the handle, which ends the job.
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let set = SetInformationJobObject(job, JobObjectExtendedLimitInformation, &limits as *const _ as *const _, size_of_val(&limits) as u32);
            if set.and_then(|_| AssignProcessToJobObject(job, HANDLE(child.as_raw_handle()))).is_err() {
                let _ = CloseHandle(job);
                return Leash(None);
            }
            Leash(Some(job))
        }
    }

    pub fn end(&self, child: &mut Child) {
        if let Some(job) = self.0 {
            let _ = unsafe { TerminateJobObject(job, 1) };
        }
        let _ = child.kill();
    }
}

impl Drop for Leash {
    fn drop(&mut self) {
        if let Some(job) = self.0 {
            let _ = unsafe { CloseHandle(job) };
        }
    }
}

pub fn peer_pid(stream: &UnixStream) -> Option<u32> {
    const SIO_AF_UNIX_GETPEERPID: u32 = 0x5800_0100;
    let (mut pid, mut len) = (0u32, 0u32);
    let r = unsafe {
        WSAIoctl(SOCKET(stream.as_raw_socket() as usize), SIO_AF_UNIX_GETPEERPID, None, 0, Some(&mut pid as *mut _ as *mut _), 4, &mut len, None, None)
    };
    (r == 0 && pid > 0).then_some(pid)
}

fn started(pid: u32) -> Option<u64> {
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut t = [FILETIME::default(); 4];
        let [a, b, c, d] = &mut t;
        let ok = GetProcessTimes(process, a, b, c, d);
        let _ = CloseHandle(process);
        ok.ok().map(|_| (t[0].dwHighDateTime as u64) << 32 | t[0].dwLowDateTime as u64)
    }
}

pub fn parent(pid: u32) -> Option<u32> {
    let up = unsafe {
        let list = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()?;
        let mut e = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut found = None;
        let mut more = Process32FirstW(list, &mut e).is_ok();
        while more && found.is_none() {
            if e.th32ProcessID == pid {
                found = Some(e.th32ParentProcessID);
            }
            more = Process32NextW(list, &mut e).is_ok();
        }
        let _ = CloseHandle(list);
        found?
    };
    // Windows reuses process numbers, so a "parent" that is younger than its child is a stranger.
    (up != 0 && started(up)? <= started(pid)?).then_some(up)
}

/// One of the programs that come with Windows, without a console window.
fn system(name: &str) -> Command {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
    let mut c = Command::new(PathBuf::from(root).join("System32").join(name));
    c.creation_flags(CREATE_NO_WINDOW.0);
    c
}

pub fn curl() -> Command {
    system("curl.exe")
}

pub fn sha256(path: &Path) -> Result<String> {
    let out = system("certutil.exe").arg("-hashfile").arg(path).arg("SHA256").output()?;
    // The lines around it are in the user's language.
    hash_in(&String::from_utf8_lossy(&out.stdout)).ok_or_else(|| anyhow!("Windows could not check the download."))
}

fn hash_in(text: &str) -> Option<String> {
    text.lines().map(|l| l.replace(' ', "").trim().to_lowercase()).find(|l| l.len() == 64 && l.chars().all(|c| c.is_ascii_hexdigit()))
}

/// The official build of whisper.cpp. Its version is part of the folder's name, so a newer one replaces it.
const WHISPER: Download = if cfg!(target_arch = "aarch64") {
    Download {
        url: "https://github.com/ggml-org/whisper.cpp/releases/download/b5907/whisper-bin-win-cpu-arm64.zip",
        bytes: 4_379_517,
        sha256: "4e522946827dcbc517d3cd7ee8d6cfe760e8143076924ac8513622694aa3ccfd",
    }
} else {
    Download {
        url: "https://github.com/ggml-org/whisper.cpp/releases/download/b5907/whisper-bin-x64.zip",
        bytes: 9_168_428,
        sha256: "ecca07b277d943e9b9f4712856a144b857271a6b333104e511e1988e80db582b",
    }
};
pub const WHISPER_HELP: &str = "It needs the Microsoft Visual C++ Redistributable, which you can get from aka.ms/vs/17/release/vc_redist.x64.exe (vc_redist.arm64.exe on ARM).";

fn whisper_folder() -> Result<PathBuf> {
    Ok(voice::folder()?.join("whisper-b5907"))
}

pub fn find_whisper(settings: &Settings) -> Result<PathBuf> {
    let own = whisper_folder()?.join("Release").join("whisper-server.exe");
    settings.whisper_path.clone().into_iter().chain([own]).find(|p| p.is_file()).ok_or_else(|| {
        anyhow!("To speak instead of typing, right-click the DeskPincer icon and choose a model under Voice. It downloads once and then runs on this PC.")
    })
}

pub fn install_whisper(progress: impl Fn(u64)) -> Result<()> {
    let folder = whisper_folder()?;
    let (zip, new) = (folder.with_extension("zip"), folder.with_extension("new"));
    voice::fetch(&WHISPER, &zip, &progress)?;
    let _ = std::fs::remove_dir_all(&new);
    std::fs::create_dir_all(&new)?;
    let done = system("tar.exe").arg("-xf").arg(&zip).arg("-C").arg(&new).stdout(Stdio::null()).stderr(Stdio::null()).status()?;
    let _ = std::fs::remove_file(&zip);
    if !done.success() {
        bail!("The speech engine could not be unpacked. Choose the model again to retry.");
    }
    // Only a complete folder gets the final name.
    let _ = std::fs::remove_dir_all(&folder);
    Ok(std::fs::rename(new, folder)?)
}

/// A program that runs for as long as this value lives.
pub struct Helper(Child, Leash);

impl Helper {
    pub fn start<'a>(program: &Path, args: impl Iterator<Item = &'a OsStr>) -> Result<Self> {
        let mut c = Command::new(program);
        c.args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).creation_flags(CREATE_NO_WINDOW.0);
        if let Some(folder) = program.parent() {
            c.current_dir(folder);
        }
        let child = c.spawn()?;
        let leash = Leash::on(&child);
        Ok(Helper(child, leash))
    }

    pub fn running(&mut self) -> bool {
        matches!(self.0.try_wait(), Ok(None))
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        self.1.end(&mut self.0);
        let _ = self.0.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_socket_names_its_peer() {
        let path = std::env::temp_dir().join(format!("deskpincer-test-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).unwrap();
        let _client = UnixStream::connect(&path).unwrap();
        let (server, _) = listener.accept().unwrap();
        assert_eq!(peer_pid(&server), Some(std::process::id()));
        std::fs::remove_file(&path).unwrap();
        assert!(UnixStream::connect(&path).is_err());
    }

    #[test]
    fn hashes_are_found_in_any_language() {
        let hash = "ecca07b277d943e9b9f4712856a144b857271a6b333104e511e1988e80db582b";
        assert_eq!(hash_in(&format!("SHA256-Hash von a.zip:\r\n{hash}\r\nCertUtil: fertig.\r\n")).as_deref(), Some(hash));
        assert_eq!(hash_in("CertUtil: error"), None);
        let file = std::env::temp_dir().join(format!("deskpincer-hash-{}", std::process::id()));
        std::fs::write(&file, "abc").unwrap();
        assert_eq!(sha256(&file).unwrap(), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        std::fs::remove_file(&file).unwrap();
    }

    #[test]
    fn the_leash_ends_grandchildren() {
        let mut child = Command::new("cmd").args(["/c", "ping -n 30 127.0.0.1 >nul"]).creation_flags(CREATE_NO_WINDOW.0).spawn().unwrap();
        let leash = Leash::on(&child);
        let below = |pid| unsafe {
            let list = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).unwrap();
            let mut e = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
            let mut n = 0;
            let mut more = Process32FirstW(list, &mut e).is_ok();
            while more {
                n += (e.th32ParentProcessID == pid) as u32;
                more = Process32NextW(list, &mut e).is_ok();
            }
            let _ = CloseHandle(list);
            n
        };
        let end = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while below(child.id()) == 0 && std::time::Instant::now() < end {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(below(child.id()) > 0);
        leash.end(&mut child);
        child.wait().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert_eq!(below(child.id()), 0);
    }
}
