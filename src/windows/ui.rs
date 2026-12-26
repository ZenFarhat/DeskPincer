//! The panel you type in, the overlay that shows what the agent is doing, and the tray icon.
//! Everything here runs on the main thread; other threads reach it through `post`.

use super::motion::{self, Glide};
use super::paint::{self, font, measure, rect, wide, Canvas, AMBER, INK};
use super::{apps, capture};
use crate::agent::Agent;
use crate::control::{Control, Event, Mark};
use crate::geom::{Point, Rect};
use crate::history::{Entry, History, NOTHING_YET};
use crate::markdown::{self, flow::{self, Face, Page}};
use crate::provider::{self, Provider};
use crate::settings::Settings;
use crate::talk::{self, Panel as _, Talk};
use crate::update::{self, Opening, Rest};
use crate::usage::Usage;
use crate::{mic, trust, voice};
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicIsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows::Win32::UI::Controls::{EM_GETLINECOUNT, EM_SCROLLCARET, EM_SETMARGINS, EM_SETSEL, WM_MOUSELEAVE};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, ReleaseCapture, SetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_ESCAPE, VK_NEXT, VK_PRIOR, VK_RETURN, VK_SHIFT};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const WIDTH: f64 = 460.0;
const PAD: f64 = 16.0;
/// Height of the input row with one line of text in it.
const ROW: f64 = 50.0;
/// The usage line under it.
const FOOT: f64 = 22.0;
const MAX_LINES: i32 = 6;
const MAX_REPLY: f64 = 300.0;
const MAX_HISTORY: f64 = 440.0;
/// Room around the panel for its shadow.
const EDGE: f64 = 14.0;
const ROUND: f64 = 12.0;

const PANEL_CLASS: PCWSTR = w!("DeskPincerPanel");
const EVENTS: u32 = WM_APP + 1;
const TOGGLE: u32 = WM_APP + 2;
const TRAY: u32 = WM_APP + 3;
const SHOW: u32 = WM_APP + 4;
const FRAME: u32 = WM_APP + 5;

const OPEN: usize = 1;
const NEW_CHAT: usize = 2;
const QUIT: usize = 3;
const UPDATE: usize = 4;
const ALLOW_ALL: usize = 5;
const LOW_TOKENS: usize = 6;
const PROVIDER: usize = 10;
const VOICE: usize = 20;
/// The system's choice of microphone. The connected ones follow.
const INPUT: usize = 100;
/// Some providers offer hundreds, so these come last.
const MODEL: usize = 1000;

thread_local! {
    static UI: OnceCell<Ui> = const { OnceCell::new() };
}

/// The panel's window, for other threads.
static PANEL: AtomicIsize = AtomicIsize::new(0);
static QUEUE: Mutex<VecDeque<Job>> = Mutex::new(VecDeque::new());
type Job = Box<dyn FnOnce(&Ui) + Send>;

fn wake(message: u32) {
    let hwnd = PANEL.load(SeqCst);
    if hwnd != 0 {
        let _ = unsafe { PostMessageW(Some(HWND(hwnd as *mut _)), message, WPARAM(0), LPARAM(0)) };
    }
}

pub fn post(e: Event) {
    on_ui(move |ui| ui.handle(e));
}

/// Runs something with the UI, from any thread.
pub fn on_ui(f: impl FnOnce(&Ui) + Send + 'static) {
    QUEUE.lock().unwrap().push_back(Box::new(f));
    wake(EVENTS);
}

pub fn toggle() {
    wake(TOGGLE);
}

/// Asks the copy that is already running to show itself.
pub fn show_running() {
    unsafe {
        if let Ok(hwnd) = FindWindowW(PANEL_CLASS, None) {
            let _ = AllowSetForegroundWindow(apps::pid_of(hwnd));
            let _ = PostMessageW(Some(hwnd), SHOW, WPARAM(0), LPARAM(0));
        }
    }
}

fn with_ui(f: impl FnOnce(&Ui)) {
    UI.with(|ui| {
        if let Some(ui) = ui.get() {
            f(ui)
        }
    });
}

#[derive(Clone, Default)]
struct View {
    reply: String,
    status: Option<String>,
    question: Option<String>,
}

#[derive(Clone, Copy, PartialEq)]
enum Button {
    Stop,
    Allow,
    Deny,
    History,
    Mic,
    AllowAll,
    TurnOff,
    Usage,
    Microphone,
}

const BUTTONS: usize = 9;

#[derive(Clone, Copy, PartialEq)]
enum Style {
    Plain,
    You,
    Step,
    Divider,
}

/// One text in the reply or the history. Positions count from the top of the scrolled content.
struct Item {
    at: RECT,
    bubble: Option<RECT>,
    style: Style,
    text: String,
    /// Replies are drawn from this instead, relative to `at`.
    page: Option<Page>,
}

/// Where everything goes once the panel has reached its full height, counted from its top left corner.
#[derive(Default)]
struct Layout {
    height: i32,
    line: i32,
    /// "All actions are allowed", while they are.
    warning: RECT,
    status: RECT,
    question: RECT,
    content: RECT,
    items: Vec<Item>,
    /// Height of all items together.
    long: i32,
    buttons: Vec<(Button, RECT)>,
}

struct Moves {
    height: Glide,
    /// The whole panel appearing and disappearing.
    alpha: Glide,
    /// The newest text appearing.
    fade: Glide,
    scroll: Glide,
    /// The arrow turning when the history opens.
    open: Glide,
    hover: [Glide; BUTTONS],
    ring: [Glide; 2],
    /// The amber edge and ring appearing and disappearing.
    glow: Glide,
}

impl Moves {
    fn new() -> Self {
        let unit = |pace| Glide::new(0.0, pace, 0.004);
        Moves {
            height: Glide::new(ROW + FOOT, 0.06, 0.5),
            alpha: unit(0.05),
            fade: unit(0.09),
            scroll: Glide::new(0.0, 0.07, 0.5),
            open: unit(0.06),
            hover: [unit(0.04); BUTTONS],
            ring: [Glide::new(0.0, 0.05, 0.5); 2],
            glow: unit(0.09),
        }
    }
}

struct Fonts {
    small: HFONT,
    medium: HFONT,
    reply: HFONT,
    input: HFONT,
    /// For replies, made when first needed.
    faces: RefCell<HashMap<Face, HFONT>>,
    scale: f64,
}

impl Fonts {
    fn new(s: f64) -> Self {
        Fonts { small: font(12.0 * s, 400), medium: font(13.0 * s, 500), reply: font(14.0 * s, 400), input: font(17.0 * s, 400), faces: RefCell::default(), scale: s }
    }

    fn face(&self, f: Face) -> HFONT {
        *self.faces.borrow_mut().entry(f).or_insert_with(|| {
            let size = match f.heading {
                1 => 18.0,
                2 => 16.0,
                3 => 14.5,
                _ if f.code => 13.0,
                _ => 14.0,
            };
            paint::styled_font(size * self.scale, if f.bold { 700 } else { 400 }, f.italic, f.code)
        })
    }
}

impl Drop for Fonts {
    fn drop(&mut self) {
        let faces = self.faces.take();
        for f in [self.small, self.medium, self.reply, self.input].into_iter().chain(faces.into_values()) {
            let _ = unsafe { DeleteObject(f.into()) };
        }
    }
}

type Color = [f64; 3];

#[derive(Clone, Copy)]
struct Colors {
    back: Color,
    text: Color,
    faint: Color,
    line: Color,
    button: Color,
    link: Color,
    brush: HBRUSH,
}

impl Colors {
    /// Follows the light or dark setting for apps.
    fn new() -> Self {
        let (mut light, mut size) = (1u32, 4u32);
        let key = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
        let _ = unsafe { RegGetValueW(HKEY_CURRENT_USER, key, w!("AppsUseLightTheme"), RRF_RT_REG_DWORD, None, Some(&mut light as *mut _ as *mut _), Some(&mut size)) };
        let grey = |v: u8| [v as f64; 3];
        let [back, text, faint, line, button] =
            if light != 0 { [0xFA, 0x1B, 0x6E, 0xDC, 0xE9] } else { [0x2B, 0xF3, 0xA6, 0x44, 0x42] }.map(grey);
        let link = if light != 0 { [0.0, 95.0, 184.0] } else { [118.0, 185.0, 237.0] };
        Colors { back, text, faint, line, button, link, brush: unsafe { CreateSolidBrush(paint::rgb(back)) } }
    }
}

fn mix(a: Color, b: Color, t: f64) -> Color {
    [0, 1, 2].map(|i| a[i] + (b[i] - a[i]) * t.clamp(0.0, 1.0))
}

