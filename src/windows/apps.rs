//! Which app is in front or under a point, and opening apps, links and menu items.

use super::ax::{self, El};
use super::input;
use crate::geom::{Point, Rect, Size};
use anyhow::{anyhow, bail, Result};
use std::sync::atomic::{AtomicIsize, Ordering::SeqCst};
use std::sync::OnceLock;
use std::time::Duration;
use windows::core::{BOOL, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
use windows::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

pub struct App {
    pub pid: u32,
    pub name: String,
    /// The program's file name in lowercase, such as `notepad.exe`.
    pub bundle: String,
    pub elevated: bool,
    hwnd: isize,
}

fn text_of(read: impl FnOnce(&mut [u16]) -> i32) -> String {
    let mut buf = [0u16; 512];
    let n = read(&mut buf).clamp(0, 512) as usize;
    String::from_utf16_lossy(&buf[..n])
}

fn class_of(hwnd: HWND) -> String {
    text_of(|b| unsafe { GetClassNameW(hwnd, b) })
}

fn title_of(hwnd: HWND) -> String {
    text_of(|b| unsafe { GetWindowTextW(hwnd, b) })
}

pub fn pid_of(hwnd: HWND) -> u32 {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    pid
}

fn has_token_elevation(process: HANDLE) -> Option<bool> {
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(process, TOKEN_QUERY, &mut token).ok()?;
        let mut e = TOKEN_ELEVATION::default();
        let mut len = 0;
        let ok = GetTokenInformation(token, TokenElevation, Some(&mut e as *mut _ as *mut _), size_of_val(&e) as u32, &mut len);
        let _ = CloseHandle(token);
        ok.ok().map(|_| e.TokenIsElevated != 0)
    }
}

fn we_are_elevated() -> bool {
    static ANSWER: OnceLock<bool> = OnceLock::new();
    *ANSWER.get_or_init(|| has_token_elevation(unsafe { GetCurrentProcess() }).unwrap_or(false))
}

/// The program's path, and whether it is out of reach. What cannot be inspected counts as out of reach.
fn inspect(pid: u32) -> (String, bool) {
    unsafe {
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return (String::new(), !we_are_elevated()) };
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let named = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let elevated = !we_are_elevated() && has_token_elevation(process).unwrap_or(true);
        let _ = CloseHandle(process);
        (if named { String::from_utf16_lossy(&buf[..len as usize]) } else { String::new() }, elevated)
    }
}

/// The name a program gives itself, such as "Google Chrome".
fn described(path: &str) -> Option<String> {
    let file = HSTRING::from(path);
    unsafe {
        let size = GetFileVersionInfoSizeW(&file, None);
        if size == 0 {
            return None;
        }
        let mut data = vec![0u8; size as usize];
        GetFileVersionInfoW(&file, None, size, data.as_mut_ptr() as *mut _).ok()?;
        let query = |key: &str| -> Option<(*mut std::ffi::c_void, u32)> {
            let (mut at, mut len) = (std::ptr::null_mut(), 0);
            (VerQueryValueW(data.as_ptr() as *const _, &HSTRING::from(key), &mut at, &mut len).as_bool() && len > 0 && !at.is_null()).then_some((at, len))
        };
        let (at, len) = query("\\VarFileInfo\\Translation")?;
        if len < 4 {
            return None;
        }
        let lang = std::slice::from_raw_parts(at as *const u16, 2);
        let (at, len) = query(&format!("\\StringFileInfo\\{:04x}{:04x}\\FileDescription", lang[0], lang[1]))?;
        let name = String::from_utf16_lossy(std::slice::from_raw_parts(at as *const u16, len as usize));
        Some(name.trim_end_matches('\0').trim().to_string()).filter(|n| !n.is_empty())
    }
}

fn windows_where(keep: impl FnMut(HWND) -> bool) -> Vec<HWND> {
    struct Search<F>(F, Vec<HWND>);
    unsafe extern "system" fn each<F: FnMut(HWND) -> bool>(hwnd: HWND, data: LPARAM) -> BOOL {
        let search = &mut *(data.0 as *mut Search<F>);
        if (search.0)(hwnd) {
            search.1.push(hwnd);
        }
        true.into()
    }
    fn run<F: FnMut(HWND) -> bool>(keep: F) -> Vec<HWND> {
        let mut search = Search(keep, vec![]);
        let _ = unsafe { EnumWindows(Some(each::<F>), LPARAM(&mut search as *mut _ as isize)) };
        search.1
    }
    run(keep)
}

/// Shown on this desktop: not hidden, minimised, or parked by Windows on another one.
fn shown(hwnd: HWND) -> bool {
    unsafe {
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut cloaked as *mut _ as *mut _, 4);
        IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool() && cloaked == 0
    }
}

