//! Posts mouse and keyboard events. Every event carries a tag, so the takeover watcher
//! can tell the agent's input from the user's.

use crate::geom::Point;
use anyhow::{anyhow, bail, Result};
use std::thread::sleep;
use std::time::Duration;
use windows::Win32::Foundation::POINT;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

pub const TAG: usize = 0x4445_534B;
pub const SELECT_ALL: &str = "ctrl+a";
pub const HOLD_HELP: &str = "click: modifier keys to hold, such as [\"ctrl\"]";
pub const KEYS_HELP: &str = "key: such as \"enter\", \"ctrl+l\", \"ctrl+shift+t\", \"alt+left\", \"win\", \"down\"";

/// Modifier keys that are held down.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Mods(u8);

impl Mods {
    pub const CTRL: Mods = Mods(1);
    pub const ALT: Mods = Mods(2);
    pub const SHIFT: Mods = Mods(4);
    pub const WIN: Mods = Mods(8);

    pub fn empty() -> Self {
        Mods(0)
    }
    pub fn contains(self, m: Mods) -> bool {
        self.0 & m.0 == m.0
    }
    fn keys(self) -> Vec<VIRTUAL_KEY> {
        [(Mods::CTRL, VK_CONTROL), (Mods::ALT, VK_MENU), (Mods::SHIFT, VK_SHIFT), (Mods::WIN, VK_LWIN)]
            .into_iter()
            .filter(|(m, _)| self.contains(*m))
            .map(|(_, k)| k)
            .collect()
    }
}

impl std::ops::BitOrAssign for Mods {
    fn bitor_assign(&mut self, other: Mods) {
        self.0 |= other.0;
    }
}

fn ms(n: u64) {
    sleep(Duration::from_millis(n));
}

fn post(events: &[INPUT]) -> Result<()> {
    let sent = unsafe { SendInput(events, size_of::<INPUT>() as i32) };
    if sent as usize != events.len() {
        bail!("Windows blocked the input. A permission prompt or the lock screen may be open.");
    }
    Ok(())
}

pub fn pointer() -> Point {
    let mut p = POINT::default();
    let _ = unsafe { GetCursorPos(&mut p) };
    Point::new(p.x as f64, p.y as f64)
}

fn mouse(flags: MOUSE_EVENT_FLAGS, at: Option<Point>, data: i32) -> INPUT {
    let mut m = MOUSEINPUT { dwFlags: flags, mouseData: data as u32, dwExtraInfo: TAG, ..Default::default() };
    if let Some(p) = at {
        // Positions run from 0 to 65535 across all displays together. Aim for the middle of the pixel.
        let metric = |i| unsafe { GetSystemMetrics(i) } as f64;
        let (x, y, w, h) = (metric(SM_XVIRTUALSCREEN), metric(SM_YVIRTUALSCREEN), metric(SM_CXVIRTUALSCREEN), metric(SM_CYVIRTUALSCREEN));
        m.dx = ((p.x.round() - x + 0.5) * 65536.0 / w).floor() as i32;
        m.dy = ((p.y.round() - y + 0.5) * 65536.0 / h).floor() as i32;
        m.dwFlags |= MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK;
    }
    INPUT { r#type: INPUT_MOUSE, Anonymous: INPUT_0 { mi: m } }
}

fn key(vk: VIRTUAL_KEY, down: bool) -> INPUT {
    let mut flags = KEYBD_EVENT_FLAGS(0);
    if !down {
        flags |= KEYEVENTF_KEYUP;
    }
    // Without this the arrow and editing keys count as the number pad.
    if matches!(vk, VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN | VK_HOME | VK_END | VK_PRIOR | VK_NEXT | VK_DELETE | VK_INSERT | VK_LWIN) {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    let scan = unsafe { MapVirtualKeyW(vk.0 as u32, MAPVK_VK_TO_VSC) } as u16;
    INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: TAG } } }
}

fn unicode(unit: u16, down: bool) -> INPUT {
    let flags = if down { KEYEVENTF_UNICODE } else { KEYEVENTF_UNICODE | KEYEVENTF_KEYUP };
    INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(0), wScan: unit, dwFlags: flags, time: 0, dwExtraInfo: TAG } } }
}

/// Presses a key that means nothing, which makes us the program with the latest input.
pub fn nudge() {
    let _ = post(&[key(VIRTUAL_KEY(0xE8), true), key(VIRTUAL_KEY(0xE8), false)]);
}