struct Overlay {
    area: Rect,
    border: bool,
    marks: Vec<Mark>,
    /// Kept so that it can fade without being drawn again.
    picture: Option<Canvas>,
}

pub struct Ui {
    talk: Talk,
    agent: Arc<Agent>,
    ctl: Arc<Control>,
    settings: Arc<Mutex<Settings>>,
    /// Everything you see, drawn as one picture so that it can move smoothly.
    panel: HWND,
    /// Holds the text field. It floats on the bottom row of the panel, which never moves when the panel grows.
    host: HWND,
    input: HWND,
    overlay: HWND,
    ring: HWND,
    icon: HICON,
    taskbar_created: u32,
    scale: Cell<f64>,
    fonts: RefCell<Fonts>,
    colors: Cell<Colors>,
    view: RefCell<View>,
    history: RefCell<History>,
    expanded: Cell<bool>,
    layout: RefCell<Layout>,
    moves: RefCell<Moves>,
    smooth: Cell<bool>,
    /// Meant to be visible, although it may still be fading.
    shown: Cell<bool>,
    /// Left and bottom edge of the panel on the screen.
    anchor: Cell<(i32, i32)>,
    /// True while we move the panel ourselves, as opposed to the user dragging it.
    placing: Cell<bool>,
    hovered: Cell<Option<Button>>,
    pressed: Cell<Option<Button>>,
    changed: Cell<bool>,
    /// Lines in the text field that there is room for.
    lines: Cell<i32>,
    spent: RefCell<Usage>,
    /// The panel explains the usage instead of showing the last reply.
    explaining: Cell<bool>,
    /// Windows does not let us use the microphone, and a button opens the page for it.
    needs_mic: Cell<bool>,
    last_step: Cell<Instant>,
    last_draw: Cell<Instant>,
    begun: Instant,
    drawn: RefCell<Overlay>,
    account: RefCell<String>,
    providers: RefCell<(Vec<(Provider, bool)>, Provider)>,
    /// ID and title, and the one in use.
    models: RefCell<(Vec<(String, String)>, String)>,
}

pub fn run(agent: Arc<Agent>, ctl: Arc<Control>, settings: Arc<Mutex<Settings>>, opening: Opening, startup_note: Option<String>) {
    let ui = match Ui::build(agent.clone(), ctl, settings) {
        Ok(ui) => ui,
        Err(e) => {
            let text = HSTRING::from(format!("DeskPincer could not start: {e}"));
            unsafe { MessageBoxW(None, &text, w!("DeskPincer"), MB_ICONERROR) };
            return;
        }
    };
    UI.with(|cell| {
        let _ = cell.set(ui);
    });
    with_ui(|ui| {
        PANEL.store(ui.panel.0 as isize, SeqCst);
        ui.tray(NIM_ADD);
        motion::start(|| wake(FRAME));
        ui.place();
        ui.arrange();
        match opening {
            Opening::Focused => ui.show(),
            Opening::Visible => ui.appear(),
            Opening::Hidden => {}
        }
        if let Some(note) = startup_note {
            ui.handle(Event::Problem(note));
        }
    });
    wake(EVENTS);
    agent.warm_up();
    let mut m = MSG::default();
    unsafe {
        while GetMessageW(&mut m, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&m);
            DispatchMessageW(&m);
        }
    }
}

fn load_icon() -> Option<HICON> {
    let side = unsafe { GetSystemMetrics(SM_CXSMICON) }.max(16) as u32;
    let image = image::load_from_memory(include_bytes!("../../icons/icon.png")).ok()?;
    let small = image.resize_exact(side, side, image::imageops::FilterType::Triangle).to_rgba8();
    let bgra: Vec<u8> = small.pixels().flat_map(|p| [p[2], p[1], p[0], p[3]]).collect();
    let mask = vec![0u8; (side * side) as usize];
    unsafe { CreateIcon(None, side as i32, side as i32, 1, 32, mask.as_ptr(), bgra.as_ptr()) }.ok()
}

fn client(hwnd: HWND) -> RECT {
    let mut r = RECT::default();
    let _ = unsafe { GetClientRect(hwnd, &mut r) };
    r
}