fn bounds(hwnd: HWND) -> Rect {
    let mut r = RECT::default();
    unsafe {
        // Without the invisible resize border.
        if DwmGetWindowAttribute(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS, &mut r as *mut _ as *mut _, size_of_val(&r) as u32).is_err() {
            let _ = GetWindowRect(hwnd, &mut r);
        }
    }
    Rect::new(&Point::new(r.left as f64, r.top as f64), &Size::new((r.right - r.left) as f64, (r.bottom - r.top) as f64))
}

fn ex_style(hwnd: HWND) -> WINDOW_EX_STYLE {
    WINDOW_EX_STYLE(unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32)
}

/// A window a person would call one, as opposed to helpers and tool strips.
fn is_main(hwnd: HWND) -> bool {
    shown(hwnd) && !ex_style(hwnd).contains(WS_EX_TOOLWINDOW) && !ex_style(hwnd).contains(WS_EX_NOACTIVATE) && !title_of(hwnd).is_empty()
}

impl App {
    fn of(hwnd: HWND) -> App {
        let mut pid = pid_of(hwnd);
        let (mut path, mut elevated) = inspect(pid);
        if path.to_lowercase().ends_with("\\applicationframehost.exe") {
            // Store apps live inside a frame that belongs to Windows; the app itself owns a child window.
            unsafe extern "system" fn child(hwnd: HWND, data: LPARAM) -> BOOL {
                let found = &mut *(data.0 as *mut (u32, u32));
                let pid = pid_of(hwnd);
                if pid != found.0 {
                    found.1 = pid;
                }
                (found.1 == 0).into()
            }
            let mut found = (pid, 0u32);
            let _ = unsafe { EnumChildWindows(Some(hwnd), Some(child), LPARAM(&mut found as *mut _ as isize)) };
            if found.1 != 0 {
                pid = found.1;
                (path, elevated) = inspect(pid);
            }
        }
        let file = path.rsplit('\\').next().unwrap_or("").to_string();
        let mut bundle = file.to_lowercase();
        // A console window claims to belong to whatever runs in it, such as python.exe.
        if class_of(hwnd) == "ConsoleWindowClass" {
            bundle = "conhost.exe".into();
        }
        let stem = file.rsplit_once('.').map_or(file.as_str(), |(s, _)| s).to_string();
        let name = described(&path).unwrap_or(stem);
        App { pid, name: if name.is_empty() { "another program".into() } else { name }, bundle, elevated, hwnd: hwnd.0 as isize }
    }

    fn hwnd(&self) -> HWND {
        HWND(self.hwnd as *mut _)
    }

    pub fn window(&self) -> Option<El> {
        El::window(self.hwnd())
    }

    /// Open menus and lists, which Windows treats as windows of their own.
    pub fn popups(&self) -> Vec<El> {
        let mut above = true;
        let owner = pid_of(self.hwnd());
        let found = windows_where(|h| {
            above &= h != self.hwnd();
            above && pid_of(h) == owner && shown(h) && !ex_style(h).contains(WS_EX_TRANSPARENT) && {
                let size = bounds(h).size;
                size.width > 8.0 && size.height > 8.0
            }
        });
        found.into_iter().take(4).filter_map(El::window).collect()
    }

    pub fn focused(&self) -> Option<El> {
        El::focused().filter(|e| e.pid() != Some(std::process::id()))
    }

    /// Apps notice UI Automation by themselves here.
    pub fn wake(&self) {}

    /// Checks a menu path before the user is asked about it.
    pub fn check_menu(&self, path: &[String]) -> Result<()> {
        ax::check_menu(&self.window().ok_or_else(|| anyhow!("The window is gone."))?, path)
    }

    pub fn choose_menu(&self, path: &[String]) -> Result<()> {
        let window = self.window().ok_or_else(|| anyhow!("The window is gone."))?;
        let result = ax::choose_menu(&window, path, || self.popups());
        if result.is_err() {
            // Do not leave a half-opened menu behind.
            for _ in 0..path.len().saturating_sub(1).min(3) {
                let _ = input::press(&input::parse_combo("escape")?);
            }
        }
        result
    }
}

/// The window the user was in before our panel took the keyboard.
static BEFORE: AtomicIsize = AtomicIsize::new(0);

/// Call this just before our panel takes the keyboard.
pub fn remember_front() {
    let front = unsafe { GetForegroundWindow() };
    // A click on our tray icon goes through the taskbar, which is not where the user was.
    let taskbar = matches!(class_of(front).as_str(), "Shell_TrayWnd" | "Shell_SecondaryTrayWnd" | "NotifyIconOverflowWindow" | "TopLevelWindowForOverflowXamlIsland");
    if !front.is_invalid() && pid_of(front) != std::process::id() && !taskbar {
        BEFORE.store(front.0 as isize, SeqCst);
    }
}

