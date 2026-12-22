//! The panel you type in, the overlay that shows what the agent is doing, and the menu bar item.
//! Everything here runs on the main thread; other threads reach it through `post`.

use crate::agent::Agent;
use crate::control::{Control, Event, Mark};
use crate::settings::Settings;
use crate::{apps, ax, capture};
use super::voice::{self, Recording};
use core_graphics::geometry::CGRect;
use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject, Sel};
use objc2::{define_class, msg_send, sel, AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::*;
use objc2_core_graphics::{CGColor, CGPath};
use objc2_foundation::*;
use objc2_quartz_core::*;
use std::cell::{Cell, OnceCell, RefCell};
use std::sync::atomic::Ordering::SeqCst;
use std::sync::{Arc, Mutex};

const WIDTH: f64 = 460.0;
const PAD: f64 = 16.0;
const ROW: f64 = 50.0;
const MAX_REPLY: f64 = 300.0;
const MODELS: [(&str, &str); 3] = [("sonnet", "Sonnet (recommended)"), ("opus", "Opus (more careful, slower)"), ("haiku", "Haiku (fastest)")];

thread_local! {
    static UI: OnceCell<Ui> = const { OnceCell::new() };
}

pub fn post(e: Event) {
    on_ui(move |ui| ui.handle(e));
}

/// Runs something with the UI, from any thread.
fn on_ui(f: impl FnOnce(&Ui) + Send + 'static) {
    DispatchQueue::main().exec_async(move || {
        UI.with(|ui| {
            if let Some(ui) = ui.get() {
                f(ui)
            }
        })
    });
}

pub fn toggle() {
    on_ui(|ui| ui.toggle());
}

pub fn toggle_voice() {
    on_ui(|ui| ui.press_voice());
}

define_class!(
    // A borderless window refuses the keyboard unless it says otherwise.
    #[unsafe(super(NSPanel))]
    #[thread_kind = MainThreadOnly]
    #[name = "DeskCaptainPanel"]
    struct Panel;

    impl Panel {
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key(&self) -> bool {
            true
        }
    }
);

struct Links {
    agent: Arc<Agent>,
    ctl: Arc<Control>,
    settings: Arc<Mutex<Settings>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "DeskCaptainController"]
    #[ivars = Links]
    struct Controller;

    unsafe impl NSObjectProtocol for Controller {}

    unsafe impl NSWindowDelegate for Controller {
        #[unsafe(method(windowDidBecomeKey:))]
        fn became_key(&self, _: &NSNotification) {
            self.ivars().ctl.panel_has_keyboard.store(true, SeqCst);
        }
        #[unsafe(method(windowDidResignKey:))]
        fn resigned_key(&self, _: &NSNotification) {
            self.ivars().ctl.panel_has_keyboard.store(false, SeqCst);
        }
        #[unsafe(method(windowDidMove:))]
        fn moved(&self, _: &NSNotification) {
            UI.with(|ui| if let Some(ui) = ui.get() { ui.publish_frame() });
        }
    }

    unsafe impl NSControlTextEditingDelegate for Controller {
        #[unsafe(method(control:textView:doCommandBySelector:))]
        fn command(&self, _: &NSControl, _: &NSTextView, command: Sel) -> bool {
            let escape = command == sel!(cancelOperation:);
            if escape {
                UI.with(|ui| if let Some(ui) = ui.get() { ui.escape() });
            }
            escape
        }
    }

    unsafe impl NSTextFieldDelegate for Controller {}

    impl Controller {
        #[unsafe(method(submit:))]
        fn submit(&self, _: &AnyObject) {
            UI.with(|ui| {
                let Some(ui) = ui.get() else { return };
                // Return while speaking means: that was all, do it.
                if !ui.finish_voice(true) {
                    ui.send_input();
                }
            });
        }
        #[unsafe(method(voice:))]
        fn voice(&self, _: &AnyObject) {
            UI.with(|ui| if let Some(ui) = ui.get() { ui.press_voice() });
        }
        #[unsafe(method(pickVoice:))]
        fn pick_voice(&self, item: &NSMenuItem) {
            let Some(model) = voice::MODELS.get(item.tag() as usize) else { return };
            UI.with(|ui| if let Some(ui) = ui.get() { ui.pick_voice(model) });
        }
        #[unsafe(method(stop:))]
        fn stop(&self, _: &AnyObject) {
            self.ivars().agent.stop("Stopped.");
        }
        #[unsafe(method(allow:))]
        fn allow(&self, _: &AnyObject) {
            self.ivars().ctl.answer(true);
        }
        #[unsafe(method(deny:))]
        fn deny(&self, _: &AnyObject) {
            self.ivars().ctl.answer(false);
        }
        #[unsafe(method(open:))]
        fn open(&self, _: &AnyObject) {
            UI.with(|ui| if let Some(ui) = ui.get() { ui.show() });
        }
        #[unsafe(method(newChat:))]
        fn new_chat(&self, _: &AnyObject) {
            self.ivars().agent.reset();
            UI.with(|ui| if let Some(ui) = ui.get() { ui.show() });
        }
        #[unsafe(method(pickModel:))]
        fn pick_model(&self, item: &NSMenuItem) {
            let Some((id, _)) = MODELS.get(item.tag() as usize) else { return };
            {
                let mut s = self.ivars().settings.lock().unwrap();
                s.model = id.to_string();
                let _ = s.save();
            }
            UI.with(|ui| if let Some(ui) = ui.get() { ui.tick_model(id) });
            self.ivars().agent.reset();
        }
        #[unsafe(method(quit:))]
        fn quit(&self, _: &AnyObject) {
            self.ivars().agent.shut_down();
            voice::shut_down();
            UI.with(|ui| if let Some(ui) = ui.get() { ui.cancel_voice(); });
            NSApplication::sharedApplication(self.mtm()).terminate(None);
        }
    }
);

