//! Decides which actions need the user's yes, and which never happen.
//!
//! These rules run in the app, not in the prompt, so a confused or manipulated model
//! cannot talk its way past them. They read names on the screen, which makes them a
//! safety net and not a guarantee.

use crate::input::Combo;

#[derive(Debug, PartialEq)]
pub enum Verdict {
    Go,
    Ask(String),
    Refuse(String),
}

/// What an action is about to touch.
#[derive(Default, Debug, Clone, PartialEq)]
pub struct Target {
    pub app: String,
    /// Bundle id on macOS; the program's file name in lowercase on Windows.
    pub bundle: String,
    pub window: String,
    /// Name of the control under the pointer, or of the focused field.
    pub label: String,
    pub role: String,
    pub secure: bool,
    /// Runs as administrator while we do not, so Windows would drop our input anyway.
    pub elevated: bool,
}

const RISKY: &[&str] = &[
    "send", "post", "publish", "tweet", "reply", "share", "submit", "delete", "remove", "erase", "trash", "discard", "wipe",
    "buy", "purchase", "pay", "checkout", "order", "subscribe", "unsubscribe", "transfer", "donate", "book", "confirm", "accept",
    "agree", "authorize", "authorise", "allow", "grant", "install", "uninstall", "reset", "restore", "call", "deactivate", "replace",
    "overwrite",
];
const RISKY_PHRASES: &[&str] =
    &["place order", "check out", "sign out", "log out", "empty bin", "empty trash", "move to bin", "don't save", "shut down", "restart", "turn off"];
/// Phrases that contain a risky word but only open something or show a list. The rest of the name still counts.
const HARMLESS: &[&str] = &[
    "order history", "sort order", "order by", "remove filter", "address book", "post office", "call history", "share price",
];

const MESSAGING: &[&str] = &[
    "com.apple.MobileSMS", "net.whatsapp.WhatsApp", "com.tinyspeck.slackmacgap", "com.hnc.Discord", "ru.keepcoder.Telegram",
    "org.telegram.desktop", "com.microsoft.teams2", "com.facebook.archon", "org.whispersystems.signal-desktop",
    "whatsapp.exe", "whatsapp.root.exe", "slack.exe", "discord.exe", "discordcanary.exe", "discordptb.exe", "telegram.exe", "ms-teams.exe",
    "teams.exe", "messenger.exe", "signal.exe", "skype.exe", "phoneexperiencehost.exe", "element.exe", "zoom.exe",
];
const TERMINALS: &[&str] = &[
    "com.apple.Terminal", "com.googlecode.iterm2", "dev.warp.Warp-Stable", "com.mitchellh.ghostty", "net.kovidgoyal.kitty",
    "org.alacritty", "com.github.wez.wezterm", "com.apple.ScriptEditor2",
    "windowsterminal.exe", "conhost.exe", "openconsole.exe", "cmd.exe", "powershell.exe", "pwsh.exe", "powershell_ise.exe", "wsl.exe",
    "bash.exe", "mintty.exe", "alacritty.exe", "wezterm-gui.exe", "warp.exe", "hyper.exe", "tabby.exe", "rio.exe", "putty.exe", "kitty.exe",
];
const BROWSERS: &[&str] = &[
    "com.apple.Safari", "com.google.Chrome", "company.thebrowser.Browser", "org.mozilla.firefox", "com.brave.Browser",
    "com.microsoft.edgemac", "com.vivaldi.Vivaldi", "com.operasoftware.Opera", "company.thebrowser.dia",
    "msedge.exe", "chrome.exe", "chromium.exe", "firefox.exe", "brave.exe", "vivaldi.exe", "opera.exe", "arc.exe", "zen.exe", "librewolf.exe",
];
/// Password managers and the system's own permission prompts.
const OFF_LIMITS: &[&str] = &[
    "com.apple.Passwords", "com.apple.keychainaccess", "com.1password.1password", "com.agilebits.onepassword7",
    "com.bitwarden.desktop", "com.apple.SecurityAgent", "com.apple.UserNotificationCenter", "com.apple.LocalAuthentication.UIAgent",
    "com.apple.coreservices.uiagent",
    "1password.exe", "bitwarden.exe", "keepass.exe", "keepassxc.exe", "dashlane.exe", "lastpass.exe", "nordpass.exe", "enpass.exe",
    "protonpass.exe", "proton pass.exe", "roboform.exe", "credentialuibroker.exe", "credwiz.exe", "consent.exe", "logonui.exe", "lockapp.exe",
    "sechealthui.exe", "securityhealthsystray.exe",
];
const WINDOWS_MAIL: &[&str] = &["outlook.exe", "olk.exe", "hxoutlook.exe", "thunderbird.exe"];
/// The Windows shell: its Run box, address bar and search all start programs.
const WINDOWS_SHELL: &[&str] = &["explorer.exe", "searchhost.exe", "searchapp.exe", "startmenuexperiencehost.exe", "powertoys.powerlauncher.exe"];
const WINDOWS_SETTINGS: &str = "systemsettings.exe";