/// Moves the pointer along a short eased path, so the user can follow it.
pub fn move_to(to: Point) -> Result<()> {
    let from = pointer();
    let distance = (to.x - from.x).hypot(to.y - from.y);
    // Longer trips take longer, but never long.
    let steps = ((80.0 + distance * 0.12).min(260.0) / 8.0) as u32;
    for i in 1..=steps {
        let t = i as f64 / steps as f64;
        let k = t * t * t * (t * (t * 6.0 - 15.0) + 10.0);
        post(&[mouse(MOUSE_EVENT_FLAGS(0), Some(Point::new(from.x + (to.x - from.x) * k, from.y + (to.y - from.y) * k)), 0)])?;
        ms(8);
    }
    Ok(())
}

/// Holds the modifiers while `f` runs, and always lets go of them.
fn holding(mods: Mods, f: impl FnOnce() -> Result<()>) -> Result<()> {
    let keys = mods.keys();
    let down: Vec<INPUT> = keys.iter().map(|k| key(*k, true)).collect();
    let up: Vec<INPUT> = keys.iter().rev().map(|k| key(*k, false)).collect();
    let result = if down.is_empty() { f() } else { post(&down).and_then(|_| f()) };
    if !up.is_empty() {
        post(&up)?;
    }
    result
}

/// Down and up events for a button. Left-handed users swap them, and these are the physical ones.
fn button(right: bool) -> (MOUSE_EVENT_FLAGS, MOUSE_EVENT_FLAGS) {
    let swapped = unsafe { GetSystemMetrics(SM_SWAPBUTTON) } != 0;
    if right != swapped { (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP) } else { (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP) }
}

pub fn click(p: Point, right: bool, count: i64, mods: Mods) -> Result<()> {
    move_to(p)?;
    ms(20);
    let (down, up) = button(right);
    holding(mods, || {
        for _ in 0..count.clamp(1, 3) {
            post(&[mouse(down, Some(p), 0)])?;
            ms(25);
            post(&[mouse(up, Some(p), 0)])?;
            ms(35);
        }
        Ok(())
    })
}

pub fn drag(from: Point, to: Point) -> Result<()> {
    move_to(from)?;
    let (down, up) = button(false);
    post(&[mouse(down, Some(from), 0)])?;
    ms(120);
    let moved = move_to(to);
    ms(120);
    // Always let go, even if the drag itself failed.
    post(&[mouse(up, Some(to), 0)])?;
    moved
}

/// Scrolls in lines. Positive `down` shows content further down.
pub fn scroll(p: Point, down: i32, right: i32) -> Result<()> {
    move_to(p)?;
    // One notch of a wheel is three lines and 120 units, so one line is 40.
    let (mut y, mut x) = (down.clamp(-100, 100) * 40, right.clamp(-100, 100) * 40);
    while y != 0 || x != 0 {
        let (dy, dx) = (y.clamp(-120, 120), x.clamp(-120, 120));
        if dy != 0 {
            post(&[mouse(MOUSEEVENTF_WHEEL, None, -dy)])?;
        }
        if dx != 0 {
            post(&[mouse(MOUSEEVENTF_HWHEEL, None, dx)])?;
        }
        y -= dy;
        x -= dx;
        ms(12);
    }
    Ok(())
}

fn tap(vk: VIRTUAL_KEY) -> Result<()> {
    post(&[key(vk, true)])?;
    ms(8);
    post(&[key(vk, false)])?;
    ms(8);
    Ok(())
}

/// Types text of any script. Line breaks and tabs become real key presses.
/// `go_on` is asked before every character, so a stop takes effect in the middle of a long text.
pub fn type_text(text: &str, go_on: impl Fn() -> bool) -> Result<()> {
    for c in text.replace("\r\n", "\n").chars() {
        if !go_on() {
            bail!("Stopped while typing.");
        }
        match c {
            '\n' | '\r' => tap(VK_RETURN)?,
            '\t' => tap(VK_TAB)?,
            c => {
                let mut buf = [0; 2];
                let units = c.encode_utf16(&mut buf);
                let events: Vec<INPUT> = units.iter().flat_map(|u| [unicode(*u, true), unicode(*u, false)]).collect();
                post(&events)?;
                ms(2);
            }
        }
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq)]
pub struct Combo {
    pub mods: Mods,
    pub code: u16,
    /// Lowercase name of the non-modifier key.
    pub key: String,
}