struct View {
    reply: String,
    status: Option<String>,
    question: Option<String>,
}

enum Voice {
    Off,
    Recording(Recording),
    /// Whisper is at work. The number tells a cancelled recording's text from the current one's.
    Writing { id: u64, send: bool },
}

struct Ui {
    mtm: MainThreadMarker,
    ctl: Arc<Control>,
    panel: Retained<Panel>,
    body: Retained<NSVisualEffectView>,
    scroll: Retained<NSScrollView>,
    reply: Retained<NSTextView>,
    spinner: Retained<NSProgressIndicator>,
    status: Retained<NSTextField>,
    stop: Retained<NSButton>,
    question: Retained<NSTextField>,
    allow: Retained<NSButton>,
    deny: Retained<NSButton>,
    line: Retained<NSBox>,
    input: Retained<NSTextField>,
    mic: Retained<NSButton>,
    voice: RefCell<Voice>,
    voice_count: Cell<u64>,
    /// Percentage of the speech model that has arrived.
    downloading: Cell<Option<u64>>,
    voices: Vec<Retained<NSMenuItem>>,
    overlay: Retained<NSPanel>,
    border: Retained<CAShapeLayer>,
    ring: Retained<CAShapeLayer>,
    marks: Retained<CALayer>,
    account: Retained<NSMenuItem>,
    models: Vec<Retained<NSMenuItem>>,
    _status_item: Retained<NSStatusItem>,
    controller: Retained<Controller>,
    view: RefCell<View>,
}

fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(w, h))
}

fn amber(alpha: f64) -> Retained<NSColor> {
    NSColor::colorWithSRGBRed_green_blue_alpha(1.0, 0.72, 0.30, alpha)
}

fn ink() -> Retained<NSColor> {
    NSColor::colorWithSRGBRed_green_blue_alpha(0.05, 0.14, 0.19, 0.95)
}

fn cg(color: &NSColor) -> Retained<CGColor> {
    color.CGColor()
}

fn without_animation(f: impl FnOnce()) {
    CATransaction::begin();
    CATransaction::setDisableActions(true);
    f();
    CATransaction::commit();
}