fn risky_word(label: &str) -> Option<&'static str> {
    let mut l = format!(" {}", label.to_lowercase().replace('’', "'"));
    // The leading space keeps these to the start of a word.
    for h in HARMLESS {
        l = l.replace(&format!(" {h}"), " ");
    }
    if let Some(p) = RISKY_PHRASES.iter().find(|p| l.contains(*p)) {
        return Some(p);
    }
    let words: Vec<&str> = l.split(|c: char| !c.is_alphanumeric()).collect();
    RISKY.iter().find(|r| words.contains(*r)).copied()
}

/// Rules that hold for any action aimed at this app.
pub fn off_limits(t: &Target) -> Option<String> {
    if OFF_LIMITS.contains(&t.bundle.as_str()) {
        return Some(format!("{} is off limits. Ask the user to do this part.", t.app));
    }
    if t.bundle == "com.apple.systempreferences" && t.window.contains("Privacy") {
        return Some("Privacy and security settings are off limits. Ask the user to change them.".into());
    }
    if t.bundle == WINDOWS_SETTINGS && ["privacy", "security"].iter().any(|w| t.label.to_lowercase().contains(w)) {
        return Some("Privacy and security settings are off limits. Ask the user to change them.".into());
    }
    if t.elevated {
        return Some(format!("{} runs as administrator, which is out of reach. Ask the user to do this part.", t.app));
    }
    None
}

fn short(label: &str) -> String {
    crate::tree::clip(label, 60)
}

pub fn click(t: &Target) -> Verdict {
    if let Some(why) = off_limits(t) {
        return Verdict::Refuse(why);
    }
    // Long names are content, such as a mail subject that happens to contain "order".
    let is_button = matches!(t.role.as_str(), "AXButton" | "AXMenuItem" | "AXMenuButton" | "AXPopUpButton");
    if (is_button || t.label.chars().count() <= 40) && risky_word(&t.label).is_some() {
        return Verdict::Ask(format!("Click “{}” in {}", short(&t.label), t.app));
    }
    // The title of Windows Settings never says which page is open, so every click there needs a yes.
    if t.bundle == WINDOWS_SETTINGS {
        return Verdict::Ask(format!("Click “{}” in {}", short(&t.label), t.app));
    }
    // Program choices in the Run box's list, or its OK button.
    if t.bundle == "explorer.exe" && t.window == "Run" {
        return Verdict::Ask("Use the Run box, which starts a program".into());
    }
    Verdict::Go
}

pub fn menu(t: &Target, path: &[String]) -> Verdict {
    if let Some(why) = off_limits(t) {
        return Verdict::Refuse(why);
    }
    let last = path.last().map(String::as_str).unwrap_or("");
    match risky_word(last) {
        Some(_) => Verdict::Ask(format!("Choose “{}” in {}", path.join(" › "), t.app)),
        None => Verdict::Go,
    }
}

pub fn key(t: &Target, combo: &Combo) -> Verdict {
    if let Some(why) = off_limits(t) {
        return Verdict::Refuse(why);
    }
    if combo.is_return() {
        return press_return(t, combo.cmd());
    }
    if let Some(what) = windows_key(t, combo) {
        return Verdict::Ask(what);
    }
    if cfg!(target_os = "macos") && combo.cmd() && matches!(combo.key.as_str(), "delete" | "backspace") {
        return Verdict::Ask(format!("Press ⌘⌫ (delete) in {}", t.app));
    }
    if t.bundle == "com.apple.mail" && combo.cmd() && combo.key == "d" {
        return Verdict::Ask("Send this email".into());
    }
    if matches!(combo.key.as_str(), "space") && risky_word(&t.label).is_some() && t.role == "AXButton" {
        return Verdict::Ask(format!("Press “{}” in {}", short(&t.label), t.app));
    }
    Verdict::Go
}

#[cfg(target_os = "macos")]
fn windows_key(_: &Target, _: &Combo) -> Option<String> {
    None
}