impl Combo {
    /// The main shortcut key: Control here, Command on macOS.
    pub fn cmd(&self) -> bool {
        self.mods.contains(Mods::CTRL)
    }
    pub fn alt(&self) -> bool {
        self.mods.contains(Mods::ALT)
    }
    pub fn win(&self) -> bool {
        self.mods.contains(Mods::WIN)
    }
    pub fn is_return(&self) -> bool {
        matches!(self.key.as_str(), "return" | "enter")
    }
}

pub fn modifier(name: &str) -> Option<Mods> {
    Some(match name.trim().to_lowercase().as_str() {
        // A Mac habit such as cmd+c means the same thing as ctrl+c.
        "ctrl" | "control" | "cmd" | "command" => Mods::CTRL,
        "alt" | "opt" | "option" => Mods::ALT,
        "shift" => Mods::SHIFT,
        "win" | "windows" | "super" | "meta" => Mods::WIN,
        _ => return None,
    })
}

pub fn parse_combo(text: &str) -> Result<Combo> {
    let lower = text.trim().to_lowercase();
    // "ctrl++" means Control and the plus key.
    let (held, key) = match lower.strip_suffix("++") {
        Some(m) => (m.to_string(), "+".to_string()),
        None => match lower.rsplit_once('+') {
            Some((m, k)) if !k.is_empty() => (m.to_string(), k.trim().to_string()),
            _ => (String::new(), lower.clone()),
        },
    };
    let mut mods = Mods::empty();
    for m in held.split('+').filter(|m| !m.trim().is_empty()) {
        mods |= modifier(m).ok_or_else(|| anyhow!("Unknown modifier {m:?} in {text:?}. Use ctrl, alt, shift or win."))?;
    }
    let vk = match key.as_str() {
        "return" | "enter" => VK_RETURN,
        "tab" => VK_TAB,
        "space" => VK_SPACE,
        "backspace" => VK_BACK,
        "delete" | "forwarddelete" => VK_DELETE,
        "insert" => VK_INSERT,
        "escape" | "esc" => VK_ESCAPE,
        "home" => VK_HOME,
        "end" => VK_END,
        "pageup" => VK_PRIOR,
        "pagedown" => VK_NEXT,
        "left" => VK_LEFT,
        "right" => VK_RIGHT,
        "down" => VK_DOWN,
        "up" => VK_UP,
        "win" | "windows" => VK_LWIN,
        "menu" | "apps" => VK_APPS,
        k => {
            let mut chars = k.chars();
            match (chars.next(), chars.next()) {
                (Some(c @ ('a'..='z' | '0'..='9')), None) => VIRTUAL_KEY(c.to_ascii_uppercase() as u16),
                (Some(c), None) => {
                    // Punctuation sits on different keys in different layouts; ask the current one.
                    let mut buf = [0; 2];
                    let found = unsafe { VkKeyScanW(c.encode_utf16(&mut buf)[0]) };
                    if found == -1 {
                        bail!("Unknown key {key:?} in {text:?}. To enter text, use the type action.");
                    }
                    for (bit, m) in [(1, Mods::SHIFT), (2, Mods::CTRL), (4, Mods::ALT)] {
                        if (found >> 8) & bit != 0 {
                            mods |= m;
                        }
                    }
                    VIRTUAL_KEY((found & 0xFF) as u16)
                }
                _ => match k.strip_prefix('f').and_then(|n| n.parse::<u16>().ok()).filter(|n| (1..=12).contains(n)) {
                    Some(n) => VIRTUAL_KEY(VK_F1.0 + n - 1),
                    None => bail!("Unknown key {key:?} in {text:?}. To enter text, use the type action."),
                },
            }
        }
    };
    Ok(Combo { mods, code: vk.0, key })
}

pub fn press(combo: &Combo) -> Result<()> {
    holding(combo.mods, || tap(VIRTUAL_KEY(combo.code)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combos() {
        let c = parse_combo("Ctrl+Shift+T").unwrap();
        assert!(c.cmd() && c.mods.contains(Mods::SHIFT) && c.code == b'T' as u16);
        assert_eq!(parse_combo("cmd+c").unwrap().mods, Mods::CTRL);
        assert!(parse_combo("win+r").unwrap().win());
        assert_eq!(parse_combo("win").unwrap().code, VK_LWIN.0);
        assert_eq!(parse_combo("ctrl++").unwrap().key, "+");
        assert_eq!(parse_combo("f12").unwrap().code, VK_F12.0);
        assert!(parse_combo("enter").unwrap().is_return());
        assert!(parse_combo("hyper+x").is_err());
        assert!(parse_combo("hello").is_err());
        assert!(parse_combo("f99").is_err());
    }
}
