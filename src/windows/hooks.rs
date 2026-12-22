//! Watches for the user's own mouse and keyboard, and reports it to `takeover.rs`.

use super::input::{self, TAG};
use crate::control::Control;
use crate::geom::Point;
use crate::takeover::{Hands, Touch};
use std::cell::RefCell;
use std::sync::mpsc::{channel, Sender};
use std::sync::Arc;
use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
use windows::Win32::UI::WindowsAndMessaging::*;

struct Watch {
    ctl: Arc<Control>,
    hands: Hands,
    tell: Sender<&'static str>,
}

thread_local! {
    /// Windows calls the hooks on the thread that set them.
    static WATCH: RefCell<Option<Watch>> = const { RefCell::new(None) };
}

fn report(touch: Touch, ours: bool, p: Point) {
    WATCH.with_borrow_mut(|w| {
        if let Some(w) = w {
            if let Some(why) = w.hands.judge(&w.ctl, touch, ours, p) {
                let _ = w.tell.send(why);
            }
        }
    });
}

unsafe extern "system" fn on_mouse(code: i32, kind: WPARAM, data: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let e = &*(data.0 as *const MSLLHOOKSTRUCT);
        let touch = match kind.0 as u32 {
            WM_MOUSEMOVE => Some(Touch::Move),
            WM_LBUTTONDOWN | WM_RBUTTONDOWN => Some(Touch::Button),
            _ => None,
        };
        if let Some(t) = touch {
            report(t, e.dwExtraInfo == TAG, Point::new(e.pt.x as f64, e.pt.y as f64));
        }
    }
    CallNextHookEx(None, code, kind, data)
}

unsafe extern "system" fn on_key(code: i32, kind: WPARAM, data: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && matches!(kind.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN) {
        let e = &*(data.0 as *const KBDLLHOOKSTRUCT);
        report(Touch::Key { escape: e.vkCode == VK_ESCAPE.0 as u32 }, e.dwExtraInfo == TAG, input::pointer());
    }
    CallNextHookEx(None, code, kind, data)
}

/// Runs for the life of the app. `stop` gets the reason to show.
pub fn watch(ctl: Arc<Control>, stop: impl Fn(&str) + Send + 'static) {
    let (tell, told) = channel();
    // Windows drops a hook that is slow to return, so the stopping itself happens elsewhere.
    std::thread::spawn(move || {
        while let Ok(why) = told.recv() {
            stop(why);
        }
    });
    std::thread::spawn(move || unsafe {
        WATCH.set(Some(Watch { ctl, hands: Hands::default(), tell }));
        SetTimer(None, 0, 5000, None);
        loop {
            // Windows does not say when it dropped a hook. Setting them again now and then is harmless.
            let hooks = [SetWindowsHookExW(WH_MOUSE_LL, Some(on_mouse), None, 0), SetWindowsHookExW(WH_KEYBOARD_LL, Some(on_key), None, 0)];
            let mut m = MSG::default();
            while GetMessageW(&mut m, None, 0, 0).as_bool() && m.message != WM_TIMER {}
            for h in hooks.into_iter().flatten() {
                let _ = UnhookWindowsHookEx(h);
            }
        }
    });
}