pub fn run(agent: Arc<Agent>, ctl: Arc<Control>, settings: Arc<Mutex<Settings>>, startup_note: Option<String>) {
    let mtm = MainThreadMarker::new().expect("the UI must start on the main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    let ui = Ui::build(mtm, agent.clone(), ctl, settings);
    UI.with(|cell| {
        let _ = cell.set(ui);
        let ui = cell.get().unwrap();
        ui.show();
        if ui.permitted() {
            if let Some(note) = startup_note {
                ui.handle(Event::Problem(note));
            }
        }
    });
    agent.warm_up();
    app.run();
}

impl Ui {
    fn build(mtm: MainThreadMarker, agent: Arc<Agent>, ctl: Arc<Control>, settings: Arc<Mutex<Settings>>) -> Ui {
        let controller: Retained<Controller> = {
            let this = Controller::alloc(mtm).set_ivars(Links { agent, ctl: ctl.clone(), settings: settings.clone() });
            unsafe { msg_send![super(this), init] }
        };
        let target: &AnyObject = &controller;
        let floating = NSWindowCollectionBehavior::CanJoinAllSpaces | NSWindowCollectionBehavior::FullScreenAuxiliary | NSWindowCollectionBehavior::Stationary;

        // Non-activating: typing here leaves the app you were in at the front.
        let panel: Retained<Panel> = unsafe {
            msg_send![Panel::alloc(mtm), initWithContentRect: rect(0.0, 0.0, WIDTH, ROW),
                styleMask: NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
                backing: NSBackingStoreType::Buffered, defer: false]
        };
        unsafe { panel.setReleasedWhenClosed(false) };
        panel.setLevel(NSStatusWindowLevel);
        panel.setCollectionBehavior(floating);
        panel.setHidesOnDeactivate(false);
        panel.setOpaque(false);
        panel.setBackgroundColor(Some(&NSColor::clearColor()));
        panel.setHasShadow(true);
        panel.setMovableByWindowBackground(true);
        panel.setTitle(ns_string!("DeskCaptain"));
        panel.setDelegate(Some(ProtocolObject::from_ref(&*controller)));

        let body = NSVisualEffectView::initWithFrame(NSVisualEffectView::alloc(mtm), rect(0.0, 0.0, WIDTH, ROW));
        body.setMaterial(NSVisualEffectMaterial::Popover);
        body.setState(NSVisualEffectState::Active);
        body.setWantsLayer(true);
        if let Some(layer) = body.layer() {
            layer.setCornerRadius(14.0);
            layer.setMasksToBounds(true);
        }
        panel.setContentView(Some(&body));

        let label = |size: f64, color: &NSColor| {
            let l = NSTextField::wrappingLabelWithString(ns_string!(""), mtm);
            l.setFont(Some(&NSFont::systemFontOfSize(size)));
            l.setTextColor(Some(color));
            l
        };
        let button = |title: &str, action: Sel| {
            let b = unsafe { NSButton::buttonWithTitle_target_action(&NSString::from_str(title), Some(target), Some(action), mtm) };
            b.setBezelStyle(NSBezelStyle::Push);
            b.sizeToFit();
            b
        };

        let scroll = NSTextView::scrollableTextView(mtm);
        scroll.setDrawsBackground(false);
        scroll.setAutohidesScrollers(true);
        let reply = scroll.documentView().and_then(|v| v.downcast::<NSTextView>().ok()).expect("text view");
        reply.setEditable(false);
        reply.setSelectable(true);
        reply.setDrawsBackground(false);
        reply.setTextContainerInset(NSSize::new(0.0, 0.0));
        if let Some(container) = unsafe { reply.textContainer() } {
            container.setLineFragmentPadding(0.0);
        }

        let spinner = NSProgressIndicator::initWithFrame(NSProgressIndicator::alloc(mtm), rect(0.0, 0.0, 16.0, 16.0));
        spinner.setStyle(NSProgressIndicatorStyle::Spinning);
        spinner.setControlSize(NSControlSize::Small);
        spinner.setDisplayedWhenStopped(false);
        let status = label(12.0, &NSColor::secondaryLabelColor());
        status.setMaximumNumberOfLines(1);
        status.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        let stop = button("Stop", sel!(stop:));
        stop.setToolTip(Some(ns_string!("Or press Esc")));

        let question = label(13.0, &NSColor::labelColor());
        question.setFont(Some(&NSFont::systemFontOfSize_weight(13.0, unsafe { NSFontWeightMedium })));
        let allow = button("Allow once", sel!(allow:));
        allow.setBezelColor(Some(&amber(1.0)));
        let deny = button("Don’t allow", sel!(deny:));

        let line = NSBox::initWithFrame(NSBox::alloc(mtm), rect(0.0, 0.0, WIDTH, 1.0));
        line.setBoxType(NSBoxType::Separator);

        let input = NSTextField::initWithFrame(NSTextField::alloc(mtm), rect(0.0, 0.0, WIDTH, 24.0));
        input.setBordered(false);
        input.setDrawsBackground(false);
        input.setFocusRingType(NSFocusRingType::None);
        input.setFont(Some(&NSFont::systemFontOfSize(17.0)));
        input.setPlaceholderString(Some(ns_string!("What should I do?")));
        if let Some(cell) = input.cell() {
            cell.setScrollable(true);
            cell.setSendsActionOnEndEditing(false);
        }
        unsafe {
            input.setTarget(Some(target));
            input.setAction(Some(sel!(submit:)));
            input.setDelegate(Some(ProtocolObject::from_ref(&*controller)));
        }

        let mic = button("", sel!(voice:));
        mic.setBordered(false);
        mic.setImagePosition(NSCellImagePosition::ImageOnly);

        let parts: [&NSView; 10] = [&scroll, &spinner, &status, &stop, &question, &allow, &deny, &line, &input, &mic];
        for v in parts {
            body.addSubview(v);
        }

        // The overlay never takes a click, and screenshots leave it out.
        let overlay = NSPanel::initWithContentRect_styleMask_backing_defer(
            NSPanel::alloc(mtm),
            rect(0.0, 0.0, 100.0, 100.0),
            NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
            NSBackingStoreType::Buffered,
            false,
        );
        unsafe { overlay.setReleasedWhenClosed(false) };
        overlay.setLevel(NSStatusWindowLevel - 1);
        overlay.setCollectionBehavior(floating | NSWindowCollectionBehavior::IgnoresCycle);
        overlay.setHidesOnDeactivate(false);
        overlay.setIgnoresMouseEvents(true);
        overlay.setOpaque(false);
        overlay.setHasShadow(false);
        overlay.setBackgroundColor(Some(&NSColor::clearColor()));
        let canvas = NSView::initWithFrame(NSView::alloc(mtm), rect(0.0, 0.0, 100.0, 100.0));
        let root = CALayer::new();
        canvas.setLayer(Some(&root));
        canvas.setWantsLayer(true);
        overlay.setContentView(Some(&canvas));

        let border = CAShapeLayer::new();
        border.setFillColor(None);
        border.setStrokeColor(Some(&cg(&amber(0.9))));
        border.setLineWidth(4.0);
        let ring = CAShapeLayer::new();
        let circle = unsafe { CGPath::with_ellipse_in_rect(rect(-20.0, -20.0, 40.0, 40.0), std::ptr::null()) };
        ring.setPath(Some(&circle));
        ring.setFillColor(Some(&cg(&amber(0.18))));
        ring.setStrokeColor(Some(&cg(&amber(1.0))));
        ring.setLineWidth(3.0);
        ring.setHidden(true);
        let marks = CALayer::new();
        root.addSublayer(&border);
        root.addSublayer(&marks);
        root.addSublayer(&ring);

        // Menu bar.
        let menu = NSMenu::new(mtm);
        let item = |title: &str, action: Option<Sel>, key: &str| {
            let i = unsafe {
                NSMenuItem::initWithTitle_action_keyEquivalent(NSMenuItem::alloc(mtm), &NSString::from_str(title), action, &NSString::from_str(key))
            };
            unsafe { i.setTarget(Some(target)) };
            i
        };
        let account = item("Connecting to Claude…", None, "");
        menu.addItem(&account);
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        menu.addItem(&item("Open DeskCaptain", Some(sel!(open:)), ""));
        menu.addItem(&item("New Conversation", Some(sel!(newChat:)), ""));
        let model_item = item("Model", None, "");
        let model_menu = NSMenu::new(mtm);
        let models: Vec<_> = MODELS
            .iter()
            .enumerate()
            .map(|(n, (_, title))| {
                let i = item(title, Some(sel!(pickModel:)), "");
                i.setTag(n as isize);
                model_menu.addItem(&i);
                i
            })
            .collect();
        model_item.setSubmenu(Some(&model_menu));
        menu.addItem(&model_item);
        let voice_item = item("Voice", None, "");
        let voice_menu = NSMenu::new(mtm);
        let voices: Vec<_> = voice::MODELS
            .iter()
            .enumerate()
            .map(|(n, model)| {
                let i = item(model.title, Some(sel!(pickVoice:)), "");
                i.setTag(n as isize);
                voice_menu.addItem(&i);
                i
            })
            .collect();
        voice_item.setSubmenu(Some(&voice_menu));
        menu.addItem(&voice_item);
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        menu.addItem(&item("Quit DeskCaptain", Some(sel!(quit:)), "q"));
        let status_item = NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
        if let Some(b) = status_item.button(mtm) {
            let data = NSData::with_bytes(include_bytes!("../../icons/tray.png"));
            if let Some(image) = NSImage::initWithData(NSImage::alloc(), &data) {
                image.setSize(NSSize::new(18.0, 18.0));
                image.setTemplate(true);
                b.setImage(Some(&image));
            }
            b.setToolTip(Some(ns_string!("DeskCaptain")));
        }
        status_item.setMenu(Some(&menu));

        // Copy, paste and undo only work in a text field if a main menu offers them.
        let main = NSMenu::new(mtm);
        let edit_item = NSMenuItem::new(mtm);
        let edit = NSMenu::new(mtm);
        for (title, action, key) in [
            ("Undo", sel!(undo:), "z"),
            ("Cut", sel!(cut:), "x"),
            ("Copy", sel!(copy:), "c"),
            ("Paste", sel!(paste:), "v"),
            ("Select All", sel!(selectAll:), "a"),
        ] {
            unsafe { edit.addItemWithTitle_action_keyEquivalent(&NSString::from_str(title), Some(action), &NSString::from_str(key)) };
        }
        edit_item.setSubmenu(Some(&edit));
        main.addItem(&edit_item);
        NSApplication::sharedApplication(mtm).setMainMenu(Some(&main));

        let ui = Ui {
            mtm, ctl, panel, body, scroll, reply, spinner, status, stop, question, allow, deny, line, input, mic, voices, overlay, border, ring, marks,
            account, models, _status_item: status_item, controller,
            voice: RefCell::new(Voice::Off), voice_count: Cell::new(0), downloading: Cell::new(None),
            view: RefCell::new(View { reply: String::new(), status: None, question: None }),
        };
        ui.tick_model(&settings.lock().unwrap().model);
        ui.tick_voice(settings.lock().unwrap().voice_model.as_deref());
        ui.show_voice();
        ui.place();
        ui.layout();
        ui
    }

    fn tick_model(&self, id: &str) {
        for (item, (model, _)) in self.models.iter().zip(MODELS) {
            item.setState(if model == id { NSControlStateValueOn } else { NSControlStateValueOff });
        }
    }

    fn tick_voice(&self, id: Option<&str>) {
        for (item, model) in self.voices.iter().zip(&voice::MODELS) {
            item.setState(if Some(model.id) == id { NSControlStateValueOn } else { NSControlStateValueOff });
        }
    }

    fn settings(&self) -> Settings {
        self.controller.ivars().settings.lock().unwrap().clone()
    }

    fn send_input(&self) {
        let text = self.input.stringValue().to_string();
        if text.trim().is_empty() || !self.permitted() {
            return;
        }
        self.input.setStringValue(ns_string!(""));
        self.let_go();
        self.controller.ivars().agent.send(text.trim().to_string());
    }

    /// Tells the user something without touching the state of the work.
    fn say(&self, text: String) {
        self.view.borrow_mut().reply = text;
        self.panel.orderFrontRegardless();
        self.layout();
    }

    /// Downloads the model if needed, then uses it from now on.
    fn pick_voice(&self, model: &'static voice::Model) {
        if self.downloading.get().is_some() {
            return self.say("Another voice model is still downloading.".into());
        }
        if model.installed() {
            return self.use_voice(model);
        }
        self.downloading.set(Some(0));
        self.show_voice();
        self.show();
        std::thread::spawn(move || {
            let done = model.download(|percent| {
                on_ui(move |ui| {
                    if ui.downloading.get().is_some_and(|p| p != percent) {
                        ui.downloading.set(Some(percent));
                        ui.show_voice();
                    }
                })
            });
            on_ui(move |ui| {
                ui.downloading.set(None);
                ui.show_voice();
                match done {
                    Ok(()) => ui.use_voice(model),
                    Err(e) => ui.say(e.to_string()),
                }
            });
        });
    }

    fn use_voice(&self, model: &voice::Model) {
        {
            let mut s = self.controller.ivars().settings.lock().unwrap();
            s.voice_model = Some(model.id.into());
            let _ = s.save();
        }
        self.tick_voice(Some(model.id));
        self.say(match voice::engine() {
            Ok(_) => "Voice is ready. Click the microphone and speak. Press Return to send, or click again to check the text first.".into(),
            Err(e) => e.to_string(),
        });
    }

    /// The microphone button and its shortcut: starts listening, or stops and shows the text.
    fn press_voice(&self) {
        self.show();
        if !self.finish_voice(false) {
            if let Err(e) = self.start_voice() {
                self.say(e.to_string());
            }
        }
    }

    fn start_voice(&self) -> anyhow::Result<()> {
        if self.downloading.get().is_some() {
            return Ok(());
        }
        voice::engine()?;
        if !self.settings().voice_model.as_deref().and_then(voice::model).is_some_and(|m| m.installed()) {
            anyhow::bail!("To speak instead of typing, choose a model under Voice in the menu bar icon. It downloads once and then runs on this Mac.");
        }
        match voice::allowed() {
            Some(true) => {}
            Some(false) => anyhow::bail!("DeskCaptain may not use the microphone. Turn it on in System Settings › Privacy & Security › Microphone."),
            None => {
                voice::request_access(|| {
                    on_ui(|ui| {
                        if voice::allowed() == Some(true) && matches!(*ui.voice.borrow(), Voice::Off) {
                            ui.press_voice();
                        }
                    })
                });
                return Ok(());
            }
        }
        let recording = Recording::start()?;
        self.voice.replace(Voice::Recording(recording));
        self.show_voice();
        Ok(())
    }

    /// Ends the recording and has it written out. Returns false if there was none.
    fn finish_voice(&self, send: bool) -> bool {
        let id = self.voice_count.get() + 1;
        let recording = match self.voice.replace(Voice::Off) {
            Voice::Off => return false,
            Voice::Writing { id, send: before } => {
                self.voice.replace(Voice::Writing { id, send: send || before });
                return true;
            }
            Voice::Recording(r) => r,
        };
        self.voice_count.set(id);
        self.voice.replace(Voice::Writing { id, send });
        self.show_voice();
        let sound = recording.finish();
        let settings = self.settings();
        std::thread::spawn(move || {
            let hint = format!("DeskCaptain, Claude, {}.", apps::front().map(|a| a.name).unwrap_or_default());
            let text = match settings.voice_model.as_deref().and_then(voice::model) {
                Some(model) => voice::transcribe(&sound, model, &settings.voice_language, &hint),
                None => Err(anyhow::anyhow!("No voice model is chosen.")),
            };
            drop(sound);
            on_ui(move |ui| ui.heard(id, text));
        });
        true
    }

    fn heard(&self, id: u64, text: anyhow::Result<String>) {
        let send = match *self.voice.borrow() {
            Voice::Writing { id: current, send } if current == id => send,
            _ => return,
        };
        self.voice.replace(Voice::Off);
        self.show_voice();
        match text {
            Ok(text) => {
                // Goes after anything already typed.
                let typed = self.input.stringValue().to_string();
                let all = if typed.trim().is_empty() { text } else { format!("{} {text}", typed.trim_end()) };
                self.input.setStringValue(&NSString::from_str(&all));
                if let Some(editor) = self.input.currentEditor() {
                    editor.setSelectedRange(NSRange::new(all.encode_utf16().count(), 0));
                }
                if send {
                    self.send_input();
                }
            }
            Err(e) => self.say(e.to_string()),
        }
    }

    /// Throws the recording away. Returns false if there was none.
    fn cancel_voice(&self) -> bool {
        let was_on = !matches!(self.voice.replace(Voice::Off), Voice::Off);
        self.show_voice();
        was_on
    }

    /// Shows in the input row what the microphone is doing.
    fn show_voice(&self) {
        let (hint, symbol, color, tip) = match (&*self.voice.borrow(), self.downloading.get()) {
            (Voice::Recording(_), _) => {
                ("Listening… Return sends, Esc cancels".to_string(), "stop.circle.fill", NSColor::systemRedColor(), "Stop and check the text")
            }
            (Voice::Writing { .. }, _) => ("Writing it down…".into(), "waveform", amber(1.0), "Writing it down"),
            (Voice::Off, Some(percent)) => {
                (format!("Downloading voice model… {percent}%"), "arrow.down.circle", NSColor::secondaryLabelColor(), "Downloading the voice model")
            }
            (Voice::Off, None) => ("What should I do?".into(), "mic", NSColor::secondaryLabelColor(), "Speak instead of typing"),
        };
        self.input.setPlaceholderString(Some(&NSString::from_str(&hint)));
        let tip = NSString::from_str(tip);
        self.mic.setImage(NSImage::imageWithSystemSymbolName_accessibilityDescription(&NSString::from_str(symbol), Some(&tip)).as_deref());
        self.mic.setContentTintColor(Some(&color));
        self.mic.setToolTip(Some(&tip));
    }

    /// Puts the panel at the bottom centre of the main display.
    fn place(&self) {
        if let Some(screen) = NSScreen::mainScreen(self.mtm) {
            let area = screen.visibleFrame();
            self.panel.setFrameOrigin(NSPoint::new(area.origin.x + (area.size.width - WIDTH) / 2.0, area.origin.y + 36.0));
        }
    }

    fn show(&self) {
        // The display it was on may have been unplugged.
        let f = self.panel.frame();
        let inside = |s: NSRect| {
            f.origin.x >= s.origin.x && f.origin.y >= s.origin.y
                && f.origin.x + WIDTH <= s.origin.x + s.size.width && f.origin.y + ROW <= s.origin.y + s.size.height
        };
        if !NSScreen::screens(self.mtm).iter().any(|s| inside(s.frame())) {
            self.place();
        }
        self.panel.makeKeyAndOrderFront(None);
        self.panel.orderFrontRegardless();
        self.panel.makeFirstResponder(Some(&self.input));
        self.publish_frame();
    }

    /// Stays visible but hands the keyboard back to the app underneath.
    fn let_go(&self) {
        self.panel.orderOut(None);
        self.panel.orderFrontRegardless();
        self.ctl.panel_has_keyboard.store(self.panel.isKeyWindow(), SeqCst);
    }

    fn hide(&self) {
        self.panel.orderOut(None);
        self.publish_frame();
        self.show_marks(vec![]);
    }

    fn toggle(&self) {
        if self.panel.isVisible() && self.panel.isKeyWindow() {
            self.escape()
        } else {
            self.show()
        }
    }

    fn escape(&self) {
        if self.cancel_voice() {
            return;
        }
        if self.ctl.busy.load(SeqCst) || self.ctl.just_stopped() {
            self.let_go()
        } else {
            self.hide()
        }
    }

    /// Checks the two macOS permissions, asking for whatever is missing.
    fn permitted(&self) -> bool {
        let (control, see) = (ax::trusted(), capture::allowed());
        if control && see {
            return true;
        }
        if !control {
            ax::request_trust();
        }
        if !see {
            capture::request_access();
        }
        let missing = match (control, see) {
            (false, false) => "Accessibility (to click and type) and Screen Recording (to see)",
            (false, true) => "Accessibility (to click and type)",
            _ => "Screen Recording (to see)",
        };
        self.handle(Event::Problem(format!(
            "DeskCaptain needs {missing}. Turn it on in System Settings › Privacy & Security, then quit and reopen DeskCaptain from the menu bar."
        )));
        false
    }

    fn handle(&self, e: Event) {
        let mut view = self.view.borrow_mut();
        match e {
            Event::Working(what) => {
                if view.status.is_none() {
                    view.reply.clear();
                }
                view.status = Some(what);
            }
            Event::Reply(text) => view.reply = text,
            Event::Failed(why) => return eprintln!("deskcaptain: a step failed: {why}"),
            Event::Idle => {
                view.status = None;
                if !view.reply.is_empty() && !self.panel.isVisible() {
                    self.panel.orderFrontRegardless();
                }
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
                self.panel.orderFrontRegardless();
            }
            Event::Confirm(q) => {
                view.question = Some(q);
                self.panel.orderFrontRegardless();
                NSSound::soundNamed(ns_string!("Tink")).map(|s| s.play());
            }
            Event::ConfirmClosed => view.question = None,
            Event::Pointer(x, y) => {
                drop(view);
                return self.move_ring(x, y);
            }
            Event::Marks(marks) => {
                drop(view);
                return self.show_marks(marks);
            }
            Event::PassThrough(on) => return self.panel.setIgnoresMouseEvents(on),
            Event::Account(text) => return self.account.setTitle(&NSString::from_str(&text)),
        }
        let working = view.status.is_some();
        drop(view);
        self.layout();
        self.show_control(working);
    }

    /// Stacks whatever is currently needed above the input row and grows the panel upwards.
    fn layout(&self) {
        let view = self.view.borrow();
        let inner = WIDTH - 2.0 * PAD;
        self.input.setFrame(rect(PAD, (ROW - 24.0) / 2.0, inner - 36.0, 24.0));
        self.mic.setFrame(rect(WIDTH - PAD - 26.0, (ROW - 28.0) / 2.0, 28.0, 28.0));
        let mut y = ROW;

        let question = view.question.as_deref();
        for v in [&self.allow, &self.deny] {
            v.setHidden(question.is_none());
        }
        self.question.setHidden(question.is_none());
        if let Some(q) = question {
            y += 12.0;
            let (a, d) = (self.allow.frame().size, self.deny.frame().size);
            self.allow.setFrameOrigin(NSPoint::new(WIDTH - PAD - a.width, y));
            self.deny.setFrameOrigin(NSPoint::new(WIDTH - PAD - a.width - 8.0 - d.width, y));
            y += a.height + 10.0;
            self.question.setStringValue(&NSString::from_str(q));
            let h = self.question.sizeThatFits(NSSize::new(inner, 1000.0)).height.min(120.0);
            self.question.setFrame(rect(PAD, y, inner, h));
            y += h + 12.0;
        }

        let status = view.status.as_deref().filter(|_| question.is_none());
        self.status.setHidden(status.is_none());
        self.stop.setHidden(status.is_none());
        if let Some(s) = status {
            let b = self.stop.frame().size;
            self.stop.setFrameOrigin(NSPoint::new(WIDTH - PAD - b.width, y + (40.0 - b.height) / 2.0));
            self.spinner.setFrameOrigin(NSPoint::new(PAD, y + 12.0));
            self.status.setStringValue(&NSString::from_str(s));
            self.status.setFrame(rect(PAD + 24.0, y + 12.0, inner - 24.0 - b.width - 12.0, 16.0));
            unsafe { self.spinner.startAnimation(None) };
            y += 40.0;
        } else {
            unsafe { self.spinner.stopAnimation(None) };
        }

        self.scroll.setHidden(view.reply.is_empty());
        if !view.reply.is_empty() {
            let font = NSFont::systemFontOfSize(14.0);
            self.reply.setString(&NSString::from_str(&view.reply));
            self.reply.setFont(Some(&font));
            self.reply.setTextColor(Some(&NSColor::labelColor()));
            self.scroll.setFrameSize(NSSize::new(inner, MAX_REPLY));
            let height = unsafe { self.reply.layoutManager().zip(self.reply.textContainer()) }
                .map(|(manager, container)| {
                    manager.ensureLayoutForTextContainer(&container);
                    manager.usedRectForTextContainer(&container).size.height
                })
                .unwrap_or(MAX_REPLY);
            let h = height.ceil().min(MAX_REPLY);
            let gap = if status.is_some() { 0.0 } else { 14.0 };
            self.scroll.setFrame(rect(PAD, y + gap, inner, h));
            y += gap + h + 14.0;
        }

        self.line.setHidden(y <= ROW);
        self.line.setFrame(rect(0.0, ROW, WIDTH, 1.0));
        let mut frame = self.panel.frame();
        frame.size = NSSize::new(WIDTH, y);
        self.panel.setFrame_display(frame, true);
        self.body.setFrame(rect(0.0, 0.0, WIDTH, y));
        self.panel.invalidateShadow();
        drop(view);
        self.publish_frame();
    }

    /// Height of the primary display, for turning AppKit's bottom-up coordinates into global ones.
    fn primary_height(&self) -> f64 {
        NSScreen::screens(self.mtm).firstObject().map(|s| s.frame().size.height).unwrap_or(0.0)
    }

    fn publish_frame(&self) {
        let f = self.panel.frame();
        let top = self.primary_height() - f.origin.y - f.size.height;
        let global = CGRect::new(
            &core_graphics::geometry::CGPoint::new(f.origin.x, top),
            &core_graphics::geometry::CGSize::new(f.size.width, f.size.height),
        );
        *self.ctl.panel_frame.lock().unwrap() = self.panel.isVisible().then_some(global);
    }

    /// Fits the overlay to the display that holds this global point, and returns the point in the
    /// overlay's own coordinates, which count up from the bottom.
    fn cover(&self, x: f64, y: f64) -> (f64, f64) {
        let up = self.primary_height() - y;
        let screens = NSScreen::screens(self.mtm);
        let holds = |f: NSRect| x >= f.origin.x && x < f.origin.x + f.size.width && up >= f.origin.y && up <= f.origin.y + f.size.height;
        let Some(screen) = screens.iter().find(|s| holds(s.frame())).or_else(|| screens.firstObject()) else { return (x, y) };
        let f = screen.frame();
        if self.overlay.frame() != f {
            self.overlay.setFrame_display(f, true);
            without_animation(|| {
                let edge = rect(2.0, 2.0, f.size.width - 4.0, f.size.height - 4.0);
                let path = unsafe { CGPath::with_rounded_rect(edge, 10.0, 10.0, std::ptr::null()) };
                self.border.setPath(Some(&path));
            });
        }
        (x - f.origin.x, up - f.origin.y)
    }

    fn move_ring(&self, x: f64, y: f64) {
        let (lx, ly) = self.cover(x, y);
        self.overlay.orderFrontRegardless();
        let first = self.ring.isHidden();
        let place = || {
            self.ring.setHidden(false);
            self.border.setHidden(false);
            self.ring.setPosition(NSPoint::new(lx, ly));
        };
        if first {
            without_animation(place);
        } else {
            CATransaction::begin();
            CATransaction::setAnimationDuration(0.14);
            place();
            CATransaction::commit();
        }
    }

    /// The amber edge means the agent has the mouse.
    fn show_control(&self, working: bool) {
        if !working {
            without_animation(|| {
                self.ring.setHidden(true);
                self.border.setHidden(true);
            });
            if unsafe { self.marks.sublayers() }.is_none_or(|l| l.count() == 0) {
                self.overlay.orderOut(None);
            }
        }
    }

    fn show_marks(&self, marks: Vec<Mark>) {
        without_animation(|| {
            unsafe { self.marks.setSublayers(None) };
            for m in &marks {
                let (x, y) = self.cover(m.frame.origin.x + m.frame.size.width / 2.0, m.frame.origin.y + m.frame.size.height / 2.0);
                let (w, h) = (m.frame.size.width + 12.0, m.frame.size.height + 12.0);
                let shape = CAShapeLayer::new();
                let radius = (h / 2.0).min(w / 2.0).min(12.0);
                let path = unsafe { CGPath::with_rounded_rect(rect(x - w / 2.0, y - h / 2.0, w, h), radius, radius, std::ptr::null()) };
                shape.setPath(Some(&path));
                shape.setFillColor(None);
                shape.setStrokeColor(Some(&cg(&amber(1.0))));
                shape.setLineWidth(3.5);
                self.marks.addSublayer(&shape);
                if m.label.is_empty() {
                    continue;
                }
                let font = NSFont::systemFontOfSize_weight(13.0, unsafe { NSFontWeightMedium });
                let ruler = NSTextField::labelWithString(&NSString::from_str(&m.label), self.mtm);
                ruler.setFont(Some(&font));
                let size = ruler.fittingSize();
                let (tw, th) = (size.width + 16.0, size.height + 8.0);
                let screen = self.overlay.frame().size;
                // Below the target, or above it near the bottom edge.
                let below = y - h / 2.0 - 8.0 - th;
                let bottom = if below > 8.0 { below } else { y + h / 2.0 + 8.0 };
                let left = (x - tw / 2.0).clamp(8.0, (screen.width - tw - 8.0).max(8.0));
                let plate = CALayer::new();
                plate.setFrame(rect(left, bottom, tw, th));
                plate.setCornerRadius(6.0);
                plate.setBackgroundColor(Some(&cg(&ink())));
                let words = CATextLayer::new();
                unsafe {
                    words.setString(Some(&NSString::from_str(&m.label)));
                    // CATextLayer takes any font object; NSFont is one.
                    words.setFont(Some(&*(Retained::as_ptr(&font) as *const objc2_core_foundation::CFType)));
                }
                words.setFontSize(13.0);
                words.setForegroundColor(Some(&cg(&NSColor::whiteColor())));
                words.setContentsScale(self.overlay.backingScaleFactor());
                words.setFrame(rect(8.0, 4.0, size.width + 4.0, size.height));
                plate.addSublayer(&words);
                self.marks.addSublayer(&plate);
            }
        });
        if !marks.is_empty() {
            self.overlay.orderFrontRegardless();
        } else if self.ring.isHidden() {
            self.overlay.orderOut(None);
        }
    }
}