fn within(r: &RECT, x: i32, y: i32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

fn window_rect(hwnd: HWND) -> RECT {
    let mut r = RECT::default();
    let _ = unsafe { GetWindowRect(hwnd, &mut r) };
    r
}

fn set_text(hwnd: HWND, text: &str) {
    let _ = unsafe { SetWindowTextW(hwnd, &HSTRING::from(text)) };
}

fn text_in(hwnd: HWND) -> String {
    unsafe {
        let mut buf = vec![0u16; GetWindowTextLengthW(hwnd) as usize + 1];
        let n = GetWindowTextW(hwnd, &mut buf);
        String::from_utf16_lossy(&buf[..n as usize])
    }
}

impl talk::Panel for Ui {
    fn talk(&self) -> &Talk {
        &self.talk
    }

    fn control(&self) -> &Control {
        &self.ctl
    }

    fn warn(&self, question: &str, text: &str, _yes: &str) -> bool {
        // Windows names these buttons itself. "No" is the one that Enter presses.
        let text = HSTRING::from(format!("{question}\n\n{text}"));
        let style = MB_YESNO | MB_DEFBUTTON2 | MB_ICONWARNING | MB_TOPMOST | MB_SETFOREGROUND;
        unsafe { MessageBoxW(None, &text, w!("DeskPincer"), style) == IDYES }
    }

    fn say(&self, text: String) {
        self.history.borrow_mut().add(Entry::Note(text.clone()));
        self.needs_mic.set(text == mic::NOT_ALLOWED);
        self.explaining.set(false);
        self.view.borrow_mut().reply = text;
        self.moves.borrow_mut().fade.jump(0.0);
        self.arrange();
        self.raise();
    }

    fn appear(&self) {
        self.raise();
        self.publish_frame();
    }

    /// Stays visible but hands the keyboard back to the app underneath.
    fn let_go(&self) {
        if self.has_keyboard() {
            if let Some(h) = apps::front_hwnd() {
                apps::activate(h);
            }
        }
        self.ctl.panel_has_keyboard.store(self.has_keyboard(), SeqCst);
    }

    fn field_is_empty(&self) -> bool {
        text_in(self.input).trim().is_empty()
    }

    fn answer(&self, yes: bool) {
        self.history.borrow_mut().answered(yes, self.view.borrow().question.as_deref());
        self.ctl.answer(yes);
    }

    fn send(&self, text: String) {
        self.history.borrow_mut().add(Entry::You(text.clone()));
        self.agent.send(text);
    }

    fn show_voice(&self) {
        // The hint is painted by the text field, the button by the panel.
        let _ = unsafe { InvalidateRect(Some(self.input), None, true) };
        // Turning the questions off or on again takes a row.
        self.arrange();
    }
}

impl Ui {
    /// Whether a restart would get in nobody's way. None if it would. If the user asked for it, only work counts.
    pub fn rest(&self, asked: bool) -> Option<Rest> {
        let idle = !self.ctl.busy.load(SeqCst) && !self.ctl.confirming.load(SeqCst) && !self.talk.is_on() && !self.talk.is_downloading();
        let rest = Rest { conversation: !self.history.borrow().entries().is_empty(), visible: unsafe { IsWindowVisible(self.panel) }.as_bool() };
        // Someone may still be reading.
        (idle && (asked || self.field_is_empty() && !(rest.conversation && rest.visible))).then_some(rest)
    }

    /// The window's end does the rest.
    pub fn quit(&self) {
        let _ = unsafe { DestroyWindow(self.panel) };
    }

    fn build(agent: Arc<Agent>, ctl: Arc<Control>, settings: Arc<Mutex<Settings>>) -> windows::core::Result<Ui> {
        unsafe {
            let module = GetModuleHandleW(None)?.into();
            let icon = load_icon().unwrap_or_default();
            let class = |name, procedure, style| WNDCLASSW {
                lpfnWndProc: Some(procedure),
                hInstance: module,
                lpszClassName: name,
                hIcon: icon,
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                style,
                ..Default::default()
            };
            RegisterClassW(&class(PANEL_CLASS, panel_proc, WNDCLASS_STYLES(0)));
            RegisterClassW(&class(w!("DeskPincerOverlay"), glass_proc, WNDCLASS_STYLES(0)));
            RegisterClassW(&class(w!("DeskPincerInput"), host_proc, WNDCLASS_STYLES(0)));

            let style = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED;
            let panel = CreateWindowExW(style | WS_EX_NOACTIVATE, PANEL_CLASS, w!("DeskPincer"), WS_POPUP, 0, 0, 10, 10, None, None, Some(module), None)?;
            let host = CreateWindowExW(style, w!("DeskPincerInput"), w!("DeskPincer input"), WS_POPUP | WS_CLIPCHILDREN, 0, 0, 10, 10, Some(panel), None, Some(module), None)?;
            SetLayeredWindowAttributes(host, COLORREF(0), 0, LWA_ALPHA)?;
            let style = WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE((ES_MULTILINE | ES_AUTOVSCROLL) as u32);
            let input = CreateWindowExW(WINDOW_EX_STYLE(0), w!("EDIT"), w!("What should I do?"), style, 0, 0, 10, 10, Some(host), None, Some(module), None)?;
            set_text(input, "");
            let _ = SetWindowSubclass(input, Some(edit_proc), 1, 0);

            // The overlay never takes a click.
            let glass = |title| {
                let style = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE;
                CreateWindowExW(style, w!("DeskPincerOverlay"), title, WS_POPUP, 0, 0, 10, 10, None, None, Some(module), None)
            };
            let overlay = glass(w!("DeskPincer overlay"))?;
            let ring = glass(w!("DeskPincer pointer"))?;
            if !super::developing() {
                for h in [panel, host, overlay, ring] {
                    // Needs Windows 10 version 2004. Before that our windows show up in screenshots.
                    let _ = SetWindowDisplayAffinity(h, WDA_EXCLUDEFROMCAPTURE);
                }
            }
            let ui = Ui {
                talk: Talk::new(agent.clone(), ctl.clone(), settings.clone()),
                agent, ctl, settings, panel, host, input, overlay, ring, icon,
                taskbar_created: RegisterWindowMessageW(w!("TaskbarCreated")),
                scale: Cell::new(1.0),
                fonts: RefCell::new(Fonts::new(1.0)),
                colors: Cell::new(Colors::new()),
                view: RefCell::default(),
                history: RefCell::default(),
                expanded: Cell::new(false),
                layout: RefCell::default(),
                moves: RefCell::new(Moves::new()),
                smooth: Cell::new(motion::wanted()),
                shown: Cell::new(false),
                anchor: Cell::new((0, 0)),
                placing: Cell::new(false),
                hovered: Cell::new(None),
                pressed: Cell::new(None),
                changed: Cell::new(false),
                lines: Cell::new(1),
                spent: RefCell::default(),
                explaining: Cell::new(false),
                needs_mic: Cell::new(false),
                last_step: Cell::new(Instant::now()),
                last_draw: Cell::new(Instant::now()),
                begun: Instant::now(),
                drawn: RefCell::new(Overlay { area: Rect::default(), border: false, marks: vec![], picture: None }),
                account: RefCell::new("Connecting…".into()),
                providers: RefCell::new((vec![], Provider::Claude)),
                models: RefCell::default(),
            };
            ui.rescale();
            Ok(ui)
        }
    }

    fn px(&self, v: f64) -> i32 {
        (v * self.scale.get()).round() as i32
    }

    fn rescale(&self) {
        let s = unsafe { GetDpiForWindow(self.panel) }.max(96) as f64 / 96.0;
        self.scale.set(s);
        let fonts = Fonts::new(s);
        unsafe {
            SendMessageW(self.input, WM_SETFONT, Some(WPARAM(fonts.input.0 as usize)), Some(LPARAM(1)));
            let margins = WPARAM((EC_LEFTMARGIN | EC_RIGHTMARGIN) as usize);
            SendMessageW(self.input, EM_SETMARGINS, Some(margins), Some(LPARAM(0)));
        }
        // The old fonts go only now, when nothing uses them any more.
        self.fonts.replace(fonts);
    }

    fn tray(&self, action: NOTIFY_ICON_MESSAGE) {
        let mut d = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.panel,
            uID: 1,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: TRAY,
            hIcon: self.icon,
            ..Default::default()
        };
        for (to, from) in d.szTip.iter_mut().zip(wide("DeskPincer")) {
            *to = from;
        }
        let _ = unsafe { Shell_NotifyIconW(action, &d) };
    }

    fn menu(&self) {
        let inputs = mic::inputs();
        // The list may change while the menu is open.
        let offered = self.models.borrow().clone();
        // For the next time the menu opens.
        self.agent.look_for_providers();
        let picked = unsafe {
            let (Ok(menu), Ok(providers), Ok(models), Ok(voices)) = (CreatePopupMenu(), CreatePopupMenu(), CreatePopupMenu(), CreatePopupMenu()) else { return };
            let add = |m: HMENU, flags, id, title: &str| {
                let _ = AppendMenuW(m, flags, id, &HSTRING::from(title));
            };
            {
                let (list, current) = &*self.providers.borrow();
                for (n, p) in provider::ALL.into_iter().enumerate() {
                    let tick = if p == *current { MF_STRING | MF_CHECKED } else { MF_STRING };
                    if list.contains(&(p, true)) {
                        add(providers, tick, PROVIDER + n, p.name());
                    } else {
                        add(providers, tick | MF_GRAYED, PROVIDER + n, &format!("{} (not installed)", p.name()));
                    }
                }
            }
            for (n, (id, title)) in offered.0.iter().enumerate() {
                add(models, if *id == offered.1 { MF_STRING | MF_CHECKED } else { MF_STRING }, MODEL + n, &title.replace('&', "&&"));
            }
            if offered.0.is_empty() {
                add(models, MF_STRING | MF_GRAYED, 0, "Not known yet");
            }
            let chosen = self.talk.chosen();
            for (n, model) in voice::MODELS.iter().enumerate() {
                add(voices, if chosen.as_deref() == Some(model.id) { MF_STRING | MF_CHECKED } else { MF_STRING }, VOICE + n, &model.title());
            }
            // One that is unplugged is not listed; until it is back, the default is used.
            let input = self.settings.lock().unwrap().voice_input.clone();
            let input = inputs.iter().position(|i| Some(&i.id) == input.as_ref());
            let mark = |on| if on { MF_STRING | MF_CHECKED } else { MF_STRING };
            add(voices, MF_SEPARATOR, 0, "");
            add(voices, MF_STRING | MF_GRAYED, 0, "Microphone");
            add(voices, mark(input.is_none()), INPUT, "Windows default");
            for (n, i) in inputs.iter().enumerate() {
                // A single & would underline the next letter.
                add(voices, mark(input == Some(n)), INPUT + 1 + n, &i.name.replace('&', "&&"));
            }
            add(menu, MF_STRING | MF_GRAYED, 0, &self.account.borrow());
            add(menu, MF_SEPARATOR, 0, "");
            add(menu, MF_STRING, OPEN, "Open DeskPincer");
            add(menu, MF_STRING, NEW_CHAT, "New Conversation");
            add(menu, MF_POPUP, providers.0 as usize, "Provider");
            add(menu, MF_POPUP, models.0 as usize, "Model");
            add(menu, MF_POPUP, voices.0 as usize, "Voice");
            add(menu, mark(self.ctl.low_tokens.load(SeqCst)), LOW_TOKENS, "Low Token Usage");
            let usable = if trust::available(self) { MENU_ITEM_FLAGS(0) } else { MF_GRAYED };
            add(menu, mark(self.ctl.allow_all.load(SeqCst)) | usable, ALLOW_ALL, trust::TITLE);
            add(menu, MF_SEPARATOR, 0, "");
            add(menu, MF_STRING, UPDATE, &update::menu_title());
            add(menu, MF_STRING, QUIT, "Quit DeskPincer");
            let mut p = POINT::default();
            let _ = GetCursorPos(&mut p);
            // Windows only closes the menu on a click elsewhere if we are in front.
            let _ = SetForegroundWindow(self.host);
            let picked = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON, p.x, p.y, None, self.host, None);
            let _ = DestroyMenu(menu);
            picked.0 as usize
        };
        match picked {
            OPEN => self.show(),
            NEW_CHAT => {
                self.agent.reset();
                self.show();
            }
            QUIT => self.quit(),
            UPDATE => {
                self.let_go();
                update::check(self);
            }
            LOW_TOKENS => {
                self.agent.choose_low_tokens(!self.ctl.low_tokens.load(SeqCst));
                self.let_go();
            }
            ALLOW_ALL => {
                trust::toggle(self);
                self.let_go();
            }
            n if (PROVIDER..PROVIDER + provider::ALL.len()).contains(&n) => self.agent.choose_provider(provider::ALL[n - PROVIDER]),
            n if (MODEL..MODEL + offered.0.len()).contains(&n) => self.agent.choose_model(&offered.0[n - MODEL].0),
            n if (VOICE..VOICE + voice::MODELS.len()).contains(&n) => {
                self.let_go();
                talk::pick(self, &voice::MODELS[n - VOICE]);
            }
            n if (INPUT..=INPUT + inputs.len()).contains(&n) => {
                self.let_go();
                talk::pick_input(self, n.checked_sub(INPUT + 1).map(|n| inputs[n].id.clone()));
            }
            _ => self.let_go(),
        }
    }

    /// Puts the panel at the bottom centre of the main display.
    fn place(&self) {
        let mut area = RECT::default();
        let _ = unsafe { SystemParametersInfoW(SPI_GETWORKAREA, 0, Some(&mut area as *mut _ as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)) };
        self.anchor.set((area.left + (area.right - area.left - self.px(WIDTH)) / 2, area.bottom - self.px(36.0)));
        self.place_input();
    }

    fn place_input(&self) {
        let (left, bottom) = self.anchor.get();
        let line = measure(self.fonts.borrow().input, "Ag", 1000).1;
        let (row, width) = (self.px(ROW), self.px(WIDTH - 2.0 * PAD - 68.0));
        // Further lines grow upwards, away from the usage line.
        let (bottom, tall) = (bottom - self.px(FOOT) - (row - line) / 2, line * self.lines.get());
        unsafe {
            let _ = SetWindowPos(self.host, None, left + self.px(PAD), bottom - tall, width, tall, SWP_NOACTIVATE | SWP_NOZORDER);
            let _ = MoveWindow(self.input, 0, 0, width, tall, true);
        }
    }

    /// Makes room for what is typed, up to a few lines. Beyond that the field scrolls.
    fn typed(&self) {
        let lines = unsafe { SendMessageW(self.input, EM_GETLINECOUNT, None, None) }.0.clamp(1, MAX_LINES as isize) as i32;
        if self.lines.replace(lines) != lines {
            self.place_input();
            self.arrange();
            // What scrolled away while there was less room comes back.
            unsafe { SendMessageW(self.input, EM_SCROLLCARET, None, None) };
        }
    }

    fn is_visible(&self) -> bool {
        self.shown.get()
    }

    fn has_keyboard(&self) -> bool {
        unsafe { GetForegroundWindow() == self.host }
    }

    /// Shows the panel above everything else without taking the keyboard.
    fn raise(&self) {
        self.shown.set(true);
        self.moves.borrow_mut().alpha.to = 1.0;
        self.draw_panel();
        self.lift();
        self.animate();
    }

    /// The panel goes on top, and the text field on top of the panel.
    fn lift(&self) {
        for h in [self.panel, self.host] {
            let _ = unsafe { SetWindowPos(h, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW) };
        }
    }

    fn show(&self) {
        // The display it was on may have been unplugged.
        let (left, bottom) = self.anchor.get();
        let row = RECT { left, top: bottom - self.px(ROW), right: left + self.px(WIDTH), bottom };
        if unsafe { MonitorFromRect(&row, MONITOR_DEFAULTTONULL) }.is_invalid() {
            self.place();
        }
        apps::remember_front();
        self.raise();
        apps::activate(self.host);
        let _ = unsafe { SetFocus(Some(self.input)) };
    }

    fn hide(&self) {
        self.let_go();
        self.shown.set(false);
        self.publish_frame();
        self.moves.borrow_mut().alpha.to = 0.0;
        self.show_marks(vec![]);
        self.animate();
    }

    fn toggle(&self) {
        if self.is_visible() && self.has_keyboard() {
            self.escape()
        } else {
            self.show()
        }
    }

    fn escape(&self) {
        if self.ctl.busy.load(SeqCst) || self.ctl.just_stopped() {
            self.let_go()
        } else if !talk::stop(self) {
            self.hide()
        }
    }

    fn submit(&self) {
        let text = text_in(self.input).replace("\r\n", "\n");
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        set_text(self.input, "");
        self.typed();
        self.let_go();
        self.send(text.to_string());
    }

    fn click(&self, b: Button) {
        match b {
            Button::Stop => self.agent.stop("Stopped."),
            Button::Allow => self.answer(true),
            Button::Deny => self.answer(false),
            Button::AllowAll | Button::TurnOff => trust::toggle(self),
            Button::Microphone => {
                let _ = apps::open_url("ms-settings:privacy-microphone");
            }
            Button::Usage => {
                self.expanded.set(false);
                self.explaining.set(!self.explaining.get());
                self.moves.borrow_mut().fade.jump(0.0);
                self.arrange();
            }
            Button::Mic => talk::press(self),
            Button::History => {
                self.explaining.set(false);
                self.expanded.set(!self.expanded.get());
                self.layout.borrow_mut().long = 0;
                self.moves.borrow_mut().fade.jump(0.0);
                self.arrange();
                let mut m = self.moves.borrow_mut();
                // Opens at the newest message, without racing past the older ones.
                let end = m.scroll.to;
                m.scroll.jump(end);
            }
        }
    }

    fn handle(&self, e: Event) {
        let mut view = self.view.borrow().clone();
        let mut raise = false;
        self.history.borrow_mut().record(&e);
        if matches!(e, Event::Working(_) | Event::Reply(_) | Event::Stopped(_) | Event::Problem(_)) {
            self.needs_mic.set(false);
        }
        if matches!(e, Event::Reply(_) | Event::Stopped(_) | Event::Problem(_)) {
            self.explaining.set(false);
        }
        match e {
            Event::Working(what) => {
                if view.status.is_none() {
                    view.reply.clear();
                }
                view.status = Some(what);
            }
            Event::Reply(text) => view.reply = text,
            Event::Failed(_) => {}
            Event::Idle => {
                view.status = None;
                raise = !view.reply.is_empty() && !self.is_visible();
            }
            Event::Stopped(why) => {
                view.status = None;
                view.question = None;
                view.reply = format!("{why} Tell me when to go on, or what to do instead.");
            }
            Event::Problem(text) => {
                view.status = None;
                view.question = None;
                view.reply = text;
                raise = true;
            }
            Event::Confirm(q) => {
                view.question = Some(q);
                raise = true;
                let _ = unsafe { windows::Win32::System::Diagnostics::Debug::MessageBeep(MB_ICONASTERISK) };
            }
            Event::ConfirmClosed => view.question = None,
            Event::Pointer(x, y) => return self.move_ring(x, y),
            Event::Marks(marks) => return self.show_marks(marks),
            Event::PassThrough(on) => {
                for h in [self.panel, self.host] {
                    unsafe {
                        let style = GetWindowLongPtrW(h, GWL_EXSTYLE);
                        let bit = WS_EX_TRANSPARENT.0 as isize;
                        SetWindowLongPtrW(h, GWL_EXSTYLE, if on { style | bit } else { style & !bit });
                    }
                }
                return;
            }
            Event::Providers(list, current) => {
                self.providers.replace((list, current));
                return;
            }
            Event::Models(list, current) => {
                self.models.replace((list, current));
                return;
            }
            Event::Usage(now) => {
                self.spent.replace(now);
                return self.arrange();
            }
            Event::Account(text) => {
                self.account.replace(text);
                return;
            }
        }
        let working = view.status.is_some();
        if !self.expanded.get() && view.reply != self.view.borrow().reply {
            self.moves.borrow_mut().fade.jump(0.0);
        }
        self.view.replace(view);
        self.arrange();
        if raise {
            self.raise();
        }
        self.show_control(working);
    }

    /// The texts in the scrolling part, and their height together.
    fn items(&self, inner: i32) -> (Vec<Item>, i32) {
        let px = |v| self.px(v);
        let fonts = self.fonts.borrow();
        let (small, reply) = (fonts.small, fonts.reply);
        let ruler = paint::Ruler::new();
        let mut items = vec![];
        let mut y = 0;
        let mut add = |style, text: &str| {
            let page = (style == Style::Plain).then(|| flow::lay_out(&markdown::parse(text), inner, self.scale.get(), |t, f| ruler.size(fonts.face(f), t)));
            let text = text.replace("\r\n", "\n").replace('\n', "\r\n");
            let (font, room) = match style {
                Style::Plain => (reply, inner),
                Style::You => (reply, inner * 4 / 5 - px(24.0)),
                Style::Step | Style::Divider => (small, inner - px(14.0)),
            };
            let (w, h) = page.as_ref().map_or_else(|| measure(font, &text, room), |p| (room, p.height));
            let close = style == Style::Step && matches!(items.last(), Some(Item { style: Style::Step, .. }));
            if !items.is_empty() {
                y += if close { px(3.0) } else { px(12.0) };
            }
            let item = match style {
                Style::You => {
                    let w = w.min(room);
                    let bubble = RECT { left: inner - w - px(24.0), top: y, right: inner, bottom: y + h + px(14.0) };
                    Item { at: RECT { left: bubble.left + px(12.0), top: y + px(7.0), right: inner - px(12.0), bottom: y + px(7.0) + h }, bubble: Some(bubble), style, text, page }
                }
                Style::Plain | Style::Divider => Item { at: RECT { left: 0, top: y, right: inner, bottom: y + h }, bubble: None, style, text, page },
                Style::Step => Item { at: RECT { left: px(14.0), top: y, right: inner, bottom: y + h }, bubble: None, style, text, page },
            };
            y = item.bubble.unwrap_or(item.at).bottom;
            items.push(item);
        };
        if self.expanded.get() {
            let history = self.history.borrow();
            if history.entries().is_empty() {
                add(Style::Step, NOTHING_YET);
            }
            for e in history.entries() {
                match e {
                    Entry::You(t) => add(Style::You, t),
                    Entry::Reply(t) => add(Style::Plain, t),
                    Entry::Step(t) | Entry::Note(t) => add(Style::Step, t),
                    Entry::NewConversation => add(Style::Divider, "New conversation"),
                }
            }
        } else if self.explaining.get() {
            add(Style::Plain, &self.spent.borrow().details());
        } else if !self.view.borrow().reply.is_empty() {
            add(Style::Plain, &self.view.borrow().reply);
        }
        (items, y)
    }

    /// Works out where everything goes: whatever is currently needed, stacked above the input row.
    fn arrange(&self) {
        let view = self.view.borrow().clone();
        let px = |v| self.px(v);
        let (width, pad) = (px(WIDTH), px(PAD));
        let inner = width - 2 * pad;
        let medium = self.fonts.borrow().medium;
        let button = |title: &str| measure(medium, title, 1000).0 + px(28.0);
        let tall = px(28.0);
        let (items, long) = self.items(inner);
        let mut l = Layout { items, long, ..Default::default() };
        let mut y = 0;

        if !l.items.is_empty() {
            let (left, bottom) = self.anchor.get();
            let room = capture::display(Point::new(left as f64, bottom as f64 - 1.0)).size.height * 0.6;
            let most = if self.expanded.get() || self.explaining.get() { px(MAX_HISTORY).min(room as i32) } else { px(MAX_REPLY) };
            y += px(14.0);
            l.content = RECT { left: pad, top: y, right: pad + inner, bottom: y + long.min(most) };
            y = l.content.bottom + px(if view.status.is_some() && view.question.is_none() { 4.0 } else { 14.0 });
        }
        if let Some(q) = &view.question {
            y += px(12.0);
            let h = measure(medium, q, inner).1.min(px(120.0));
            l.question = RECT { left: pad, top: y, right: pad + inner, bottom: y + h };
            y += h + px(10.0);
            let (a, d) = (button(ALLOW), button(DENY));
            let right = width - pad;
            l.buttons.push((Button::Allow, RECT { left: right - a, top: y, right, bottom: y + tall }));
            let right = right - a - px(8.0);
            let all = button(trust::BUTTON);
            l.buttons.push((Button::AllowAll, RECT { left: right - all, top: y, right, bottom: y + tall }));
            l.buttons.push((Button::Deny, RECT { left: pad, top: y, right: pad + d, bottom: y + tall }));
            y += tall + px(12.0);
        } else if view.status.is_some() {
            let b = button(STOP);
            let top = y + (px(40.0) - tall) / 2;
            l.buttons.push((Button::Stop, RECT { left: width - pad - b, top, right: width - pad, bottom: top + tall }));
            l.status = RECT { left: pad, top: y, right: width - pad - b - px(12.0), bottom: y + px(40.0) };
            y += px(40.0);
        }
        if self.needs_mic.get() {
            l.buttons.push((Button::Microphone, RECT { left: pad, top: y, right: pad + button(MICROPHONE), bottom: y + tall }));
            y += tall + px(12.0);
        }
        if self.ctl.allow_all.load(SeqCst) {
            let b = button(trust::OFF);
            l.buttons.push((Button::TurnOff, RECT { left: width - pad - b, top: y, right: width - pad, bottom: y + tall }));
            l.warning = RECT { left: pad, top: y, right: width - pad - b - px(12.0), bottom: y + tall };
            y += tall + px(6.0);
        }
        l.line = y;
        let one = measure(self.fonts.borrow().input, "Ag", 1000).1;
        let row = px(ROW) + one * (self.lines.get() - 1);
        l.height = y + row + px(FOOT);
        l.buttons.push((Button::Usage, RECT { left: pad, top: y + row - px(4.0), right: width - pad, bottom: l.height - px(6.0) }));
        let top = y + row - px(ROW) + (px(ROW) - tall) / 2;
        let right = width - pad + px(6.0);
        l.buttons.push((Button::History, RECT { left: right - tall, top, right, bottom: top + tall }));
        let right = right - tall - px(4.0);
        l.buttons.push((Button::Mic, RECT { left: right - tall, top, right, bottom: top + tall }));

        {
            let mut m = self.moves.borrow_mut();
            let old = self.layout.borrow();
            let was_at_end = m.scroll.to >= (old.long - (old.content.bottom - old.content.top)) as f64 - 4.0;
            let end = (l.long - (l.content.bottom - l.content.top)).max(0) as f64;
            // New messages scroll into view, unless the user is reading further up. A reply starts at its top.
            m.scroll.to = if !self.expanded.get() { 0.0 } else if was_at_end { end } else { m.scroll.to.min(end) };
            if self.expanded.get() && l.items.len() > old.items.len() {
                m.fade.jump(0.0);
            }
            m.fade.to = 1.0;
            m.height.to = l.height as f64;
            m.open.to = self.expanded.get() as u8 as f64;
        }
        self.layout.replace(l);
        self.publish_frame();
        self.changed.set(true);
        self.animate();
    }

    fn publish_frame(&self) {
        let ((left, bottom), h) = (self.anchor.get(), self.layout.borrow().height);
        let frame = rect(left as f64, (bottom - h) as f64, self.px(WIDTH) as f64, h as f64);
        // Includes the shadow, which would catch clicks as well.
        let edge = self.px(EDGE) as f64;
        let frame = rect(frame.origin.x - edge, frame.origin.y - edge, frame.size.width + 2.0 * edge, frame.size.height + 2.0 * edge);
        *self.ctl.panel_frame.lock().unwrap() = self.is_visible().then_some(frame);
    }

    /// Lets everything glide to its place, or puts it there if the user turned animations off.
    fn animate(&self) {
        if self.smooth.get() {
            motion::run(true);
        } else {
            self.advance(1000.0);
        }
    }

    fn frame(&self) {
        // After a pause the first step is an ordinary one.
        let dt = self.last_step.replace(Instant::now()).elapsed().as_secs_f64().clamp(0.001, 0.034);
        self.advance(dt);
        motion::drawn();
    }

    fn advance(&self, dt: f64) {
        let (panel, ring, glow, gone) = {
            let mut m = self.moves.borrow_mut();
            let mut panel = self.changed.take();
            let Moves { height, alpha, fade, scroll, open, hover, .. } = &mut *m;
            for g in [height, alpha, fade, scroll, open].into_iter().chain(hover) {
                panel |= g.step(dt);
            }
            let ring = m.ring[0].step(dt) | m.ring[1].step(dt);
            (panel, ring, m.glow.step(dt), m.alpha.now == 0.0 && !self.shown.get())
        };
        let working = self.shown.get() && self.view.borrow().status.is_some() && self.view.borrow().question.is_none();
        if panel || (working && self.smooth.get() && self.last_draw.get().elapsed() > Duration::from_millis(33)) {
            self.draw_panel();
        }
        if ring || glow {
            self.draw_ring();
        }
        if glow {
            self.show_overlay();
        }
        if gone && unsafe { IsWindowVisible(self.panel) }.as_bool() {
            for h in [self.host, self.panel] {
                let _ = unsafe { ShowWindow(h, SW_HIDE) };
            }
        }
        if !(panel || ring || glow || (working && self.smooth.get())) {
            motion::run(false);
        }
    }

    fn draw_panel(&self) {
        self.last_draw.set(Instant::now());
        let view = self.view.borrow().clone();
        let c = self.colors.get();
        let l = self.layout.borrow();
        let fonts = self.fonts.borrow();
        let (height, alpha, fade, scroll, open, hover) = {
            let m = self.moves.borrow();
            (m.height.now.round() as i32, m.alpha.now, m.fade.now, m.scroll.now.round() as i32, m.open.now, m.hover.map(|h| h.now))
        };
        let s = self.scale.get();
        let (width, edge) = (self.px(WIDTH), self.px(EDGE));
        let Some(mut p) = Canvas::new(width + 2 * edge, height + 2 * edge) else { return };
        let body = rect(edge as f64, edge as f64, width as f64, height as f64);
        p.shadow(body, ROUND * s, edge as f64, 0.22);
        p.round_box(body, ROUND * s, None, c.back, 1.0);
        p.round_box(rect(edge as f64 + 0.5, edge as f64 + 0.5, width as f64 - 1.0, height as f64 - 1.0), ROUND * s, Some(1.0), c.line, 1.0);

        // Everything hangs from the bottom edge, so it stands still while the top edge moves.
        let down = edge + height - l.height;
        let shift = |r: RECT| RECT { left: r.left + edge, top: r.top + down, right: r.right + edge, bottom: r.bottom + down };
        let boxed = |r: RECT| rect(r.left as f64, r.top as f64, (r.right - r.left) as f64, (r.bottom - r.top) as f64);
        let inside = RECT { left: edge + 1, top: edge + 1, right: edge + width - 1, bottom: edge + height - 1 };

        let mut window = shift(l.content);
        window.top = window.top.max(inside.top);
        if window.bottom > window.top {
            p.clip(Some(window));
            let last = l.items.len().saturating_sub(1);
            for (n, item) in l.items.iter().enumerate() {
                // The newest text fades in and rises a little.
                let t = if n == last || !self.expanded.get() || open < 1.0 { fade } else { 1.0 };
                let rise = ((1.0 - t) * 8.0 * s) as i32;
                let place = |r: RECT| {
                    let r = shift(RECT { left: r.left + l.content.left, top: r.top + l.content.top - scroll, right: r.right + l.content.left, bottom: r.bottom + l.content.top - scroll });
                    RECT { top: r.top + rise, bottom: r.bottom + rise, ..r }
                };
                let at = place(item.at);
                if at.bottom + self.px(10.0) < window.top || at.top - self.px(10.0) > window.bottom {
                    continue;
                }
                if let Some(b) = item.bubble {
                    p.round_box(boxed(place(b)), 10.0 * s, None, c.button, t);
                }
                let wrap = DT_WORDBREAK | DT_EDITCONTROL;
                if let Some(page) = &item.page {
                    for b in &page.panels {
                        let r = rect((at.left + b.x) as f64, (at.top + b.y) as f64, b.w as f64, (b.h as f64).max(1.0));
                        p.round_box(r, if b.h > 0 { 5.0 * s } else { 0.0 }, None, if b.h > 0 { c.button } else { c.line }, t);
                    }
                    for run in &page.runs {
                        let to = RECT { left: at.left + run.x, top: at.top + run.y, right: at.left + run.x + run.w + 1, bottom: at.top + run.y + run.h };
                        if to.bottom < window.top || to.top > window.bottom {
                            continue;
                        }
                        let color = if run.link.is_some() { c.link } else { c.text };
                        p.write(&run.text, fonts.face(run.face), mix(c.back, color, t), to, DT_SINGLELINE | DT_NOCLIP);
                        if run.link.is_some() {
                            p.round_box(rect(to.left as f64, to.bottom as f64 - 2.0 * s, run.w as f64, s.max(1.0)), 0.0, None, mix(c.back, color, t), 1.0);
                        }
                    }
                    continue;
                }
                match item.style {
                    Style::Plain | Style::You => p.write(&item.text, fonts.reply, mix(c.back, c.text, t), at, wrap),
                    Style::Step => {
                        let (x, y) = (at.left as f64 - 10.0 * s, at.top as f64 + 8.0 * s);
                        p.round_box(rect(x - 1.5 * s, y - 1.5 * s, 3.0 * s, 3.0 * s), 1.5 * s, None, c.faint, t);
                        p.write(&item.text, fonts.small, mix(c.back, c.faint, t), at, wrap);
                    }
                    Style::Divider => p.write(&item.text, fonts.small, mix(c.back, c.faint, t), at, DT_SINGLELINE | DT_CENTER),
                }
            }
            p.clip(None);
            let view_height = l.content.bottom - l.content.top;
            if l.long > view_height {
                let part = view_height as f64 / l.long as f64;
                let long = (view_height as f64 * part).max(24.0 * s);
                let run = view_height as f64 - long;
                let y = (l.content.top + down) as f64 + run * scroll as f64 / (l.long - view_height) as f64;
                p.clip(Some(RECT { left: inside.left, right: inside.right, ..window }));
                p.round_box(rect((inside.right as f64) - 8.0 * s, y, 4.0 * s, long), 2.0 * s, None, c.faint, 0.6);
            }
        }

        p.clip(Some(inside));
        if l.line > 0 {
            p.round_box(rect(inside.left as f64, (l.line + down) as f64, (width - 2) as f64, 1.0), 0.0, None, c.line, 1.0);
        }
        if let Some(q) = &view.question {
            p.write(q, fonts.medium, c.text, shift(l.question), DT_WORDBREAK | DT_EDITCONTROL);
        } else if let Some(text) = &view.status {
            let mut r = shift(l.status);
            // Breathes about once a second and a half.
            let breath = 0.5 - 0.5 * (self.begun.elapsed().as_secs_f64() * 4.2).cos();
            let (x, y) = (r.left as f64 + 7.0 * s, (r.top + r.bottom) as f64 / 2.0);
            let halo = (4.0 + 4.0 * breath) * s;
            p.round_box(rect(x - halo, y - halo, 2.0 * halo, 2.0 * halo), halo, None, AMBER, 0.28 * (1.0 - 0.5 * breath));
            let dot = 3.8 * s;
            p.round_box(rect(x - dot, y - dot, 2.0 * dot, 2.0 * dot), dot, None, AMBER, 1.0);
            r.left += self.px(24.0);
            p.write(text, fonts.small, c.faint, r, DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);
        }
        if l.warning.bottom > l.warning.top {
            p.write(trust::ON, fonts.medium, RED, shift(l.warning), DT_SINGLELINE | DT_VCENTER);
        }
        for (b, r) in &l.buttons {
            let r = shift(*r);
            let warm = hover[*b as usize];
            let (title, back, text) = match b {
                Button::Mic => {
                    p.round_box(boxed(r), 7.0 * s, None, c.button, warm);
                    let (x, y) = ((r.left + r.right) as f64 / 2.0, (r.top + r.bottom) as f64 / 2.0);
                    let color = if self.talk.is_on() { RED } else { mix(c.faint, c.text, warm) };
                    // The capsule, the lower half of a ring around it, and a foot.
                    p.round_box(rect(x - 2.6 * s, y - 8.0 * s, 5.2 * s, 10.0 * s), 2.6 * s, None, color, 1.0);
                    p.clip(Some(RECT { top: (y - s).round() as i32, ..inside }));
                    p.round_box(rect(x - 5.2 * s, y - 7.0 * s, 10.4 * s, 11.6 * s), 5.2 * s, Some(1.5 * s), color, 1.0);
                    p.clip(Some(inside));
                    p.line(Point::new(x, y + 4.8 * s), Point::new(x, y + 7.4 * s), 1.5 * s, color);
                    continue;
                }
                Button::Usage => {
                    p.write(&self.spent.borrow().line(), fonts.small, mix(c.faint, c.text, warm), r, DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);
                    continue;
                }
                Button::AllowAll => (trust::BUTTON, c.button, RED),
                Button::TurnOff => (trust::OFF, c.button, c.text),
                Button::Microphone => (MICROPHONE, c.button, c.text),
                Button::Stop => (STOP, c.button, c.text),
                Button::Allow => (ALLOW, AMBER, INK),
                Button::Deny => (DENY, c.button, c.text),
                Button::History => {
                    p.round_box(boxed(r), 7.0 * s, None, c.button, warm);
                    // Points up to open, and down to close.
                    let (x, y, tip) = ((r.left + r.right) as f64 / 2.0, (r.top + r.bottom) as f64 / 2.0, (1.0 - 2.0 * open) * 2.5 * s);
                    let color = mix(c.faint, c.text, warm);
                    p.line(Point::new(x - 5.0 * s, y + tip), Point::new(x, y - tip), 1.8 * s, color);
                    p.line(Point::new(x, y - tip), Point::new(x + 5.0 * s, y + tip), 1.8 * s, color);
                    continue;
                }
            };
            p.round_box(boxed(r), 7.0 * s, None, mix(back, if *b == Button::Allow { [255.0; 3] } else { c.text }, 0.14 * warm), 1.0);
            p.write(title, fonts.medium, text, r, DT_SINGLELINE | DT_VCENTER | DT_CENTER);
        }
        p.clip(None);
        p.seal(body, ROUND * s);

        let (left, bottom) = self.anchor.get();
        self.placing.set(true);
        p.show_in(self.panel, left - edge, bottom - height - edge, alpha);
        let _ = unsafe { SetLayeredWindowAttributes(self.host, COLORREF(0), (alpha * 255.0).round() as u8, LWA_ALPHA) };
        self.placing.set(false);
    }

    /// The user dragged the panel.
    fn moved(&self) {
        if self.placing.get() || !self.is_visible() {
            return;
        }
        let (r, edge) = (window_rect(self.panel), self.px(EDGE));
        self.anchor.set((r.left + edge, r.bottom - edge));
        self.place_input();
        self.publish_frame();
    }

    /// A point in the panel's window, in the terms of `Layout`.
    fn spot(&self, p: LPARAM) -> (i32, i32) {
        let (x, y) = ((p.0 & 0xFFFF) as i16 as i32, (p.0 >> 16 & 0xFFFF) as i16 as i32);
        let edge = self.px(EDGE);
        (x - edge, y - edge - self.moves.borrow().height.now.round() as i32 + self.layout.borrow().height)
    }

    fn button_at(&self, p: LPARAM) -> Option<Button> {
        let (x, y) = self.spot(p);
        self.layout.borrow().buttons.iter().find(|(_, r)| within(r, x, y)).map(|(b, _)| *b)
    }

    /// The link in a reply under this point.
    fn link_at(&self, p: LPARAM) -> Option<String> {
        let (x, y) = self.spot(p);
        let l = self.layout.borrow();
        if !within(&l.content, x, y) {
            return None;
        }
        let (x, y) = (x - l.content.left, y - l.content.top + self.moves.borrow().scroll.now.round() as i32);
        let item = l.items.iter().find(|i| within(&i.at, x, y))?;
        let (x, y) = (x - item.at.left, y - item.at.top);
        item.page.as_ref()?.runs.iter().find(|r| x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h)?.link.clone()
    }

    fn hover(&self, over: Option<Button>) {
        if self.hovered.replace(over) != over {
            for (n, h) in self.moves.borrow_mut().hover.iter_mut().enumerate() {
                h.to = (over.map(|b| b as usize) == Some(n)) as u8 as f64;
            }
            self.animate();
        }
    }

    fn scroll_by(&self, pixels: f64) {
        {
            let l = self.layout.borrow();
            let end = (l.long - (l.content.bottom - l.content.top)).max(0) as f64;
            let mut m = self.moves.borrow_mut();
            m.scroll.to = (m.scroll.to + pixels).clamp(0.0, end);
        }
        self.animate();
    }

    /// Offers to copy the message under the pointer.
    fn copy_menu(&self, p: LPARAM) {
        let (x, y) = self.spot(p);
        let text = {
            let l = self.layout.borrow();
            if !within(&l.content, x, y) {
                return;
            }
            let y = y - l.content.top + self.moves.borrow().scroll.now as i32;
            match l.items.iter().find(|i| y >= i.at.top - 4 && y < i.at.bottom + 4) {
                Some(i) => i.text.clone(),
                None => return,
            }
        };
        apps::remember_front();
        let picked = unsafe {
            let Ok(menu) = CreatePopupMenu() else { return };
            let _ = AppendMenuW(menu, MF_STRING, 1, w!("Copy"));
            let mut p = POINT::default();
            let _ = GetCursorPos(&mut p);
            let _ = SetForegroundWindow(self.host);
            let picked = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_NONOTIFY, p.x, p.y, None, self.host, None);
            let _ = DestroyMenu(menu);
            picked.0
        };
        if picked == 1 {
            self.copy(&text);
        }
        self.let_go();
    }

    fn copy(&self, text: &str) {
        const UNICODE_TEXT: u32 = 13;
        let mut data = wide(text);
        data.push(0);
        unsafe {
            if OpenClipboard(Some(self.host)).is_err() {
                return;
            }
            let _ = EmptyClipboard();
            if let Ok(memory) = GlobalAlloc(GMEM_MOVEABLE, data.len() * 2) {
                let to = GlobalLock(memory) as *mut u16;
                if !to.is_null() {
                    std::ptr::copy_nonoverlapping(data.as_ptr(), to, data.len());
                    let _ = GlobalUnlock(memory);
                    // From here on the memory belongs to Windows.
                    let _ = SetClipboardData(UNICODE_TEXT, Some(windows::Win32::Foundation::HANDLE(memory.0)));
                }
            }
            let _ = CloseClipboard();
        }
    }

    fn above(&self, hwnd: HWND) {
        let _ = unsafe { SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW) };
        if self.is_visible() {
            self.lift();
        }
    }

    fn move_ring(&self, x: f64, y: f64) {
        let area = capture::display(Point::new(x, y));
        let changed = {
            let mut d = self.drawn.borrow_mut();
            let changed = d.area != area || !d.border;
            d.area = area;
            d.border = true;
            changed
        };
        {
            let mut m = self.moves.borrow_mut();
            if m.glow.now == 0.0 {
                m.ring[0].jump(x);
                m.ring[1].jump(y);
            }
            m.ring[0].to = x;
            m.ring[1].to = y;
            m.glow.to = 1.0;
        }
        if changed {
            self.draw_overlay();
        }
        self.draw_ring();
        self.above(self.ring);
        self.animate();
    }

    fn draw_ring(&self) {
        let (x, y, glow) = {
            let m = self.moves.borrow();
            (m.ring[0].now, m.ring[1].now, m.glow.now)
        };
        if glow == 0.0 {
            let _ = unsafe { ShowWindow(self.ring, SW_HIDE) };
            return;
        }
        let s = self.scale.get();
        let side = self.px(48.0);
        if let Some(mut c) = Canvas::new(side, side) {
            // Closes in on its target as it appears.
            let (mid, r) = (side as f64 / 2.0, (16.0 + 4.0 * glow) * s);
            let circle = rect(mid - r, mid - r, 2.0 * r, 2.0 * r);
            c.round_box(circle, r, None, AMBER, 0.18);
            c.round_box(circle, r, Some(3.0 * s), AMBER, 1.0);
            c.show_in(self.ring, x.round() as i32 - side / 2, y.round() as i32 - side / 2, glow);
        }
    }

    /// The amber edge means the agent has the mouse.
    fn show_control(&self, working: bool) {
        if !working {
            self.moves.borrow_mut().glow.to = 0.0;
            self.animate();
        }
    }

    /// Puts the finished picture on the screen, as strongly as it should be right now.
    fn show_overlay(&self) {
        let glow = self.moves.borrow().glow;
        if glow.now == 0.0 && glow.to == 0.0 && std::mem::take(&mut self.drawn.borrow_mut().border) {
            return self.draw_overlay();
        }
        let d = self.drawn.borrow();
        if let Some(c) = &d.picture {
            let alpha = if d.marks.is_empty() { glow.now } else { 1.0 };
            c.show_in(self.overlay, d.area.origin.x as i32, d.area.origin.y as i32, alpha);
        }
    }

    fn show_marks(&self, marks: Vec<Mark>) {
        {
            let mut d = self.drawn.borrow_mut();
            if marks.is_empty() && d.marks.is_empty() {
                return;
            }
            if let Some(m) = marks.first() {
                d.area = capture::display(Point::new(m.frame.origin.x + m.frame.size.width / 2.0, m.frame.origin.y + m.frame.size.height / 2.0));
            }
            d.marks = marks;
        }
        self.draw_overlay();
    }

    fn draw_overlay(&self) {
        let mut d = self.drawn.borrow_mut();
        d.picture = None;
        if !d.border && d.marks.is_empty() {
            let _ = unsafe { ShowWindow(self.overlay, SW_HIDE) };
            return;
        }
        let s = self.scale.get();
        let (w, h) = (d.area.size.width, d.area.size.height);
        let Some(mut c) = Canvas::new(w as i32, h as i32) else { return };
        if d.border {
            c.round_box(rect(2.0 * s, 2.0 * s, w - 4.0 * s, h - 4.0 * s), 10.0 * s, Some(4.0 * s), AMBER, 0.9);
        }
        let font = paint::font(13.0 * s, 500);
        for m in &d.marks {
            let f = m.frame;
            let (x, y) = (f.origin.x - d.area.origin.x - 6.0 * s, f.origin.y - d.area.origin.y - 6.0 * s);
            let (mw, mh) = (f.size.width + 12.0 * s, f.size.height + 12.0 * s);
            c.round_box(rect(x, y, mw, mh), (mw.min(mh) / 2.0).min(12.0 * s), Some(3.5 * s), AMBER, 1.0);
            if m.label.is_empty() {
                continue;
            }
            let (tw, th) = measure(font, &m.label, 2000);
            let (pw, ph) = (tw as f64 + 20.0 * s, th as f64 + 12.0 * s);
            // Below the target, or above it near the bottom edge.
            let below = y + mh + 8.0 * s;
            let top = if below + ph < h - 8.0 * s { below } else { (y - 8.0 * s - ph).max(8.0 * s) };
            let left = (x + (mw - pw) / 2.0).clamp(8.0 * s, (w - pw - 8.0 * s).max(8.0 * s));
            c.round_box(rect(left, top, pw, ph), 6.0 * s, None, INK, 1.0);
            c.text(&m.label, font, (left + 10.0 * s) as i32, (top + 6.0 * s) as i32, tw, th);
        }
        let _ = unsafe { DeleteObject(font.into()) };
        d.picture = Some(c);
        drop(d);
        self.show_overlay();
        self.above(self.overlay);
    }
}

