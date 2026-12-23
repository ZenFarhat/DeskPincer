//! The AI programs DeskPincer can work with, and which of them are installed.
//!
//! Each one is the user's own copy, signed in by the user. One belongs here only if it can be held to
//! DeskPincer's three tools, see `wire.rs`.

use crate::process::{agent_command, find_programs};
use crate::settings::Settings;
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Provider {
    Claude,
    Codex,
    Gemini,
    Copilot,
    OpenCode,
}

use Provider::*;

/// In the order of the menu, which is also the order of preference until the user picks one.
pub const ALL: [Provider; 5] = [Claude, Codex, Gemini, Copilot, OpenCode];

impl Provider {
    /// The name in the settings file, which is also the name of the program.
    pub fn id(self) -> &'static str {
        match self {
            Claude => "claude",
            Codex => "codex",
            Gemini => "gemini",
            Copilot => "copilot",
            OpenCode => "opencode",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Claude => "Claude Code",
            Codex => "Codex",
            Gemini => "Gemini CLI",
            Copilot => "GitHub Copilot CLI",
            OpenCode => "OpenCode",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        ALL.into_iter().find(|p| p.id() == id)
    }

    fn site(self) -> &'static str {
        match self {
            Claude => "claude.com/claude-code",
            Codex => "developers.openai.com/codex",
            Gemini => "geminicli.com",
            Copilot => "github.com/features/copilot/cli",
            OpenCode => "opencode.ai",
        }
    }

    fn sign_in_command(self) -> &'static str {
        match self {
            Codex => "codex login",
            Copilot => "copilot login",
            OpenCode => "opencode auth login",
            _ => self.id(),
        }
    }

    pub fn missing(self) -> String {
        let terminal = if cfg!(windows) { "a terminal" } else { "Terminal" };
        format!("{} is not installed. Get it from {}, then sign in by running “{}” in {terminal}.", self.name(), self.site(), self.sign_in_command())
    }

    pub fn sign_in(self) -> String {
        let terminal = if cfg!(windows) { "a terminal" } else { "Terminal" };
        format!("{} is not signed in. Run “{}” in {terminal}, sign in, then try again.", self.name(), self.sign_in_command())
    }

    /// What `--version` says, for names that other programs use too: AWS also has a `copilot`.
    fn signature(self) -> Option<&'static str> {
        match self {
            Codex => Some("codex"),
            Copilot => Some("GitHub Copilot"),
            // These print only a number. They give their name when they start, see `wire.rs`.
            _ => None,
        }
    }

    fn is_really(self, program: &Path) -> bool {
        static KNOWN: Mutex<Option<HashMap<PathBuf, bool>>> = Mutex::new(None);
        let Some(signature) = self.signature() else { return true };
        if let Some(known) = KNOWN.lock().unwrap().as_ref().and_then(|k| k.get(program)) {
            return *known;
        }
        // No answer in time says nothing about the next try, so it is not remembered.
        let Some(version) = version(program) else { return false };
        let real = version.contains(signature);
        KNOWN.lock().unwrap().get_or_insert_default().insert(program.into(), real);
        real
    }
}

fn version(program: &Path) -> Option<String> {
    let mut child = agent_command(program).arg("--version").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let end = Instant::now() + Duration::from_secs(8);
    while child.try_wait().ok()?.is_none() {
        if Instant::now() > end {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let mut text = String::new();
    child.stdout.take()?.take(4096).read_to_string(&mut text).ok()?;
    Some(text)
}

pub type Found = Vec<(Provider, Option<PathBuf>)>;

/// Looks for every provider. Takes a moment, so not for the UI's thread.
pub fn scan(settings: &Settings) -> Found {
    let paths = find_programs(&ALL.map(Provider::id));
    ALL.into_iter()
        .zip(paths)
        .map(|(p, path)| {
            // The user's own word counts without a check.
            let path = settings.program(p).filter(|p| p.is_file()).or_else(|| path.filter(|path| p.is_really(path)));
            (p, path)
        })
        .collect()
}

/// The user's choice, or else the first one that is installed.
pub fn choose(settings: &Settings, found: &Found) -> Provider {
    let first = || found.iter().find(|(_, path)| path.is_some()).map(|(p, _)| *p);
    settings.provider.as_deref().and_then(Provider::from_id).or_else(first).unwrap_or(Claude)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_choice_stands_and_otherwise_the_first_installed_is_used() {
        let found: Found = vec![(Claude, None), (Codex, Some("/x/codex".into())), (Gemini, Some("/x/gemini".into()))];
        let mut settings = Settings::default();
        assert_eq!(choose(&settings, &found), Codex);
        settings.provider = Some("gemini".into());
        assert_eq!(choose(&settings, &found), Gemini);
        // Not installed any more: say so rather than send the screen to someone else.
        settings.provider = Some("copilot".into());
        assert_eq!(choose(&settings, &found), Copilot);
        assert_eq!(choose(&Settings::default(), &vec![]), Claude);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_namesake_is_not_taken_for_the_real_thing() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("deskpincer-provider-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (file, says, real) in [("aws", "copilot version: v1.34.0", false), ("github", "GitHub Copilot CLI 1.0.129.", true)] {
            let path = dir.join(file);
            std::fs::write(&path, format!("#!/bin/sh\necho '{says}'\n")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            assert_eq!(Copilot.is_really(&path), real);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