/// Shortcuts that delete, send or start something on Windows.
#[cfg(windows)]
fn windows_key(t: &Target, combo: &Combo) -> Option<String> {
    let shell = WINDOWS_SHELL.contains(&t.bundle.as_str());
    let in_text = matches!(t.role.as_str(), "AXTextField" | "AXTextArea" | "AXComboBox" | "AXSearchField");
    match combo.key.as_str() {
        "delete" | "forwarddelete" if !in_text => Some(format!("Press Delete in {}", t.app)),
        "d" if combo.cmd() && shell => Some(format!("Press Ctrl+D (delete) in {}", t.app)),
        "s" if combo.alt() && WINDOWS_MAIL.contains(&t.bundle.as_str()) => Some("Send this email".into()),
        "r" | "x" if combo.win() => Some(format!("Press Win+{}, which opens a way to run commands", combo.key.to_uppercase())),
        "f4" if combo.alt() && shell => Some("Press Alt+F4 on the desktop, which can shut down the PC".into()),
        "space" if t.bundle == WINDOWS_SETTINGS => Some(format!("Press “{}” in {}", short(&t.label), t.app)),
        _ => None,
    }
}

/// Return is harmless in a search box, but it sends a message in a chat and runs a command in a terminal.
fn press_return(t: &Target, with_cmd: bool) -> Verdict {
    if TERMINALS.contains(&t.bundle.as_str()) {
        return Verdict::Ask(format!("Run the typed command in {}", t.app));
    }
    if MESSAGING.contains(&t.bundle.as_str()) {
        return Verdict::Ask(format!("Press Return in {}, which may send a message", t.app));
    }
    if WINDOWS_SHELL.contains(&t.bundle.as_str()) || t.bundle == WINDOWS_SETTINGS {
        return Verdict::Ask(format!("Press Enter in {}, which may open or run “{}”", t.app, short(&t.label)));
    }
    if with_cmd && WINDOWS_MAIL.contains(&t.bundle.as_str()) {
        return Verdict::Ask("Send this email".into());
    }
    if BROWSERS.contains(&t.bundle.as_str()) && (with_cmd || t.role == "AXTextArea") {
        return Verdict::Ask(format!("Press Return in “{}”, which may send or post what was typed", short(&t.window)));
    }
    if matches!(t.role.as_str(), "AXButton") && risky_word(&t.label).is_some() {
        return Verdict::Ask(format!("Press “{}” in {}", short(&t.label), t.app));
    }
    Verdict::Go
}

pub fn type_text(t: &Target, text: &str) -> Verdict {
    if let Some(why) = off_limits(t) {
        return Verdict::Refuse(why);
    }
    if t.secure {
        return Verdict::Refuse("That is a password field. Ask the user to fill it in.".into());
    }
    if text.contains(['\n', '\r']) {
        return press_return(t, false);
    }
    Verdict::Go
}