const RED: Color = [232.0, 64.0, 58.0];
const STOP: &str = "Stop";
const ALLOW: &str = "Allow once";
const DENY: &str = "Don’t allow";
const MICROPHONE: &str = "Open Microphone Settings";

unsafe extern "system" fn panel_proc(hwnd: HWND, message: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let zero = LRESULT(0);
    match message {
        EVENTS => {
            with_ui(|ui| loop {
                let next = QUEUE.lock().unwrap().pop_front();
                match next {
                    Some(job) => job(ui),
                    None => break,
                }
            });
            return zero;
        }
        TOGGLE => {
            with_ui(|ui| ui.toggle());
            return zero;
        }
        SHOW => {
            with_ui(|ui| ui.show());
            return zero;
        }
        TRAY => {
            match lp.0 as u32 {
                WM_LBUTTONUP => with_ui(|ui| ui.show()),
                WM_RBUTTONUP => with_ui(|ui| ui.menu()),
                _ => {}
            }
            return zero;
        }
        FRAME => {
            with_ui(|ui| ui.frame());
            return zero;
        }
        // The panel works without taking the keyboard from the app underneath; only the text field needs it.
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_MOUSEMOVE => {
            with_ui(|ui| {
                ui.hover(ui.button_at(lp));
                if ui.link_at(lp).is_some() {
                    SetCursor(LoadCursorW(None, IDC_HAND).ok());
                }
            });
            let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
            let _ = TrackMouseEvent(&mut t);
            return zero;
        }
        WM_MOUSELEAVE => {
            with_ui(|ui| ui.hover(None));
            return zero;
        }
        WM_MOUSEWHEEL => {
            // Three lines for each notch.
            let notches = (wp.0 >> 16) as u16 as i16 as f64 / 120.0;
            with_ui(|ui| ui.scroll_by(-notches * ui.px(60.0) as f64));
            return zero;
        }
        WM_RBUTTONUP => {
            with_ui(|ui| ui.copy_menu(lp));
            return zero;
        }
        WM_LBUTTONDOWN => {
            let mut free = true;
            with_ui(|ui| {
                let over = ui.button_at(lp);
                ui.pressed.set(over);
                free = over.is_none() && ui.link_at(lp).is_none();
            });
            if free {
                // Anywhere else, the panel can be dragged.
                let _ = ReleaseCapture();
                SendMessageW(hwnd, WM_NCLBUTTONDOWN, Some(WPARAM(HTCAPTION as usize)), Some(LPARAM(0)));
            }
            return zero;
        }
        WM_LBUTTONUP => {
            with_ui(|ui| {
                let pressed = ui.pressed.take();
                if let Some(b) = ui.button_at(lp).filter(|b| Some(*b) == pressed) {
                    ui.click(b);
                } else if let Some(url) = ui.link_at(lp).filter(|_| pressed.is_none()).and_then(|l| markdown::safe_link(&l)) {
                    let _ = apps::open_url(&url);
                }
            });
            return zero;
        }
        WM_MOVE => with_ui(|ui| ui.moved()),
        WM_DPICHANGED => {
            with_ui(|ui| {
                ui.rescale();
                ui.place_input();
                ui.arrange();
            });
            return zero;
        }
        WM_SETTINGCHANGE => with_ui(|ui| {
            let old = ui.colors.replace(Colors::new());
            let _ = DeleteObject(old.brush.into());
            ui.smooth.set(motion::wanted());
            ui.changed.set(true);
            ui.animate();
            let _ = RedrawWindow(Some(ui.host), None, None, RDW_INVALIDATE | RDW_ALLCHILDREN);
        }),
        WM_ENDSESSION if wp.0 != 0 => with_ui(|ui| ui.agent.shut_down()),
        WM_DESTROY => {
            PANEL.store(0, SeqCst);
            with_ui(|ui| {
                talk::stop(ui);
                voice::shut_down();
                ui.agent.shut_down();
                ui.tray(NIM_DELETE);
            });
            PostQuitMessage(0);
            return zero;
        }
        // Explorer restarted and forgot every icon.
        m => with_ui(|ui| {
            if m == ui.taskbar_created {
                ui.tray(NIM_ADD);
            }
        }),
    }
    DefWindowProcW(hwnd, message, wp, lp)
}

