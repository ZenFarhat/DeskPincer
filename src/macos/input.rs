//! Posts mouse and keyboard events. Every event carries a tag, so the takeover watcher
//! can tell the agent's input from the user's.

use anyhow::{anyhow, bail, Result};
use core_graphics::event::*;
use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
use core_graphics::geometry::CGPoint;
use std::thread::sleep;
use std::time::Duration;

pub use core_graphics::event::CGEventFlags as Mods;

pub const TAG: i64 = 0x4445_534B;
pub const SELECT_ALL: &str = "cmd+a";
pub const HOLD_HELP: &str = "click: modifier keys to hold, such as [\"cmd\"]";
pub const KEYS_HELP: &str = "key: such as \"return\", \"cmd+l\", \"cmd+shift+t\", \"down\"";

fn source() -> Result<CGEventSource> {
    CGEventSource::new(CGEventSourceStateID::Private).map_err(|_| anyhow!("Could not create an input event"))
}

fn post(event: &CGEvent) {
    event.set_integer_value_field(EventField::EVENT_SOURCE_USER_DATA, TAG);
    event.post(CGEventTapLocation::HID);
}

fn ms(n: u64) {
    sleep(Duration::from_millis(n));
}

pub fn pointer() -> CGPoint {
    source().ok().and_then(|s| CGEvent::new(s).ok()).map(|e| e.location()).unwrap_or(CGPoint::new(0.0, 0.0))
}

fn mouse(kind: CGEventType, at: CGPoint, button: CGMouseButton, clicks: i64, flags: CGEventFlags) -> Result<()> {
    let e = CGEvent::new_mouse_event(source()?, kind, at, button).map_err(|_| anyhow!("Could not create a mouse event"))?;
    e.set_flags(flags);
    if clicks > 0 {
        e.set_integer_value_field(EventField::MOUSE_EVENT_CLICK_STATE, clicks);
    }
    post(&e);
    Ok(())
}

/// Moves the pointer along a short eased path, so the user can follow it.
fn glide(to: CGPoint, kind: CGEventType, button: CGMouseButton) -> Result<()> {
    let from = pointer();
    let distance = (to.x - from.x).hypot(to.y - from.y);
    let steps = (distance / 60.0).clamp(1.0, 16.0) as u32;
    for i in 1..=steps {
        let t = i as f64 / steps as f64;
        let k = 1.0 - (1.0 - t).powi(3);
        mouse(kind, CGPoint::new(from.x + (to.x - from.x) * k, from.y + (to.y - from.y) * k), button, 0, CGEventFlags::empty())?;
        ms(8);
    }
    Ok(())
}

pub fn move_to(p: CGPoint) -> Result<()> {
    glide(p, CGEventType::MouseMoved, CGMouseButton::Left)
}

pub fn click(p: CGPoint, right: bool, count: i64, flags: CGEventFlags) -> Result<()> {
    move_to(p)?;
    ms(20);
    let (down, up, button) = if right {
        (CGEventType::RightMouseDown, CGEventType::RightMouseUp, CGMouseButton::Right)
    } else {
        (CGEventType::LeftMouseDown, CGEventType::LeftMouseUp, CGMouseButton::Left)
    };
    for n in 1..=count.clamp(1, 3) {
        mouse(down, p, button, n, flags)?;
        ms(25);
        mouse(up, p, button, n, flags)?;
        ms(35);
    }
    Ok(())
}

pub fn drag(from: CGPoint, to: CGPoint) -> Result<()> {
    move_to(from)?;
    mouse(CGEventType::LeftMouseDown, from, CGMouseButton::Left, 1, CGEventFlags::empty())?;
    ms(120);
    let moved = glide(to, CGEventType::LeftMouseDragged, CGMouseButton::Left);
    ms(120);
    // Always let go, even if the drag itself failed.
    mouse(CGEventType::LeftMouseUp, to, CGMouseButton::Left, 1, CGEventFlags::empty())?;
    moved
}

/// Scrolls in lines. Positive `down` shows content further down.
pub fn scroll(p: CGPoint, down: i32, right: i32) -> Result<()> {
    move_to(p)?;
    let (mut y, mut x) = (down.clamp(-100, 100), right.clamp(-100, 100));
    while y != 0 || x != 0 {
        let (dy, dx) = (y.clamp(-5, 5), x.clamp(-5, 5));
        let e = CGEvent::new_scroll_event(source()?, ScrollEventUnit::LINE, 2, -dy, -dx, 0).map_err(|_| anyhow!("Could not create a scroll event"))?;
        post(&e);
        y -= dy;
        x -= dx;
        ms(12);
    }
    Ok(())
}

fn tap_key(code: CGKeyCode, flags: CGEventFlags) -> Result<()> {
    for down in [true, false] {
        let e = CGEvent::new_keyboard_event(source()?, code, down).map_err(|_| anyhow!("Could not create a key event"))?;
        e.set_flags(flags);
        post(&e);
        ms(8);
    }
    Ok(())
}