pub fn url(url: &str) -> Verdict {
    let l = url.trim().to_lowercase();
    if ["https://", "http://", "mailto:"].iter().any(|s| l.starts_with(s)) {
        Verdict::Go
    } else {
        Verdict::Refuse("Only http, https and mailto links can be opened.".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::parse_combo;

    fn at(bundle: &str, role: &str, label: &str) -> Target {
        Target { app: "App".into(), bundle: bundle.into(), role: role.into(), label: label.into(), ..Default::default() }
    }
    fn asks(v: Verdict) -> bool {
        matches!(v, Verdict::Ask(_))
    }
    fn refuses(v: Verdict) -> bool {
        matches!(v, Verdict::Refuse(_))
    }

    #[test]
    fn risky_buttons_ask() {
        for l in ["Send", "Delete Photo", "Place Order", "Pay $20.00", "Move to Bin", "Don’t Save", "Send ⌘↩"] {
            assert!(asks(click(&at("x", "AXButton", l))), "{l}");
        }
    }

    #[test]
    fn ordinary_buttons_go() {
        for l in ["Search", "Sent", "Order History", "Sender", "New Tab", "Postcards", "Bookmarks", ""] {
            assert_eq!(click(&at("x", "AXButton", l)), Verdict::Go, "{l}");
        }
    }

    #[test]
    fn a_harmless_phrase_does_not_excuse_the_rest() {
        for l in ["Send presentation", "Delete sent messages", "Delete bookmarks", "Delete address book", "Agree and consent", "Delete order history"] {
            assert!(asks(click(&at("x", "AXButton", l))), "{l}");
        }
        for l in ["Remove filters", "Your orders", "Address Book", "Present", "Sort order: newest"] {
            assert_eq!(click(&at("x", "AXButton", l)), Verdict::Go, "{l}");
        }
    }

    #[test]
    fn long_link_text_is_content() {
        let l = "Your order from the garden centre is on its way and will arrive on Tuesday";
        assert_eq!(click(&at("x", "AXLink", l)), Verdict::Go);
    }

    #[test]
    fn return_depends_on_where() {
        let ret = parse_combo("return").unwrap();
        assert!(asks(key(&at("com.apple.MobileSMS", "AXTextField", ""), &ret)));
        assert!(asks(key(&at("com.apple.Terminal", "AXTextArea", ""), &ret)));
        assert!(asks(key(&at("com.google.Chrome", "AXTextArea", ""), &ret)));
        assert_eq!(key(&at("com.google.Chrome", "AXTextField", "Address"), &ret), Verdict::Go);
        assert_eq!(key(&at("com.apple.TextEdit", "AXTextArea", ""), &ret), Verdict::Go);
        // A line break inside typed text is the same key press.
        assert!(asks(type_text(&at("com.apple.Terminal", "AXTextArea", ""), "rm -rf x\n")));
        assert_eq!(type_text(&at("com.apple.TextEdit", "AXTextArea", ""), "a\nb"), Verdict::Go);
    }

    #[test]
    fn secrets_and_permissions_are_refused() {
        let mut t = at("x", "AXTextField", "Password");
        t.secure = true;
        assert!(refuses(type_text(&t, "hunter2")));
        assert!(refuses(click(&at("com.apple.SecurityAgent", "AXButton", "OK"))));
        let mut s = at("com.apple.systempreferences", "AXCheckBox", "x");
        s.window = "Privacy & Security".into();
        assert!(refuses(click(&s)));
        s.window = "Appearance".into();
        assert_eq!(click(&s), Verdict::Go);
    }

    #[test]
    fn urls() {
        assert_eq!(url("https://example.com"), Verdict::Go);
        for u in ["file:///etc/passwd", "shortcuts://run-shortcut?name=x", "javascript:alert(1)"] {
            assert!(refuses(url(u)), "{u}");
        }
    }

    #[test]
    fn windows_programs_are_known() {
        assert!(refuses(click(&at("keepassxc.exe", "AXButton", "OK"))));
        assert!(refuses(click(&at("consent.exe", "AXButton", "Yes"))));
        assert!(refuses(click(&at("systemsettings.exe", "AXRow", "Privacy & security"))));
        assert!(asks(click(&at("systemsettings.exe", "AXRow", "Bluetooth & devices"))));
        let mut admin = at("notepad.exe", "AXButton", "OK");
        admin.elevated = true;
        assert!(refuses(click(&admin)) && refuses(type_text(&admin, "a")));
        let ret = parse_combo("return").unwrap();
        for app in ["windowsterminal.exe", "conhost.exe", "slack.exe", "explorer.exe", "searchhost.exe"] {
            assert!(asks(key(&at(app, "AXTextField", ""), &ret)), "{app}");
            assert!(asks(type_text(&at(app, "AXTextField", ""), "a\n")), "{app}");
        }
        assert!(asks(key(&at("msedge.exe", "AXTextArea", ""), &ret)));
        assert_eq!(key(&at("msedge.exe", "AXTextField", "Address"), &ret), Verdict::Go);
        assert_eq!(key(&at("notepad.exe", "AXTextArea", ""), &ret), Verdict::Go);
    }

    #[cfg(windows)]
    #[test]
    fn windows_shortcuts() {
        let press = |app, role, keys| key(&at(app, role, ""), &parse_combo(keys).unwrap());
        assert!(asks(press("explorer.exe", "AXRow", "delete")));
        assert!(asks(press("explorer.exe", "AXRow", "shift+delete")));
        assert!(asks(press("explorer.exe", "AXRow", "ctrl+d")));
        assert!(asks(press("notepad.exe", "AXTextArea", "win+r")));
        assert!(asks(press("outlook.exe", "AXTextArea", "ctrl+enter")));
        assert!(asks(press("outlook.exe", "AXTextArea", "alt+s")));
        for keys in ["delete", "backspace", "ctrl+a", "ctrl+s"] {
            assert_eq!(press("notepad.exe", "AXTextArea", keys), Verdict::Go, "{keys}");
        }
    }
}