unsafe extern "system" fn glass_proc(hwnd: HWND, message: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    DefWindowProcW(hwnd, message, wp, lp)
}

/// The window behind the text field.
unsafe extern "system" fn host_proc(hwnd: HWND, message: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match message {
        WM_CTLCOLOREDIT => {
            let mut brush = HBRUSH::default();
            with_ui(|ui| {
                let c = ui.colors.get();
                let dc = HDC(wp.0 as *mut _);
                SetTextColor(dc, paint::rgb(c.text));
                SetBkColor(dc, paint::rgb(c.back));
                brush = c.brush;
            });
            return LRESULT(brush.0 as isize);
        }
        // The user changed the text. Our own changes do not come with this.
        WM_COMMAND if (wp.0 >> 16) as u32 == EN_CHANGE => with_ui(|ui| ui.typed()),
        WM_ACTIVATE => {
            let active = wp.0 & 0xFFFF != WA_INACTIVE as usize;
            with_ui(|ui| {
                ui.ctl.panel_has_keyboard.store(active, SeqCst);
                if active {
                    let _ = SetFocus(Some(ui.input));
                }
            });
            return LRESULT(0);
        }
        WM_MOUSEACTIVATE => {
            apps::remember_front();
            return LRESULT(MA_ACTIVATE as isize);
        }
        WM_MOUSEWHEEL => with_ui(|ui| {
            SendMessageW(ui.panel, WM_MOUSEWHEEL, Some(wp), Some(lp));
        }),
        _ => {}
    }
    DefWindowProcW(hwnd, message, wp, lp)
}