/// The window that keys would reach, leaving out our own panel.
pub fn front_hwnd() -> Option<HWND> {
    let me = std::process::id();
    let front = unsafe { GetForegroundWindow() };
    if !front.is_invalid() && pid_of(front) != me {
        return Some(front);
    }
    let before = HWND(BEFORE.load(SeqCst) as *mut _);
    if !before.is_invalid() && pid_of(before) != me && shown(before) {
        return Some(before);
    }
    windows_where(|h| is_main(h) && pid_of(h) != me).into_iter().next()
}

pub fn front() -> Result<App> {
    front_hwnd().map(App::of).ok_or_else(|| anyhow!("No app is in front"))
}

/// The app and element a click at this point would reach, other than our own windows.
pub fn at(p: Point) -> Result<(App, Option<El>)> {
    let me = std::process::id();
    let direct = unsafe { GetAncestor(WindowFromPoint(POINT { x: p.x.round() as i32, y: p.y.round() as i32 }), GA_ROOT) };
    if !direct.is_invalid() && pid_of(direct) != me {
        return Ok((App::of(direct), El::at_point(p)));
    }
    // Our own panel is on top: look at the windows below it, which are listed front to back.
    let below = windows_where(|h| {
        let ghost = ex_style(h).contains(WS_EX_TRANSPARENT | WS_EX_LAYERED);
        pid_of(h) != me && shown(h) && !ghost && bounds(h).contains(&p)
    });
    let hwnd = *below.first().ok_or_else(|| anyhow!("Nothing is at that point"))?;
    Ok((App::of(hwnd), El::window(hwnd).map(|w| w.descend(p))))
}

/// Brings a window to the front. Windows only lets the program with the latest input do that,
/// so a key that means nothing is sent first when it refuses.
pub fn activate(hwnd: HWND) -> bool {
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        for attempt in 0..3 {
            if attempt > 0 {
                input::nudge();
                std::thread::sleep(Duration::from_millis(20));
            }
            // Sharing input with the program in front is the last resort when Windows still refuses.
            let (us, them) = (GetCurrentThreadId(), GetWindowThreadProcessId(GetForegroundWindow(), None));
            let shared = attempt == 2 && them != 0 && them != us && AttachThreadInput(us, them, true).as_bool();
            let _ = SetForegroundWindow(hwnd);
            if shared {
                let _ = AttachThreadInput(us, them, false);
            }
            if GetForegroundWindow() == hwnd {
                return true;
            }
        }
        false
    }
}

/// Runs shell calls on a thread set up the way the shell expects.
fn with_shell<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    std::thread::spawn(move || unsafe {
        let ready = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let out = f();
        if ready {
            CoUninitialize();
        }
        out
    })
    .join()
    .map_err(|_| anyhow!("Windows did not answer"))?
}

fn shell_open(what: &str) -> Result<()> {
    let r = unsafe { ShellExecuteW(None, windows::core::w!("open"), &HSTRING::from(what), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) };
    if r.0 as isize <= 32 {
        bail!("Windows could not open that (code {}).", r.0 as isize);
    }
    Ok(())
}

/// Every app in the Start menu: its name, and the address that opens it.
fn installed() -> Result<Vec<(String, String)>> {
    unsafe {
        let folder: IShellItem = SHCreateItemFromParsingName(windows::core::w!("shell:AppsFolder"), None)?;
        let list: IEnumShellItems = folder.BindToHandler(None, &BHID_EnumItems)?;
        let mut apps = vec![];
        loop {
            let mut item = [None];
            if list.Next(&mut item, None).is_err() {
                break;
            }
            let [Some(item)] = item else { break };
            let name = |kind| {
                item.GetDisplayName(kind).ok().map(|p| {
                    let s = p.to_string().unwrap_or_default();
                    CoTaskMemFree(Some(p.0 as *const _));
                    s
                })
            };
            if let (Some(title), Some(id)) = (name(SIGDN_NORMALDISPLAY), name(SIGDN_PARENTRELATIVEPARSING)) {
                apps.push((title, id));
            }
        }
        Ok(apps)
    }
}

/// The best match for a spoken app name: the same, then the start, then any whole word.
fn pick<'a>(apps: &'a [(String, String)], wanted: &str) -> Option<&'a (String, String)> {
    let w = wanted.trim().to_lowercase();
    if w.is_empty() {
        return None;
    }
    // Uninstallers and web links sit in the Start menu next to the real thing.
    let real = |t: &str, id: &str| (w.contains("uninstall") || !t.contains("uninstall")) && !id.starts_with("http");
    let rank = |t: &str| -> Option<usize> {
        if t == w {
            Some(0)
        } else if t.starts_with(&format!("{w} ")) {
            Some(1)
        } else if format!(" {t} ").contains(&format!(" {w} ")) {
            Some(2)
        } else {
            None
        }
    };
    apps.iter()
        .filter(|(t, id)| real(&t.to_lowercase(), id))
        .filter_map(|a| Some((rank(&a.0.to_lowercase())?, a.0.len(), a)))
        .min_by_key(|(r, len, _)| (*r, *len))
        .map(|(_, _, a)| a)
}

