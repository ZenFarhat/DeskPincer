//! Which app is in front or under a point, and opening apps, links and menu items.

use super::ax::{self, El};
use anyhow::{anyhow, bail, Result};
use core_graphics::geometry::{CGPoint, CGRect};
use objc2_app_kit::{NSRunningApplication, NSWorkspace};
use std::process::Command;

pub struct App {
    pub pid: i32,
    pub name: String,
    pub bundle: String,
    /// Only Windows has programs that are out of reach because they run as administrator.
    pub elevated: bool,
}

impl App {
    fn describe(app: &NSRunningApplication) -> App {
        App {
            pid: app.processIdentifier(),
            name: app.localizedName().map(|s| s.to_string()).unwrap_or_default(),
            bundle: app.bundleIdentifier().map(|s| s.to_string()).unwrap_or_default(),
            elevated: false,
        }
    }

    pub fn window(&self) -> Option<El> {
        let app = El::app(self.pid);
        app.el("AXFocusedWindow").or_else(|| app.el("AXMainWindow")).or_else(|| app.els("AXWindows").into_iter().next())
    }

    /// Open menus and lists that are not part of the window. macOS reports them inside it.
    pub fn popups(&self) -> Vec<El> {
        vec![]
    }

    pub fn focused(&self) -> Option<El> {
        El::app(self.pid).el("AXFocusedUIElement")
    }

    /// Electron apps only build their accessibility tree when asked.
    pub fn wake(&self) {
        El::app(self.pid).set_flag("AXManualAccessibility", true);
    }

    /// Checks a menu path before the user is asked about it.
    pub fn check_menu(&self, path: &[String]) -> Result<()> {
        ax::find_menu(&El::app(self.pid), path).map(|_| ()).map_err(|e| anyhow!(e))
    }

    pub fn choose_menu(&self, path: &[String]) -> Result<()> {
        let item = ax::find_menu(&El::app(self.pid), path).map_err(|e| anyhow!(e))?;
        // Items that open a dialog report failure because they never return in time.
        item.press();
        Ok(())
    }
}

pub fn front() -> Result<App> {
    let app = NSWorkspace::sharedWorkspace().frontmostApplication().ok_or_else(|| anyhow!("No app is in front"))?;
    Ok(App::describe(&app))
}

/// The app and element a click at this point would reach, other than our own windows.
pub fn at(p: CGPoint) -> Result<(App, Option<El>)> {
    let me = std::process::id() as i32;
    let direct = El::everything().at(p.x, p.y).and_then(|el| Some((el.pid()?, el))).filter(|(pid, _)| *pid != me);
    let (pid, hit) = match direct {
        Some((pid, el)) => (pid, Some(el)),
        // Our own panel is on top, or that spot has no accessible element.
        None => {
            let pid = window_owner(p).ok_or_else(|| anyhow!("Nothing is at that point"))?;
            (pid, El::app(pid).at(p.x, p.y))
        }
    };
    let app = NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
        .map(|a| App::describe(&a))
        .unwrap_or(App { pid, name: "another program".into(), bundle: String::new(), elevated: false });
    Ok((app, hit))
}

/// An app that was asked to open and may not have come to the front yet.
pub struct Opening(String);

impl Opening {
    pub fn ready(&self) -> Result<bool> {
        let f = front()?;
        Ok(f.name.to_lowercase().contains(&self.0) && f.window().is_some())
    }
}

pub fn open_app(name: &str) -> Result<Opening> {
    let out = Command::new("/usr/bin/open").arg("-a").arg(name).output()?;
    if !out.status.success() {
        bail!("There is no app called {name:?}.");
    }
    Ok(Opening(name.to_lowercase()))
}

pub fn open_url(url: &str) -> Result<()> {
    if !Command::new("/usr/bin/open").arg(url).status()?.success() {
        bail!("macOS could not open that link.");
    }
    Ok(())
}

/// The process whose window is on top at this point, from the window server's own list.
fn window_owner(p: CGPoint) -> Option<i32> {
    use core_foundation::base::{CFType, TCFType};
    use core_foundation::dictionary::CFDictionary;
    use core_foundation::number::CFNumber;
    use core_foundation::string::CFString;
    use core_graphics::window::*;
    let list = copy_window_info(kCGWindowListOptionOnScreenOnly, kCGNullWindowID)?;
    let me = std::process::id() as i32;
    for raw in list.iter() {
        let info: CFDictionary<CFString, CFType> = unsafe { CFDictionary::wrap_under_get_rule(*raw as _) };
        let number = |key| {
            let key = unsafe { CFString::wrap_under_get_rule(key) };
            info.find(&key).and_then(|v| v.downcast::<CFNumber>()).and_then(|n| n.to_f64())
        };
        let (Some(pid), Some(alpha)) = (unsafe { number(kCGWindowOwnerPID) }, unsafe { number(kCGWindowAlpha) }) else { continue };
        if pid as i32 == me || alpha <= 0.01 {
            continue;
        }
        let key = unsafe { CFString::wrap_under_get_rule(kCGWindowBounds) };
        let Some(bounds) = info.find(&key).and_then(|v| v.downcast::<CFDictionary>()) else { continue };
        let Some(r) = CGRect::from_dict_representation(&bounds) else { continue };
        // The Dock always keeps an invisible window over the whole display.
        if unsafe { number(kCGWindowLayer) } == Some(20.0) && r.size.height > 400.0 && r.size.width > 400.0 {
            continue;
        }
        if r.contains(&p) {
            return Some(pid as i32);
        }
    }
    None
}