unsafe extern "system" fn edit_proc(hwnd: HWND, message: u32, wp: WPARAM, lp: LPARAM, id: usize, _: usize) -> LRESULT {
    const CTRL_A: usize = 1;
    let shift = || GetKeyState(VK_SHIFT.0 as i32) < 0;
    match message {
        // Return sends. With Shift, the field starts a new line, which it does at the character that follows.
        WM_KEYDOWN if wp.0 == VK_RETURN.0 as usize && id == 1 && !shift() => {
            with_ui(|ui| ui.submit());
            return LRESULT(0);
        }
        WM_KEYDOWN if wp.0 == VK_ESCAPE.0 as usize => {
            with_ui(|ui| ui.escape());
            return LRESULT(0);
        }
        WM_KEYDOWN if wp.0 == VK_PRIOR.0 as usize || wp.0 == VK_NEXT.0 as usize => {
            let way = if wp.0 == VK_PRIOR.0 as usize { -1.0 } else { 1.0 };
            with_ui(|ui| ui.scroll_by(way * ui.px(260.0) as f64));
            return LRESULT(0);
        }
        // Edit fields beep at these unless someone takes them.
        WM_CHAR if (wp.0 == VK_RETURN.0 as usize && !shift()) || wp.0 == VK_ESCAPE.0 as usize => return LRESULT(0),
        WM_CHAR if wp.0 == CTRL_A => {
            SendMessageW(hwnd, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
            return LRESULT(0);
        }
        WM_CHAR | WM_SETTEXT if id == 1 => {
            // The hint has to go, or come back.
            let _ = InvalidateRect(Some(hwnd), None, true);
        }
        _ => {}
    }
    let result = DefSubclassProc(hwnd, message, wp, lp);
    if matches!(message, WM_SETFOCUS | WM_KILLFOCUS) {
        // The field draws over the hint as the focus changes, without asking for a repaint.
        let _ = InvalidateRect(Some(hwnd), None, true);
    }
    if message == WM_PAINT && id == 1 && GetWindowTextLengthW(hwnd) == 0 {
        with_ui(|ui| {
            let dc = GetDC(Some(hwnd));
            let old = SelectObject(dc, ui.fonts.borrow().input.into());
            SetBkMode(dc, TRANSPARENT);
            SetTextColor(dc, paint::rgb(ui.colors.get().faint));
            let mut r = client(hwnd);
            DrawTextW(dc, &mut wide(&ui.talk.hint()), &mut r, DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS);
            SelectObject(dc, old);
            ReleaseDC(Some(hwnd), dc);
        });
    }
    result
}
