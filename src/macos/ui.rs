//! The panel you type in, the overlay that shows what the agent is doing, and the menu bar item.
//! Everything here runs on the main thread; other threads reach it through `post`.

use super::permissions::{self, Access, Pane, PANES};
use crate::agent::Agent;
use crate::control::{Control, Event, Mark};
use crate::history::{Entry, History, NOTHING_YET};
use crate::markdown::{self, Kind};
use crate::provider::{self, Provider};
use crate::settings::Settings;
use crate::talk::{self, Panel as _, Talk};
use crate::update::{self, Opening, Rest};
use crate::usage::Usage;
use crate::{mic, trust, voice};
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
/// Height of the input row with one line of text in it.
const ROW: f64 = 50.0;
/// The usage line under it.
const FOOT: f64 = 24.0;
const LINE: f64 = 24.0;
const MAX_LINES: f64 = 6.0;
const MAX_REPLY: f64 = 300.0;
const MAX_HISTORY: f64 = 440.0;

thread_local! {
    static UI: OnceCell<Ui> = const { OnceCell::new() };
}

pub fn post(e: Event) {
    on_ui(move |ui| ui.handle(e));
}

/// Runs something with the UI, from any thread.
pub fn on_ui(f: impl FnOnce(&Ui) + Send + 'static) {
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

define_class!(
    // A borderless window refuses the keyboard unless it says otherwise.
    #[unsafe(super(NSPanel))]
    #[thread_kind = MainThreadOnly]
    #[name = "DeskPincerPanel"]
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
    #[name = "DeskPincerController"]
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
        fn command(&self, _: &NSControl, text: &NSTextView, command: Sel) -> bool {
            // Return sends, which the field does by itself. With Shift it starts a new line.
            let shift = || NSApplication::sharedApplication(self.mtm()).currentEvent().is_some_and(|e| e.modifierFlags().contains(NSEventModifierFlags::Shift));
            let new_line = command == sel!(insertNewline:) && shift();
            if new_line {
                unsafe { text.insertNewlineIgnoringFieldEditor(None) };
            }
            let escape = command == sel!(cancelOperation:);
            if escape {
                UI.with(|ui| if let Some(ui) = ui.get() { ui.escape() });
            }
            new_line || escape
        }
        #[unsafe(method(controlTextDidChange:))]
        fn typed(&self, _: &NSNotification) {
            UI.with(|ui| if let Some(ui) = ui.get() { ui.layout() });
        }
    }

    unsafe impl NSTextDelegate for Controller {}

    unsafe impl NSTextViewDelegate for Controller {
        /// Links in replies. AppKit would open any kind of address.
        #[unsafe(method(textView:clickedOnLink:atIndex:))]
        fn clicked_link(&self, _: &NSTextView, link: &AnyObject, _: usize) -> bool {
            let address = link.downcast_ref::<NSURL>().and_then(|u| u.absoluteString()).map(|s| s.to_string());
            if let Some(url) = address.and_then(|a| markdown::safe_link(&a)).and_then(|a| NSURL::URLWithString(&NSString::from_str(&a))) {
                NSWorkspace::sharedWorkspace().openURL(&url);
            }
            true
        }
    }

    unsafe impl NSTextFieldDelegate for Controller {}

    unsafe impl NSMenuDelegate for Controller {
        /// Lists the microphones that are connected now, each time the Voice menu opens.
        #[unsafe(method(menuNeedsUpdate:))]
        fn list_inputs(&self, menu: &NSMenu) {
            // The Provider menu shares this. What is found shows up while it is open.
            if UI.with(|ui| ui.get().is_some_and(|ui| *ui.provider_menu == *menu)) {
                return self.ivars().agent.look_for_providers();
            }
            let mtm = self.mtm();
            while menu.numberOfItems() > voice::MODELS.len() as isize {
                menu.removeItemAtIndex(menu.numberOfItems() - 1);
            }
            let add = |title: &str, action: Option<Sel>| {
                let i = unsafe { NSMenuItem::initWithTitle_action_keyEquivalent(NSMenuItem::alloc(mtm), &NSString::from_str(title), action, ns_string!("")) };
                unsafe { i.setTarget(Some(self)) };
                menu.addItem(&i);
                i
            };
            // One that is unplugged is not listed; until it is back, the default is used.
            let chosen = self.ivars().settings.lock().unwrap().voice_input.clone();
            let inputs = mic::inputs();
            menu.addItem(&NSMenuItem::separatorItem(mtm));
            add("Microphone", None);
            let default = add("System default", Some(sel!(pickInput:)));
            if !inputs.iter().any(|i| Some(&i.id) == chosen.as_ref()) {
                default.setState(NSControlStateValueOn);
            }
            for input in &inputs {
                let i = add(&input.name, Some(sel!(pickInput:)));
                unsafe { i.setRepresentedObject(Some(&NSString::from_str(&input.id))) };
                if Some(&input.id) == chosen.as_ref() {
                    i.setState(NSControlStateValueOn);
                }
            }
        }
    }

    impl Controller {
        #[unsafe(method(submit:))]
        fn submit(&self, _: &AnyObject) {
            UI.with(|ui| {
                let Some(ui) = ui.get() else { return };
                ui.send_input();
            });
        }
        #[unsafe(method(voice:))]
        fn voice(&self, _: &AnyObject) {
            UI.with(|ui| if let Some(ui) = ui.get() { talk::press(ui) });
        }
        #[unsafe(method(pickVoice:))]
        fn pick_voice(&self, item: &NSMenuItem) {
            let Some(model) = voice::MODELS.get(item.tag() as usize) else { return };
            UI.with(|ui| if let Some(ui) = ui.get() { talk::pick(ui, model) });
        }
        #[unsafe(method(pickInput:))]
        fn pick_input(&self, item: &NSMenuItem) {
            // "System default" carries no ID.
            let id = item.representedObject().and_then(|o| o.downcast::<NSString>().ok()).map(|s| s.to_string());
            UI.with(|ui| if let Some(ui) = ui.get() { talk::pick_input(ui, id) });
        }
        #[unsafe(method(stop:))]
        fn stop(&self, _: &AnyObject) {
            self.ivars().agent.stop("Stopped.");
        }
        #[unsafe(method(allow:))]
        fn allow(&self, _: &AnyObject) {
            UI.with(|ui| if let Some(ui) = ui.get() { ui.answer(true) });
        }
        #[unsafe(method(deny:))]
        fn deny(&self, _: &AnyObject) {
            UI.with(|ui| if let Some(ui) = ui.get() { ui.answer(false) });
        }
        #[unsafe(method(history:))]
        fn history(&self, _: &AnyObject) {
            UI.with(|ui| if let Some(ui) = ui.get() { ui.toggle_history() });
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
            let id = item.representedObject().and_then(|o| o.downcast::<NSString>().ok());
            if let Some(id) = id {
                self.ivars().agent.choose_model(&id.to_string());
            }
        }
        #[unsafe(method(pickProvider:))]
        fn pick_provider(&self, item: &NSMenuItem) {
            if let Some(provider) = provider::ALL.get(item.tag() as usize) {
                self.ivars().agent.choose_provider(*provider);
            }
        }
        #[unsafe(method(allowAll:))]
        fn allow_all(&self, _: &AnyObject) {
            UI.with(|ui| if let Some(ui) = ui.get() { trust::toggle(ui) });
        }
        #[unsafe(method(lowTokens:))]
        fn low_tokens(&self, _: &AnyObject) {
            let on = !self.ivars().ctl.low_tokens.load(SeqCst);
            self.ivars().agent.choose_low_tokens(on);
        }
        #[unsafe(method(usage:))]
        fn usage(&self, _: &AnyObject) {
            UI.with(|ui| if let Some(ui) = ui.get() { ui.toggle_usage() });
        }
        #[unsafe(method(openPane:))]
        fn open_pane(&self, button: &NSButton) {
            if let Some(pane) = PANES.get(button.tag() as usize) {
                pane.open();
            }
        }
        #[unsafe(method(reveal:))]
        fn reveal(&self, _: &AnyObject) {
            permissions::reveal();
        }
        #[unsafe(method(checkUpdates:))]
        fn check_updates(&self, _: &AnyObject) {
            UI.with(|ui| if let Some(ui) = ui.get() { update::check(ui) });
        }
        /// AppKit asks this about each item when a menu opens, which is the time to bring it up to date.
        #[unsafe(method(validateMenuItem:))]
        fn validate(&self, item: &NSMenuItem) -> bool {
            let action = item.action();
            if action == Some(sel!(checkUpdates:)) {
                item.setTitle(&NSString::from_str(&update::menu_title()));
            } else if action == Some(sel!(allowAll:)) {
                let on = self.ivars().ctl.allow_all.load(SeqCst);
                item.setState(if on { NSControlStateValueOn } else { NSControlStateValueOff });
            } else if action == Some(sel!(lowTokens:)) {
                let on = self.ivars().ctl.low_tokens.load(SeqCst);
                item.setState(if on { NSControlStateValueOn } else { NSControlStateValueOff });
            }
            if action == Some(sel!(pickProvider:)) {
                UI.with(|ui| ui.get().is_some_and(|ui| ui.installed.borrow().contains(&(item.tag() as usize))))
            } else {
                action != Some(sel!(allowAll:)) || UI.with(|ui| ui.get().is_some_and(trust::available))
            }
        }
        #[unsafe(method(quit:))]
        fn quit(&self, _: &AnyObject) {
            UI.with(|ui| if let Some(ui) = ui.get() { ui.quit() });
        }
    }
);