/// An app that was asked to open and may not have come to the front yet.
pub struct Opening {
    name: String,
    before: isize,
    known: Vec<isize>,
}

impl Opening {
    pub fn ready(&self) -> Result<bool> {
        let Some(front) = front_hwnd() else { return Ok(false) };
        let id = front.0 as isize;
        if arrived(id == self.before, self.known.contains(&id), is_app(front, &self.name), titled(front, &self.name)) {
            return Ok(true);
        }
        // Windows may leave a new window behind the others and only flash its button.
        let new = windows_where(|h| is_main(h) && !self.known.contains(&(h.0 as isize)) && (is_app(h, &self.name) || titled(h, &self.name)));
        Ok(new.first().is_some_and(|h| activate(*h)))
    }
}

/// Whether the window in front is the app that was asked for.
fn arrived(was_in_front: bool, was_open: bool, right_app: bool, right_title: bool) -> bool {
    // A title proves nothing about the window the user came from: an editor may have a file of that name open.
    // A window that was not there before counts by itself, because launchers go by other names.
    right_app || (!was_in_front && (right_title || !was_open))
}

fn is_app(hwnd: HWND, name: &str) -> bool {
    let app = App::of(hwnd);
    let stem = app.bundle.trim_end_matches(".exe").to_string();
    app.name.to_lowercase().contains(name) || (stem.len() > 2 && name.replace(' ', "").contains(&stem))
}

fn titled(hwnd: HWND, name: &str) -> bool {
    title_of(hwnd).to_lowercase().contains(name)
}

pub fn open_app(name: &str) -> Result<Opening> {
    let wanted = name.to_string();
    let found = with_shell(move || Ok(pick(&installed()?, &wanted).cloned()))?;
    let Some((title, id)) = found else { bail!("There is no app called {name:?} in the Start menu.") };
    let lower = title.to_lowercase();
    let me = std::process::id();
    let before = front_hwnd().map_or(0, |h| h.0 as isize);
    let main: Vec<HWND> = windows_where(|h| is_main(h) && pid_of(h) != me);
    // Go back to a window that is already open, as macOS does, instead of starting a second copy.
    let minimised = windows_where(|h| unsafe { IsIconic(h).as_bool() && IsWindowVisible(h).as_bool() } && !title_of(h).is_empty() && pid_of(h) != me);
    let open = main.iter().chain(&minimised).find(|h| App::of(**h).name.to_lowercase() == lower);
    if !open.is_some_and(|h| activate(*h)) {
        with_shell(move || shell_open(&format!("shell:AppsFolder\\{id}")))?;
    }
    Ok(Opening { name: lower, before, known: main.iter().map(|h| h.0 as isize).collect() })
}

/// Only for addresses that `guard::url` let through.
pub fn open_url(url: &str) -> Result<()> {
    let url = url.to_string();
    with_shell(move || shell_open(&url))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_names() {
        let list: Vec<(String, String)> = ["Uninstall Foo", "Foo Help Centre", "Foo", "Visual Studio Code", "Notepad++"]
            .iter()
            .map(|n| (n.to_string(), n.to_string()))
            .collect();
        let got = |w| pick(&list, w).map(|a| a.0.as_str());
        assert_eq!(got("foo"), Some("Foo"));
        assert_eq!(got("Foo Help"), Some("Foo Help Centre"));
        assert_eq!(got("code"), Some("Visual Studio Code"));
        assert_eq!(got("cod"), None);
        assert_eq!(got(""), None);
        // Never a path or command line, only what the Start menu lists.
        assert_eq!(got("C:\\Windows\\System32\\cmd.exe"), None);
    }

    #[test]
    fn an_app_has_arrived_only_when_it_is_in_front() {
        // Still in the editor the user came from, even if its title names the app.
        assert!(!arrived(true, true, false, false));
        assert!(!arrived(true, true, false, true));
        // Some other window that was already open.
        assert!(!arrived(false, true, false, false));
        assert!(arrived(false, true, false, true));
        assert!(arrived(true, true, true, false));
        assert!(arrived(false, false, false, false), "a launcher under another name");
    }

    #[test]
    fn start_menu_is_readable() {
        let apps = with_shell(installed).unwrap();
        assert!(apps.len() > 5, "{apps:?}");
    }

    #[test]
    fn this_process_is_known() {
        let (path, elevated) = inspect(std::process::id());
        assert!(path.to_lowercase().ends_with(".exe"));
        assert!(!elevated, "our own rights are never out of reach");
    }
}
