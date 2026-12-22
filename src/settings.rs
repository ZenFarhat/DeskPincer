use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// A Claude Code model alias: sonnet, opus or haiku.
    pub model: String,
    pub effort: String,
    pub hotkey: String,
    /// Whether moving the mouse, clicking or typing stops the agent. Esc always does.
    pub takeover: bool,
    /// Set only if DeskCaptain cannot find Claude Code by itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub claude_path: Option<PathBuf>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { model: "sonnet".into(), effort: "medium".into(), hotkey: "ctrl+alt+Space".into(), takeover: false, claude_path: None }
    }
}

impl Settings {
    /// Also Claude Code's working folder, so it starts somewhere with none of the user's files.
    pub fn folder() -> Result<PathBuf> {
        let dir = crate::process::settings_folder()?;
        std::fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    pub fn load() -> Self {
        let read = || -> Result<Self> { Ok(serde_json::from_slice(&std::fs::read(Self::folder()?.join("settings.json"))?)?) };
        read().unwrap_or_default()
    }

    pub fn save(&self) -> Result<()> {
        Ok(std::fs::write(Self::folder()?.join("settings.json"), serde_json::to_vec_pretty(self)?)?)
    }
}