/// Types text of any script. Line breaks and tabs become real key presses.
/// `go_on` is asked between chunks, so a stop takes effect in the middle of a long text.
pub fn type_text(text: &str, go_on: impl Fn() -> bool) -> Result<()> {
    let mut chunk = String::new();
    let flush = |chunk: &mut String| -> Result<()> {
        if !chunk.is_empty() {
            for down in [true, false] {
                let e = CGEvent::new_keyboard_event(source()?, 0, down).map_err(|_| anyhow!("Could not create a key event"))?;
                e.set_flags(CGEventFlags::empty());
                e.set_string(chunk);
                post(&e);
            }
            ms(12);
            chunk.clear();
        }
        Ok(())
    };
    for c in text.replace("\r\n", "\n").chars() {
        if !go_on() {
            bail!("Stopped while typing.");
        }
        match c {
            '\n' | '\r' => {
                flush(&mut chunk)?;
                tap_key(KeyCode::RETURN, CGEventFlags::empty())?;
            }
            '\t' => {
                flush(&mut chunk)?;
                tap_key(KeyCode::TAB, CGEventFlags::empty())?;
            }
            c => {
                chunk.push(c);
                // macOS delivers at most 20 UTF-16 units per event.
                if chunk.encode_utf16().count() >= 16 {
                    flush(&mut chunk)?;
                }
            }
        }
    }
    flush(&mut chunk)
}

#[derive(Debug, Clone, PartialEq)]
pub struct Combo {
    pub flags: CGEventFlags,
    pub code: CGKeyCode,
    /// Lowercase name of the non-modifier key.
    pub key: String,
}

impl Combo {
    /// The main shortcut key: Command here, Control on Windows.
    pub fn cmd(&self) -> bool {
        self.flags.contains(CGEventFlags::CGEventFlagCommand)
    }
    pub fn is_return(&self) -> bool {
        matches!(self.key.as_str(), "return" | "enter")
    }
}

pub fn modifier(name: &str) -> Option<CGEventFlags> {
    Some(match name.trim().to_lowercase().as_str() {
        "cmd" | "command" | "meta" | "super" => CGEventFlags::CGEventFlagCommand,
        "ctrl" | "control" => CGEventFlags::CGEventFlagControl,
        "opt" | "option" | "alt" => CGEventFlags::CGEventFlagAlternate,
        "shift" => CGEventFlags::CGEventFlagShift,
        _ => return None,
    })
}

pub fn parse_combo(text: &str) -> Result<Combo> {
    let lower = text.trim().to_lowercase();
    // "cmd++" means Command and the plus key.
    let (mods, key) = match lower.strip_suffix("++") {
        Some(m) => (m.to_string(), "+".to_string()),
        None => match lower.rsplit_once('+') {
            Some((m, k)) if !k.is_empty() => (m.to_string(), k.trim().to_string()),
            _ => (String::new(), lower.clone()),
        },
    };
    let mut flags = CGEventFlags::empty();
    for m in mods.split('+').filter(|m| !m.trim().is_empty()) {
        flags |= modifier(m).ok_or_else(|| anyhow!("Unknown modifier {m:?} in {text:?}. Use cmd, ctrl, option or shift."))?;
    }
    let code = match key.as_str() {
        "return" | "enter" => 36, "tab" => 48, "space" => 49, "delete" | "backspace" => 51, "escape" | "esc" => 53,
        "forwarddelete" => 117, "home" => 115, "end" => 119, "pageup" => 116, "pagedown" => 121,
        "left" => 123, "right" => 124, "down" => 125, "up" => 126,
        "f1" => 122, "f2" => 120, "f3" => 99, "f4" => 118, "f5" => 96, "f6" => 97, "f7" => 98, "f8" => 100,
        "f9" => 101, "f10" => 109, "f11" => 103, "f12" => 111,
        "a" => 0, "s" => 1, "d" => 2, "f" => 3, "h" => 4, "g" => 5, "z" => 6, "x" => 7, "c" => 8, "v" => 9, "b" => 11,
        "q" => 12, "w" => 13, "e" => 14, "r" => 15, "y" => 16, "t" => 17, "o" => 31, "u" => 32, "i" => 34, "p" => 35,
        "l" => 37, "j" => 38, "k" => 40, "n" => 45, "m" => 46,
        "1" => 18, "2" => 19, "3" => 20, "4" => 21, "5" => 23, "6" => 22, "7" => 26, "8" => 28, "9" => 25, "0" => 29,
        "-" => 27, "=" => 24, "[" => 33, "]" => 30, "\\" => 42, ";" => 41, "'" => 39, "," => 43, "." => 47, "/" => 44, "`" => 50,
        "+" => {
            flags |= CGEventFlags::CGEventFlagShift;
            24
        }
        _ => bail!("Unknown key {key:?} in {text:?}. To enter text, use the type action."),
    };
    Ok(Combo { flags, code, key })
}

pub fn press(combo: &Combo) -> Result<()> {
    let mut flags = combo.flags;
    if (123..=126).contains(&combo.code) {
        flags |= CGEventFlags::CGEventFlagSecondaryFn | CGEventFlags::CGEventFlagNumericPad;
    }
    tap_key(combo.code, flags)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combos() {
        let c = parse_combo("Cmd+Shift+T").unwrap();
        assert!(c.cmd() && c.flags.contains(CGEventFlags::CGEventFlagShift) && c.code == 17);
        assert_eq!(parse_combo("cmd++").unwrap().code, 24);
        assert_eq!(parse_combo("-").unwrap().code, 27);
        assert!(parse_combo("enter").unwrap().is_return());
        assert!(parse_combo("hyper+x").is_err());
        assert!(parse_combo("hello").is_err());
    }
}