struct View {
    reply: String,
    status: Option<String>,
    question: Option<String>,
}

pub struct Ui {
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
    allow_all: Retained<NSButton>,
    deny: Retained<NSButton>,
    /// Shown while everything is allowed.
    warning: Retained<NSTextField>,
    warning_off: Retained<NSButton>,
    /// For each of `PANES`, and the last to show the app in Finder.
    panes: Vec<Retained<NSButton>>,
    /// The permissions that the user is being asked for.
    needs: RefCell<Vec<Pane>>,
    usage: Retained<NSButton>,
    spent: RefCell<Usage>,
    /// The panel explains the usage instead of showing the last reply.
    explaining: Cell<bool>,
    /// Never shown; measures the text in the field.
    ruler: Retained<NSTextField>,
    line: Retained<NSBox>,
    input: Retained<NSTextField>,
    mic: Retained<NSButton>,
    arrow: Retained<NSButton>,
    history: RefCell<History>,
    /// The panel shows the whole conversation instead of the last reply.
    expanded: Cell<bool>,
    /// What the text view holds, so that it is only filled again, and a selection only lost, when that changed.
    written: RefCell<(bool, Vec<Entry>, String)>,
    talk: Talk,
    voices: Vec<Retained<NSMenuItem>>,
    overlay: Retained<NSPanel>,
    border: Retained<CAShapeLayer>,
    ring: Retained<CAShapeLayer>,
    marks: Retained<CALayer>,
    account: Retained<NSMenuItem>,
    model_menu: Retained<NSMenu>,
    provider_menu: Retained<NSMenu>,
    /// Positions in `provider::ALL`. The others are greyed out.
    installed: RefCell<Vec<usize>>,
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

pub fn run(agent: Arc<Agent>, ctl: Arc<Control>, settings: Arc<Mutex<Settings>>, opening: Opening, startup_note: Option<String>) {
    let mtm = MainThreadMarker::new().expect("the UI must start on the main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    let ui = Ui::build(mtm, agent.clone(), ctl, settings);
    UI.with(|cell| {
        let _ = cell.set(ui);
        let ui = cell.get().unwrap();
        match opening {
            Opening::Focused => ui.show(),
            Opening::Visible => ui.appear(),
            Opening::Hidden => {}
        }
        let permitted = ui.permitted();
        if let Some(mut note) = startup_note {
            let access = Access::here();
            if !permitted {
                note += &format!("\n\n{}", access.request());
            }
            ui.handle(Event::Problem(note));
            ui.need(if permitted { vec![] } else { access.missing() });
        }
    });
    agent.warm_up();
    app.run();
}

impl talk::Panel for Ui {
    fn talk(&self) -> &Talk {
        &self.talk
    }

    fn control(&self) -> &Control {
        &self.ctl
    }

    fn warn(&self, question: &str, text: &str, yes: &str) -> bool {
        let alert = NSAlert::new(self.mtm);
        alert.setAlertStyle(NSAlertStyle::Critical);
        alert.setMessageText(&NSString::from_str(question));
        alert.setInformativeText(&NSString::from_str(text));
        // The first button is the one that Return presses.
        alert.addButtonWithTitle(ns_string!("Cancel"));
        alert.addButtonWithTitle(&NSString::from_str(yes)).setHasDestructiveAction(true);
        // Without a Dock icon, the app does not come to the front by itself.
        NSApplication::sharedApplication(self.mtm).activate();
        alert.runModal() == NSAlertSecondButtonReturn
    }

    fn say(&self, text: String) {
        self.history.borrow_mut().add(Entry::Note(text.clone()));
        self.needs.replace(if text == mic::NOT_ALLOWED { vec![Pane::Microphone] } else { vec![] });
        self.explaining.set(false);
        self.view.borrow_mut().reply = text;
        self.panel.orderFrontRegardless();
        self.layout();
    }

    fn appear(&self) {
        self.panel.orderFrontRegardless();
        self.publish_frame();
    }

    /// Stays visible but hands the keyboard back to the app underneath.
    fn let_go(&self) {
        release_keyboard(&self.panel);
        self.ctl.panel_has_keyboard.store(self.panel.isKeyWindow(), SeqCst);
    }

    fn field_is_empty(&self) -> bool {
        self.input.stringValue().to_string().trim().is_empty()
    }

    fn answer(&self, yes: bool) {
        self.history.borrow_mut().answered(yes, self.view.borrow().question.as_deref());
        self.ctl.answer(yes);
    }

    fn send(&self, text: String) {
        if self.permitted() {
            self.history.borrow_mut().add(Entry::You(text.clone()));
            self.controller.ivars().agent.send(text);
        }
    }

    fn show_voice(&self) {
        let chosen = self.talk.chosen();
        for (item, model) in self.voices.iter().zip(&voice::MODELS) {
            item.setState(if chosen.as_deref() == Some(model.id) { NSControlStateValueOn } else { NSControlStateValueOff });
        }
        let (symbol, color, tip) = self.mic_look();
        self.input.setPlaceholderString(Some(&NSString::from_str(&self.talk.hint())));
        let tip = NSString::from_str(tip);
        self.mic.setImage(NSImage::imageWithSystemSymbolName_accessibilityDescription(&NSString::from_str(symbol), Some(&tip)).as_deref());
        self.mic.setContentTintColor(Some(&color));
        self.mic.setToolTip(Some(&tip));
        // Turning the questions off or on again.
        self.layout();
    }
}

/// Ordering a nonactivating panel out releases AppKit's keyboard grab. Keep the
/// out/front pair in one unanimated transaction so submitting never visibly hides it.
fn release_keyboard(panel: &NSPanel) {
    if !panel.isKeyWindow() || !panel.isVisible() {
        return;
    }
    let animation = panel.animationBehavior();
    panel.setAnimationBehavior(NSWindowAnimationBehavior::None);
    NSAnimationContext::beginGrouping();
    let context = NSAnimationContext::currentContext();
    context.setDuration(0.0);
    context.setAllowsImplicitAnimation(false);
    panel.orderOut(None);
    panel.orderFrontRegardless();
    NSAnimationContext::endGrouping();
    panel.setAnimationBehavior(animation);
}

/// A reply with its Markdown drawn. `more` ends it with the space before the next message.
fn styled(mtm: MainThreadMarker, text: &str, more: bool) -> Retained<NSMutableAttributedString> {
    let all = NSMutableAttributedString::new();
    let blocks = markdown::parse(text);
    let fonts = NSFontManager::sharedFontManager(mtm);
    for (n, block) in blocks.iter().enumerate() {
        let last = n + 1 == blocks.len();
        let list = |b: &markdown::Block| matches!(b.kind, Kind::Item { .. });
        let style = NSMutableParagraphStyle::new();
        style.setParagraphSpacing(match blocks.get(n + 1) {
            Some(next) if list(block) && list(next) => 3.0,
            Some(_) => 8.0,
            None if more => 12.0,
            None => 0.0,
        });
        let (size, heavy): (f64, bool) = match block.kind {
            Kind::Heading(1) => (18.0, true),
            Kind::Heading(2) => (16.0, true),
            Kind::Heading(_) => (14.5, true),
            Kind::Code => (12.5, false),
            _ => (14.0, false),
        };
        let mut lead = String::new();
        if let Kind::Item { depth, marker } = &block.kind {
            let (from, to) = (18.0 * *depth as f64, 18.0 * *depth as f64 + 20.0);
            style.setFirstLineHeadIndent(from);
            style.setHeadIndent(to);
            let stop = unsafe { NSTextTab::initWithTextAlignment_location_options(NSTextTab::alloc(), NSTextAlignment::Left, to, &NSDictionary::new()) };
            style.setTabStops(Some(&NSArray::from_retained_slice(&[stop])));
            lead = format!("{}\t", marker.as_deref().unwrap_or(""));
        }
        let add = |text: &str, span: &markdown::Span| {
            let code = span.code || block.kind == Kind::Code;
            let weight = if heavy || span.bold { unsafe { NSFontWeightBold } } else { unsafe { NSFontWeightRegular } };
            let mut font = if code { NSFont::monospacedSystemFontOfSize_weight(size.min(12.5), weight) } else { NSFont::systemFontOfSize_weight(size, weight) };
            if span.italic {
                font = fonts.convertFont_toHaveTrait(&font, NSFontTraitMask::ItalicFontMask);
            }
            // Line breaks inside a paragraph must not start a new one, with its spacing.
            let text = NSString::from_str(&text.replace("\r\n", "\n").replace('\n', "\u{2028}"));
            let part = NSMutableAttributedString::initWithString(NSMutableAttributedString::alloc(), &text);
            let whole = NSRange::new(0, text.length());
            let set = |key: &NSAttributedStringKey, value: &AnyObject| unsafe { part.addAttribute_value_range(key, value, whole) };
            unsafe {
                set(NSFontAttributeName, &font);
                set(NSForegroundColorAttributeName, &NSColor::labelColor());
                set(NSParagraphStyleAttributeName, &style);
                if code {
                    set(NSBackgroundColorAttributeName, &NSColor::quaternaryLabelColor());
                }
                if let Some(url) = span.link.as_deref().and_then(|l| NSURL::URLWithString(&NSString::from_str(l))) {
                    set(NSLinkAttributeName, &url);
                    set(NSToolTipAttributeName, &NSString::from_str(span.link.as_deref().unwrap_or_default()));
                }
            }
            all.appendAttributedString(&part);
        };
        let plain = markdown::Span::default();
        if !lead.is_empty() {
            add(&lead, &plain);
        }
        if block.kind == Kind::Rule {
            add(&"─".repeat(20), &plain);
        }
        for span in &block.spans {
            add(&span.text, span);
        }
        if !last || more {
            // A real end of the paragraph, unlike the line breaks above.
            all.mutableString().appendString(ns_string!("\n"));
        }
    }
    all
}

impl Ui {
    fn build(mtm: MainThreadMarker, agent: Arc<Agent>, ctl: Arc<Control>, settings: Arc<Mutex<Settings>>) -> Ui {
        let controller: Retained<Controller> = {
            let this = Controller::alloc(mtm).set_ivars(Links { agent: agent.clone(), ctl: ctl.clone(), settings: settings.clone() });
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
        panel.setTitle(ns_string!("DeskPincer"));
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
        reply.setDelegate(Some(ProtocolObject::from_ref(&*controller)));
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
        let allow_all = button(trust::BUTTON, sel!(allowAll:));
        allow_all.setHasDestructiveAction(true);
        let warning = label(12.0, &NSColor::systemRedColor());
        warning.setFont(Some(&NSFont::systemFontOfSize_weight(12.0, unsafe { NSFontWeightMedium })));
        warning.setStringValue(&NSString::from_str(trust::ON));
        let warning_off = button(trust::OFF, sel!(allowAll:));
        warning_off.setControlSize(NSControlSize::Small);
        warning_off.sizeToFit();
        let panes: Vec<_> = PANES
            .iter()
            .enumerate()
            .map(|(n, pane)| {
                let b = button(pane.button(), sel!(openPane:));
                b.setTag(n as isize);
                b
            })
            .chain([button("Reveal in Finder", sel!(reveal:))])
            .collect();
        let usage = button("", sel!(usage:));
        usage.setBordered(false);
        usage.setFont(Some(&NSFont::systemFontOfSize(11.0)));
        usage.setContentTintColor(Some(&NSColor::secondaryLabelColor()));
        usage.setAlignment(NSTextAlignment::Left);
        usage.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        usage.setToolTip(Some(ns_string!("What these numbers mean")));
        let ruler = label(17.0, &NSColor::labelColor());

        let line = NSBox::initWithFrame(NSBox::alloc(mtm), rect(0.0, 0.0, WIDTH, 1.0));
        line.setBoxType(NSBoxType::Separator);

        let input = NSTextField::initWithFrame(NSTextField::alloc(mtm), rect(0.0, 0.0, WIDTH, 24.0));
        input.setBordered(false);
        input.setDrawsBackground(false);
        input.setFocusRingType(NSFocusRingType::None);
        input.setFont(Some(&NSFont::systemFontOfSize(17.0)));
        input.setPlaceholderString(Some(ns_string!("What should I do?")));
        if let Some(cell) = input.cell() {
            // Long text wraps, and the panel makes room for it.
            cell.setUsesSingleLineMode(false);
            cell.setScrollable(false);
            cell.setWraps(true);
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
        let arrow = button("", sel!(history:));
        arrow.setBordered(false);
        arrow.setImagePosition(NSCellImagePosition::ImageOnly);
        arrow.setContentTintColor(Some(&NSColor::secondaryLabelColor()));

        let parts: [&NSView; 15] =
            [&scroll, &spinner, &status, &stop, &question, &allow, &allow_all, &deny, &warning, &warning_off, &line, &input, &mic, &arrow, &usage];
        for v in parts {
            body.addSubview(v);
        }
        for b in &panes {
            body.addSubview(b);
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
        let account = item("Connecting…", None, "");
        menu.addItem(&account);
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        menu.addItem(&item("Open DeskPincer", Some(sel!(open:)), ""));
        menu.addItem(&item("New Conversation", Some(sel!(newChat:)), ""));
        let provider_item = item("Provider", None, "");
        let provider_menu = NSMenu::new(mtm);
        for (n, provider) in provider::ALL.iter().enumerate() {
            let i = item(provider.name(), Some(sel!(pickProvider:)), "");
            i.setTag(n as isize);
            provider_menu.addItem(&i);
        }
        provider_menu.setDelegate(Some(ProtocolObject::from_ref(&*controller)));
        provider_item.setSubmenu(Some(&provider_menu));
        menu.addItem(&provider_item);
        let model_item = item("Model", None, "");
        let model_menu = NSMenu::new(mtm);
        model_item.setSubmenu(Some(&model_menu));
        menu.addItem(&model_item);
        let voice_item = item("Voice", None, "");
        let voice_menu = NSMenu::new(mtm);
        let voices: Vec<_> = voice::MODELS
            .iter()
            .enumerate()
            .map(|(n, model)| {
                let i = item(&model.title(), Some(sel!(pickVoice:)), "");
                i.setTag(n as isize);
                voice_menu.addItem(&i);
                i
            })
            .collect();
        voice_menu.setDelegate(Some(ProtocolObject::from_ref(&*controller)));
        voice_item.setSubmenu(Some(&voice_menu));
        menu.addItem(&voice_item);
        menu.addItem(&item("Low Token Usage", Some(sel!(lowTokens:)), ""));
        menu.addItem(&item(trust::TITLE, Some(sel!(allowAll:)), ""));
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        menu.addItem(&item(&update::menu_title(), Some(sel!(checkUpdates:)), ""));
        menu.addItem(&item("Quit DeskPincer", Some(sel!(quit:)), "q"));
        let status_item = NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
        if let Some(b) = status_item.button(mtm) {
            let data = NSData::with_bytes(include_bytes!("../../icons/tray.png"));
            if let Some(image) = NSImage::initWithData(NSImage::alloc(), &data) {
                image.setSize(NSSize::new(18.0, 18.0));
                image.setTemplate(true);
                b.setImage(Some(&image));
            }
            b.setToolTip(Some(ns_string!("DeskPincer")));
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
            mtm, ctl: ctl.clone(), panel, body, scroll, reply, spinner, status, stop, question, allow, allow_all, deny, warning, warning_off, panes, usage, ruler, line, input, mic, arrow, voices, overlay, border, ring, marks,
            account, model_menu, provider_menu, installed: RefCell::default(), _status_item: status_item, controller,
            talk: Talk::new(agent, ctl.clone(), settings.clone()),
            needs: RefCell::default(), spent: RefCell::default(), explaining: Cell::new(false),
            history: RefCell::default(), expanded: Cell::new(false), written: RefCell::default(),
            view: RefCell::new(View { reply: String::new(), status: None, question: None }),
        };
        ui.list_models(&[], "");
        ui.show_voice();
        ui.place();
        ui.layout();
        ui
    }

    /// Whether a restart would get in nobody's way. None if it would. If the user asked for it, only work counts.
    pub fn rest(&self, asked: bool) -> Option<Rest> {
        let idle = !self.ctl.busy.load(SeqCst) && !self.ctl.confirming.load(SeqCst) && !self.talk.is_on() && !self.talk.is_downloading();
        let rest = Rest { conversation: !self.history.borrow().entries().is_empty(), visible: self.panel.isVisible() };
        // Someone may still be reading.
        (idle && (asked || self.field_is_empty() && !(rest.conversation && rest.visible))).then_some(rest)
    }

    pub fn quit(&self) {
        self.controller.ivars().agent.shut_down();
        voice::shut_down();
        talk::stop(self);
        NSApplication::sharedApplication(self.mtm).terminate(None);
    }

    fn list_providers(&self, list: &[(Provider, bool)], current: Provider) {
        let installed = |p: Provider| list.iter().any(|(q, there)| *q == p && *there);
        *self.installed.borrow_mut() = (0..provider::ALL.len()).filter(|n| installed(provider::ALL[*n])).collect();
        for (n, p) in provider::ALL.into_iter().enumerate() {
            let Some(item) = self.provider_menu.itemWithTag(n as isize) else { continue };
            let title = if installed(p) { p.name().to_string() } else { format!("{} (not installed)", p.name()) };
            item.setTitle(&NSString::from_str(&title));
            item.setState(if p == current { NSControlStateValueOn } else { NSControlStateValueOff });
        }
        self.provider_menu.update();
    }

    fn list_models(&self, list: &[(String, String)], current: &str) {
        self.model_menu.removeAllItems();
        let add = |title: &str, action: Option<Sel>| {
            let i = unsafe { NSMenuItem::initWithTitle_action_keyEquivalent(NSMenuItem::alloc(self.mtm), &NSString::from_str(title), action, ns_string!("")) };
            unsafe { i.setTarget(Some(&self.controller)) };
            self.model_menu.addItem(&i);
            i
        };
        if list.is_empty() {
            add("Not known yet", None);
        }
        for (id, title) in list {
            let i = add(title, Some(sel!(pickModel:)));
            unsafe { i.setRepresentedObject(Some(&NSString::from_str(id))) };
            i.setState(if id == current { NSControlStateValueOn } else { NSControlStateValueOff });
        }
    }

    fn send_input(&self) {
        let text = self.input.stringValue().to_string();
        if text.trim().is_empty() || !self.permitted() {
            return;
        }
        self.input.setStringValue(ns_string!(""));
        self.let_go();
        self.send(text.trim().to_string());
    }

    fn mic_look(&self) -> (&str, Retained<NSColor>, &str) {
        if self.talk.is_on() {
            ("mic.fill", NSColor::systemRedColor(), "Turn the microphone off")
        } else if self.talk.is_downloading() {
            ("arrow.down.circle", NSColor::secondaryLabelColor(), "Downloading for voice")
        } else {
            ("mic", NSColor::secondaryLabelColor(), "Speak instead of typing")
        }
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
        if self.ctl.busy.load(SeqCst) || self.ctl.just_stopped() {
            self.let_go()
        } else if !talk::stop(self) {
            self.hide()
        }
    }

    /// Checks the two macOS permissions, asking for whatever is missing.
    fn permitted(&self) -> bool {
        let access = Access::here();
        if access.complete() {
            return true;
        }
        permissions::ask(access);
        self.ask_access(access);
        permissions::watch(access);
        false
    }

    /// Says what is missing, with buttons that open the right pages.
    pub fn ask_access(&self, access: Access) {
        self.handle(Event::Problem(access.request()));
        self.need(access.missing());
    }

    fn need(&self, panes: Vec<Pane>) {
        self.needs.replace(panes);
        self.layout();
    }

    fn toggle_usage(&self) {
        self.expanded.set(false);
        self.explaining.set(!self.explaining.get());
        self.layout();
    }

    fn handle(&self, e: Event) {
        self.history.borrow_mut().record(&e);
        if matches!(e, Event::Working(_) | Event::Reply(_) | Event::Stopped(_) | Event::Problem(_)) {
            self.needs.borrow_mut().clear();
        }
        if matches!(e, Event::Reply(_) | Event::Stopped(_) | Event::Problem(_)) {
            self.explaining.set(false);
        }
        let mut view = self.view.borrow_mut();
        match e {
            Event::Working(what) => {
                if view.status.is_none() {
                    view.reply.clear();
                }
                view.status = Some(what);
            }
            Event::Reply(text) => view.reply = text,
            Event::Failed(why) => eprintln!("deskpincer: a step failed: {why}"),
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
            Event::Providers(list, current) => return self.list_providers(&list, current),
            Event::Models(list, current) => return self.list_models(&list, &current),
            Event::Usage(now) => {
                drop(view);
                self.spent.replace(now);
                return self.layout();
            }
        }
        let working = view.status.is_some();
        drop(view);
        self.layout();
        self.show_control(working);
    }

    fn toggle_history(&self) {
        self.explaining.set(false);
        self.expanded.set(!self.expanded.get());
        self.layout();
    }

    /// Fills the text view with the last reply or the whole conversation. Returns whether there is anything to show.
    fn write(&self) -> bool {
        let entries = if self.expanded.get() {
            let kept = self.history.borrow().entries().to_vec();
            if kept.is_empty() { vec![Entry::Note(NOTHING_YET.into())] } else { kept }
        } else {
            let reply = if self.explaining.get() { self.spent.borrow().details() } else { self.view.borrow().reply.clone() };
            if reply.is_empty() { vec![] } else { vec![Entry::Reply(reply)] }
        };
        let any = !entries.is_empty();
        // The faint colour is worked out for light or dark, so a change of that counts too.
        let now = (self.expanded.get(), entries, self.panel.effectiveAppearance().name().to_string());
        let faint = |alpha| NSColor::labelColor().colorWithAlphaComponent(alpha);
        if *self.written.borrow() == now {
            return any;
        }
        let all = NSMutableAttributedString::new();
        for (n, e) in now.1.iter().enumerate() {
            if let Entry::Reply(t) = e {
                all.appendAttributedString(&styled(self.mtm, t, n + 1 < now.1.len()));
                continue;
            }
            let (text, size, color, side) = match e {
                Entry::You(t) => (t.clone(), 14.0, faint(0.8), NSTextAlignment::Right),
                Entry::Reply(_) => unreachable!(),
                Entry::Step(t) | Entry::Note(t) => (if now.0 { format!("•  {t}") } else { t.clone() }, 12.0, faint(0.65), NSTextAlignment::Left),
                Entry::NewConversation => ("New conversation".into(), 12.0, faint(0.5), NSTextAlignment::Center),
            };
            let style = NSMutableParagraphStyle::new();
            style.setAlignment(side);
            let small = |e: Option<&Entry>| matches!(e, Some(Entry::Step(_) | Entry::Note(_)));
            if n + 1 < now.1.len() {
                style.setParagraphSpacing(if small(Some(e)) && small(now.1.get(n + 1)) { 3.0 } else { 12.0 });
            }
            if side == NSTextAlignment::Right {
                style.setHeadIndent(70.0);
                style.setFirstLineHeadIndent(70.0);
            }
            // Line breaks inside one message must not start a new paragraph, with its spacing.
            let text = text.replace("\r\n", "\n").replace('\n', "\u{2028}") + if n + 1 < now.1.len() { "\n" } else { "" };
            let font = NSFont::systemFontOfSize_weight(size, if side == NSTextAlignment::Right { unsafe { NSFontWeightMedium } } else { unsafe { NSFontWeightRegular } });
            let keys = unsafe { [NSFontAttributeName, NSForegroundColorAttributeName, NSParagraphStyleAttributeName] };
            let values: [&AnyObject; 3] = [&font, &color, &style];
            let looks = NSDictionary::from_slices(&keys, &values);
            let part = unsafe { NSAttributedString::initWithString_attributes(NSAttributedString::alloc(), &NSString::from_str(&text), Some(&looks)) };
            all.appendAttributedString(&part);
        }
        if let Some(storage) = unsafe { self.reply.textStorage() } {
            storage.setAttributedString(&all);
        }
        self.written.replace(now);
        any
    }

    /// Room for what is typed, up to a few lines. Beyond that the field scrolls.
    fn typed_height(&self, width: f64) -> f64 {
        let mut text = self.input.stringValue().to_string();
        if text.is_empty() {
            return LINE;
        }
        if text.ends_with('\n') {
            // Otherwise the empty last line, where the cursor is, does not count.
            text.push(' ');
        }
        self.ruler.setStringValue(&NSString::from_str("X"));
        let one = self.ruler.sizeThatFits(NSSize::new(width, 10_000.0)).height;
        self.ruler.setStringValue(&NSString::from_str(&text));
        let all = self.ruler.sizeThatFits(NSSize::new(width, 10_000.0)).height;
        LINE + (all - one).clamp(0.0, one * (MAX_LINES - 1.0)).ceil()
    }

    /// Stacks whatever is currently needed above the input row and grows the panel upwards.
    fn layout(&self) {
        let open = self.expanded.get();
        let was_open = self.written.borrow().0;
        let seen = self.scroll.contentView().bounds();
        // New messages scroll into view, unless the user is reading further up.
        let at_end = !was_open || seen.origin.y + seen.size.height >= self.reply.frame().size.height - 4.0;
        let any = self.write();
        let view = self.view.borrow();
        let inner = WIDTH - 2.0 * PAD;
        let typed = self.typed_height(inner - 68.0);
        let row = FOOT + ROW - LINE + typed;
        self.usage.setTitle(&NSString::from_str(&self.spent.borrow().line()));
        self.usage.setFrame(rect(PAD, 6.0, inner, 16.0));
        self.input.setFrame(rect(PAD, FOOT + (ROW - LINE) / 2.0, inner - 68.0, typed));
        self.mic.setFrame(rect(WIDTH - PAD - 58.0, FOOT + (ROW - 28.0) / 2.0, 28.0, 28.0));
        self.arrow.setFrame(rect(WIDTH - PAD - 26.0, FOOT + (ROW - 28.0) / 2.0, 28.0, 28.0));
        let (symbol, tip) = if open { ("chevron.down", "Hide the conversation") } else { ("chevron.up", "Show the conversation so far") };
        let tip = NSString::from_str(tip);
        self.arrow.setImage(NSImage::imageWithSystemSymbolName_accessibilityDescription(&NSString::from_str(symbol), Some(&tip)).as_deref());
        self.arrow.setToolTip(Some(&tip));
        let mut y = row;

        let free = self.ctl.allow_all.load(SeqCst);
        self.warning.setHidden(!free);
        self.warning_off.setHidden(!free);
        if free {
            let b = self.warning_off.frame().size;
            self.warning_off.setFrameOrigin(NSPoint::new(WIDTH - PAD - b.width, y + (32.0 - b.height) / 2.0));
            self.warning.setFrame(rect(PAD, y + 8.0, inner - b.width - 12.0, 16.0));
            y += 32.0;
        }

        let needs = self.needs.borrow();
        let mut left = PAD;
        let mut tall = 0.0;
        // From the bottom up, so the last row comes first.
        for (n, b) in self.panes.iter().enumerate().rev() {
            // Finder helps where a list can lack the app.
            let wanted = PANES.get(n).map_or(needs.iter().any(|p| *p != Pane::Microphone), |p| needs.contains(p));
            b.setHidden(!wanted);
            if !wanted {
                continue;
            }
            let size = b.frame().size;
            if tall > 0.0 && left + size.width > WIDTH - PAD {
                left = PAD;
                y += tall + 4.0;
            }
            if tall == 0.0 {
                y += 12.0;
            }
            b.setFrameOrigin(NSPoint::new(left, y));
            left += size.width + 8.0;
            tall = size.height;
        }
        y += tall;
        drop(needs);

        let question = view.question.as_deref();
        for v in [&self.allow, &self.allow_all, &self.deny] {
            v.setHidden(question.is_none());
        }
        self.question.setHidden(question.is_none());
        if let Some(q) = question {
            y += 12.0;
            let (a, all) = (self.allow.frame().size, self.allow_all.frame().size);
            self.allow.setFrameOrigin(NSPoint::new(WIDTH - PAD - a.width, y));
            self.allow_all.setFrameOrigin(NSPoint::new(WIDTH - PAD - a.width - 8.0 - all.width, y));
            self.deny.setFrameOrigin(NSPoint::new(PAD, y));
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

        self.scroll.setHidden(!any);
        if any {
            let room = self.panel.screen().map_or(MAX_HISTORY, |s| s.visibleFrame().size.height * 0.6);
            let most = if open || self.explaining.get() { MAX_HISTORY.min(room) } else { MAX_REPLY };
            self.scroll.setFrameSize(NSSize::new(inner, most));
            let height = unsafe { self.reply.layoutManager().zip(self.reply.textContainer()) }
                .map(|(manager, container)| {
                    manager.ensureLayoutForTextContainer(&container);
                    let used = manager.usedRectForTextContainer(&container);
                    used.origin.y + used.size.height
                })
                .unwrap_or(most);
            let h = height.ceil().min(most);
            let gap = if status.is_some() { 0.0 } else { 14.0 };
            self.scroll.setFrame(rect(PAD, y + gap, inner, h));
            // It only learns its new height at the next chance it gets, which is too late for scrolling.
            self.reply.sizeToFit();
            if open && at_end {
                self.reply.scrollRangeToVisible(NSRange::new(self.reply.string().length(), 0));
            }
            y += gap + h + 14.0;
        }

        self.line.setHidden(y <= row);
        self.line.setFrame(rect(0.0, row, WIDTH, 1.0));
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
