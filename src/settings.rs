use crate::provider::Provider;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Who does the thinking, see `provider.rs`. None uses the first one that is installed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// A Claude Code model alias: sonnet, opus or haiku.
    pub model: String,
    /// The models chosen for the other providers. One that is not here uses its own default.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub models: BTreeMap<String, String>,
    pub effort: String,
    /// Uses fewer tokens where it can, at the price of some detail.
    pub low_tokens: bool,
    pub hotkey: String,
    /// Whether moving the mouse, clicking or typing stops the agent. Esc always does.
    pub takeover: bool,
    /// Whether to install new releases by itself, see `update.rs`.
    pub auto_update: bool,
    /// The chosen speech model, see `voice.rs`. None until the user picks one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub voice_model: Option<String>,
    /// The microphone to use, by the system's ID for it. None follows the system's choice.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub voice_input: Option<String>,
    pub voice_hotkey: String,
    /// Such as "en" or "de"; "auto" works it out from the recording.
    pub voice_language: String,
    /// Another whisper-server to use, such as one built for the graphics card.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub whisper_path: Option<PathBuf>,
    /// Set only if DeskPincer cannot find Claude Code by itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub claude_path: Option<PathBuf>,
    /// The same for the other providers.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub provider_paths: BTreeMap<String, PathBuf>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            provider: None,
            model: "sonnet".into(),
            models: BTreeMap::new(),
            effort: "medium".into(),
            low_tokens: false,
            hotkey: "ctrl+alt+Space".into(),
            takeover: false,
            auto_update: true,
            voice_model: None,
            voice_input: None,
            voice_hotkey: "ctrl+alt+KeyV".into(),
            voice_language: "auto".into(),
            whisper_path: None,
            claude_path: None,
            provider_paths: BTreeMap::new(),
        }
    }
}

impl Settings {
    pub fn model_for(&self, provider: Provider) -> Option<String> {
        if provider == Provider::Claude { Some(self.model.clone()) } else { self.models.get(provider.id()).cloned() }
    }

    pub fn set_model(&mut self, provider: Provider, model: &str) {
        if provider == Provider::Claude {
            self.model = model.into();
        } else {
            self.models.insert(provider.id().into(), model.into());
        }
    }

    /// Where the user says the provider's program is.
    pub fn program(&self, provider: Provider) -> Option<PathBuf> {
        let path = if provider == Provider::Claude { self.claude_path.as_ref() } else { self.provider_paths.get(provider.id()) };
        path.map(|p| crate::process::behind(p))
    }

    /// Also the provider's working folder, so it starts somewhere with none of the user's files.
    pub fn folder() -> Result<PathBuf> {
        let dir = crate::process::settings_folder()?;
        // The app's earlier name. Settings and voice models move along.
        let old = dir.with_file_name("DeskCaptain");
        if !dir.exists() && old.exists() {
            let _ = std::fs::rename(old, &dir);
        }
        std::fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    /// The settings, and what to tell the user if their file could not be used.
    pub fn load() -> (Self, Option<String>) {
        match Self::folder() {
            Ok(dir) => Self::load_from(&dir),
            Err(e) => (Self::default(), Some(format!("The settings folder is not available ({e}). Using the defaults."))),
        }
    }

    fn load_from(dir: &Path) -> (Self, Option<String>) {
        let file = dir.join("settings.json");
        let problem = match std::fs::read(&file) {
            Ok(bytes) => match serde_json::from_slice(&bytes) {
                Ok(settings) => return (settings, None),
                Err(e) => e.to_string(),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (Self::default(), None),
            Err(e) => e.to_string(),
        };
        // Choosing a model writes the file again, which must not cost the user what they wrote.
        let _ = std::fs::copy(&file, dir.join("settings.broken.json"));
        (Self::default(), Some(format!("settings.json has a mistake ({problem}). Using the defaults. A copy is in settings.broken.json.")))
    }

    pub fn save(&self) -> Result<()> {
        Ok(std::fs::write(Self::folder()?.join("settings.json"), serde_json::to_vec_pretty(self)?)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_broken_file_is_reported_and_kept() {
        let dir = std::env::temp_dir().join(format!("deskpincer-settings-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(Settings::load_from(&dir).1.is_none(), "a missing file is normal");
        std::fs::write(dir.join("settings.json"), r#"{"model": "opus"}"#).unwrap();
        let (settings, note) = Settings::load_from(&dir);
        assert!(settings.model == "opus" && settings.effort == "medium" && settings.auto_update && note.is_none());
        assert!(!settings.low_tokens);
        std::fs::write(dir.join("settings.json"), r#"{"auto_update": false, "low_tokens": true}"#).unwrap();
        let settings = Settings::load_from(&dir).0;
        assert!(!settings.auto_update && settings.low_tokens);
        let broken = r#"{"model": "opus",}"#;
        std::fs::write(dir.join("settings.json"), broken).unwrap();
        let (settings, note) = Settings::load_from(&dir);
        assert!(settings.model == "sonnet" && note.is_some());
        assert_eq!(std::fs::read_to_string(dir.join("settings.broken.json")).unwrap(), broken);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
