//! Reads and drives other apps through the macOS Accessibility API.
//!
//! This is what makes the agent quick: buttons and fields arrive as a short text list
//! with exact positions, so the model rarely has to work out pixels from a picture.

use accessibility_sys::*;
use core_foundation::array::CFArray;
use core_foundation::base::{CFGetTypeID, CFRelease, CFRetain, CFType, CFTypeRef, TCFType};
use core_foundation::boolean::CFBoolean;
use core_foundation::number::CFNumber;
use core_foundation::string::CFString;
use core_graphics::geometry::{CGPoint, CGRect, CGSize};
use std::ffi::c_void;
use std::time::{Duration, Instant};

pub struct El(AXUIElementRef);

// AXUIElement is an immutable CF handle, and every call on it is a message to another process.
unsafe impl Send for El {}
unsafe impl Sync for El {}

impl Clone for El {
    fn clone(&self) -> Self {
        unsafe { CFRetain(self.0 as CFTypeRef) };
        El(self.0)
    }
}

impl Drop for El {
    fn drop(&mut self) {
        unsafe { CFRelease(self.0 as CFTypeRef) }
    }
}

pub fn trusted() -> bool {
    unsafe { AXIsProcessTrusted() }
}

/// Shows the system's "allow this app" prompt if the app is not yet allowed.
pub fn request_trust() {
    use core_foundation::dictionary::CFDictionary;
    unsafe {
        let key = CFString::wrap_under_get_rule(kAXTrustedCheckOptionPrompt);
        let options = CFDictionary::from_CFType_pairs(&[(key, CFBoolean::true_value())]);
        AXIsProcessTrustedWithOptions(options.as_concrete_TypeRef());
    }
}

fn as_element(value: &CFType) -> Option<El> {
    unsafe {
        if CFGetTypeID(value.as_CFTypeRef()) != AXUIElementGetTypeID() {
            return None;
        }
        CFRetain(value.as_CFTypeRef());
        Some(El(value.as_CFTypeRef() as AXUIElementRef))
    }
}

fn as_elements(value: &CFType) -> Vec<El> {
    let Some(array) = value.downcast::<CFArray>() else { return vec![] };
    array
        .iter()
        .filter_map(|p| as_element(&unsafe { CFType::wrap_under_get_rule(*p as CFTypeRef) }))
        .collect()
}

fn as_text(value: &CFType) -> Option<String> {
    if let Some(s) = value.downcast::<CFString>() {
        return Some(s.to_string());
    }
    if let Some(n) = value.downcast::<CFNumber>() {
        return n.to_f64().map(|f| f.to_string());
    }
    value.downcast::<CFBoolean>().map(|b| bool::from(b).to_string())
}

fn as_bool(value: &CFType) -> Option<bool> {
    value.downcast::<CFBoolean>().map(bool::from)
}

fn as_geometry<T: Default>(value: &CFType, kind: AXValueType) -> Option<T> {
    unsafe {
        let raw = value.as_CFTypeRef();
        if CFGetTypeID(raw) != AXValueGetTypeID() || AXValueGetType(raw as AXValueRef) != kind {
            return None;
        }
        let mut out = T::default();
        AXValueGetValue(raw as AXValueRef, kind, &mut out as *mut T as *mut c_void).then_some(out)
    }
}

impl El {
    pub fn app(pid: i32) -> El {
        unsafe {
            let el = AXUIElementCreateApplication(pid);
            // A hung app must not hang the agent.
            AXUIElementSetMessagingTimeout(el, 1.0);
            El(el)
        }
    }

    /// Stands for the whole screen; useful only for `at`.
    pub fn everything() -> El {
        unsafe {
            let el = AXUIElementCreateSystemWide();
            AXUIElementSetMessagingTimeout(el, 1.0);
            El(el)
        }
    }

    pub fn pid(&self) -> Option<i32> {
        let mut pid = 0;
        (unsafe { AXUIElementGetPid(self.0, &mut pid) } == kAXErrorSuccess).then_some(pid)
    }

    fn attr(&self, name: &str) -> Option<CFType> {
        let mut out: CFTypeRef = std::ptr::null();
        let name = CFString::new(name);
        let err = unsafe { AXUIElementCopyAttributeValue(self.0, name.as_concrete_TypeRef(), &mut out) };
        (err == kAXErrorSuccess && !out.is_null()).then(|| unsafe { CFType::wrap_under_create_rule(out) })
    }

    pub fn text(&self, name: &str) -> Option<String> {
        self.attr(name).and_then(|v| as_text(&v)).filter(|s| !s.trim().is_empty())
    }

    pub fn el(&self, name: &str) -> Option<El> {
        self.attr(name).and_then(|v| as_element(&v))
    }

    pub fn els(&self, name: &str) -> Vec<El> {
        self.attr(name).map(|v| as_elements(&v)).unwrap_or_default()
    }

    pub fn role(&self) -> String {
        self.text("AXRole").unwrap_or_default()
    }

    pub fn is_secure(&self) -> bool {
        self.text("AXSubrole").as_deref() == Some("AXSecureTextField")
    }

    pub fn frame(&self) -> Option<CGRect> {
        let origin: CGPoint = as_geometry(&self.attr("AXPosition")?, kAXValueTypeCGPoint)?;
        let size: CGSize = as_geometry(&self.attr("AXSize")?, kAXValueTypeCGSize)?;
        Some(CGRect::new(&origin, &size))
    }

    pub fn set_flag(&self, name: &str, on: bool) {
        let name = CFString::new(name);
        unsafe { AXUIElementSetAttributeValue(self.0, name.as_concrete_TypeRef(), CFBoolean::from(on).as_CFTypeRef()) };
    }

    /// Selects a field's whole text, for apps where Command-A is not wired up.
    pub fn select_all(&self) {
        let length = self.text("AXValue").map_or(0, |v| v.encode_utf16().count());
        let range = core_foundation::base::CFRange::init(0, length as isize);
        let name = CFString::new("AXSelectedTextRange");
        unsafe {
            let value = AXValueCreate(kAXValueTypeCFRange, &range as *const _ as *const c_void);
            if !value.is_null() {
                AXUIElementSetAttributeValue(self.0, name.as_concrete_TypeRef(), value as CFTypeRef);
                CFRelease(value as CFTypeRef);
            }
        }
    }

    pub fn press(&self) -> bool {
        let name = CFString::new("AXPress");
        unsafe { AXUIElementPerformAction(self.0, name.as_concrete_TypeRef()) == kAXErrorSuccess }
    }

    pub fn at(&self, x: f64, y: f64) -> Option<El> {
        let mut out: AXUIElementRef = std::ptr::null_mut();
        let err = unsafe { AXUIElementCopyElementAtPosition(self.0, x as f32, y as f32, &mut out) };
        (err == kAXErrorSuccess && !out.is_null()).then(|| El(out))
    }

    /// The best human-readable name for this element.
    pub fn label(&self) -> String {
        ["AXTitle", "AXDescription", "AXHelp", "AXPlaceholderValue"]
            .iter()
            .find_map(|n| self.text(n))
            .or_else(|| self.el("AXTitleUIElement").and_then(|t| t.text("AXValue")))
            .or_else(|| (self.role() == "AXStaticText").then(|| self.text("AXValue")).flatten())
            .unwrap_or_default()
    }

    /// Names of this element and the control that contains it. A click on the word inside
    /// a button hits the text, so the button's own name has to be looked up as well.
    pub fn control_label(&self) -> String {
        let mut names = vec![];
        let mut cur = Some(self.clone());
        for _ in 0..5 {
            let Some(el) = cur else { break };
            let label = el.label();
            if !label.is_empty() && !names.contains(&label) {
                names.push(label);
            }
            if is_control(&el.role()) {
                break;
            }
            cur = el.el("AXParent");
        }
        names.join(" / ")
    }

    fn describe(&self) -> Option<Node> {
        const NAMES: [&str; 13] = [
            "AXRole", "AXSubrole", "AXTitle", "AXDescription", "AXValue", "AXPosition", "AXSize",
            "AXEnabled", "AXFocused", "AXPlaceholderValue", "AXHelp", "AXSelected", "AXChildren",
        ];
        let names: Vec<CFString> = NAMES.iter().map(|n| CFString::new(n)).collect();
        let names = CFArray::from_CFTypes(&names);
        let mut out = std::ptr::null();
        let values: CFArray = unsafe {
            let err = AXUIElementCopyMultipleAttributeValues(self.0, names.as_concrete_TypeRef(), 0, &mut out);
            if err != kAXErrorSuccess || out.is_null() {
                return None;
            }
            CFArray::wrap_under_create_rule(out)
        };
        let get = |i: isize| values.get(i).map(|p| unsafe { CFType::wrap_under_get_rule(*p as CFTypeRef) });
        let text = |i| get(i).and_then(|v| v.downcast::<CFString>()).map(|s| s.to_string()).filter(|s| !s.trim().is_empty());
        let origin: Option<CGPoint> = get(5).and_then(|v| as_geometry(&v, kAXValueTypeCGPoint));
        let size: Option<CGSize> = get(6).and_then(|v| as_geometry(&v, kAXValueTypeCGSize));
        Some(Node {
            role: text(0)?,
            secure: text(1).as_deref() == Some("AXSecureTextField"),
            label: text(2).or_else(|| text(3)).or_else(|| text(9)).or_else(|| text(10)).unwrap_or_default(),
            value: get(4).and_then(|v| as_text(&v)).unwrap_or_default(),
            frame: origin.zip(size).map(|(o, s)| CGRect::new(&o, &s)),
            enabled: get(7).and_then(|v| as_bool(&v)).unwrap_or(true),
            focused: get(8).and_then(|v| as_bool(&v)).unwrap_or(false),
            selected: get(11).and_then(|v| as_bool(&v)).unwrap_or(false),
            children: get(12).map(|v| as_elements(&v)).unwrap_or_default(),
        })
    }
}

struct Node {
    role: String,
    secure: bool,
    label: String,
    value: String,
    frame: Option<CGRect>,
    enabled: bool,
    focused: bool,
    selected: bool,
    children: Vec<El>,
}

fn is_control(role: &str) -> bool {
    matches!(
        role,
        "AXButton" | "AXLink" | "AXTextField" | "AXTextArea" | "AXCheckBox" | "AXRadioButton" | "AXPopUpButton"
            | "AXMenuButton" | "AXMenuItem" | "AXMenuBarItem" | "AXComboBox" | "AXSlider" | "AXIncrementor"
            | "AXDisclosureTriangle" | "AXTab" | "AXSwitch" | "AXColorWell" | "AXDockItem" | "AXSearchField"
    )
}

pub struct Item {
    pub el: El,
    pub frame: CGRect,
    /// Text for the model, without its id or position.
    pub text: String,
    /// False for plain text, which is listed for reading only.
    pub control: bool,
}

pub struct Tree {
    pub items: Vec<Item>,
    pub truncated: bool,
}

fn intersect(a: CGRect, b: CGRect) -> Option<CGRect> {
    let x0 = a.origin.x.max(b.origin.x);
    let y0 = a.origin.y.max(b.origin.y);
    let x1 = (a.origin.x + a.size.width).min(b.origin.x + b.size.width);
    let y1 = (a.origin.y + a.size.height).min(b.origin.y + b.size.height);
    (x1 - x0 >= 2.0 && y1 - y0 >= 2.0).then(|| CGRect::new(&CGPoint::new(x0, y0), &CGSize::new(x1 - x0, y1 - y0)))
}

pub fn clip(s: &str, max: usize) -> String {
    // Icon fonts put their symbols in this private range; they mean nothing as text.
    let s: String = s.chars().filter(|c| !('\u{E000}'..='\u{F8FF}').contains(c)).collect();
    let flat = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        return flat;
    }
    flat.chars().take(max).collect::<String>() + "…"
}

/// Lists what is visible in a window, in reading order of the tree.
/// Bounded in time and size, because some web pages have tens of thousands of nodes.
pub fn read_window(window: &El, max_items: usize, budget: Duration) -> Tree {
    let started = Instant::now();
    let mut tree = Tree { items: vec![], truncated: false };
    let Some(bounds) = window.frame() else { return tree };
    // (element, visible area, depth, name of the enclosing control)
    let mut stack = vec![(window.clone(), bounds, 0usize, String::new())];
    while let Some((el, area, depth, owner)) = stack.pop() {
        if tree.items.len() >= max_items || started.elapsed() > budget {
            tree.truncated = true;
            break;
        }
        let Some(node) = el.describe() else { continue };
        let mut area = area;
        let mut visible = None;
        if let Some(frame) = node.frame {
            visible = intersect(frame, area);
            // Zero-size groups are common wrappers around visible things, so only real boxes prune.
            if visible.is_none() && frame.size.width >= 2.0 && frame.size.height >= 2.0 && node.role != "AXMenu" {
                continue;
            }
            if matches!(node.role.as_str(), "AXScrollArea" | "AXWebArea") {
                area = visible.unwrap_or(area);
            }
        }
        let mut owner = owner;
        let control = is_control(&node.role) || (matches!(node.role.as_str(), "AXRow" | "AXCell" | "AXImage") && !node.label.is_empty());
        if let Some(frame) = visible {
            if control {
                let kind = node.role.trim_start_matches("AX").to_lowercase();
                let mut text = kind;
                let label = clip(&node.label, 90);
                if !label.is_empty() {
                    text += &format!(" \"{label}\"");
                }
                if node.secure {
                    text += " (password)";
                } else if !node.value.is_empty() && node.value != node.label {
                    text += &format!(" ={:?}", clip(&node.value, 200));
                }
                for (on, word) in [(node.focused, "focused"), (node.selected, "selected"), (!node.enabled, "disabled")] {
                    if on {
                        text += &format!(" ({word})");
                    }
                }
                owner = label;
                tree.items.push(Item { el: el.clone(), frame, text, control: true });
            } else if matches!(node.role.as_str(), "AXStaticText" | "AXHeading") {
                let words = clip(if node.value.is_empty() { &node.label } else { &node.value }, 240);
                // Skip text that only repeats the name of the button it sits in.
                if !words.is_empty() && !owner.contains(&words) {
                    tree.items.push(Item { el: el.clone(), frame, text: words, control: false });
                }
            }
        }
        if depth < 60 {
            // Long tables report every row; ask only for the ones on screen.
            let visible_rows = if matches!(node.role.as_str(), "AXTable" | "AXOutline" | "AXList") { el.els("AXVisibleRows") } else { vec![] };
            let children = if visible_rows.is_empty() { node.children } else { visible_rows };
            stack.extend(children.into_iter().rev().map(|c| (c, area, depth + 1, owner.clone())));
        }
    }
    tree
}

/// Finds a menu item by path, such as ["File", "Export as PDF…"].
pub fn find_menu(app: &El, path: &[String]) -> Result<El, String> {
    let norm = |s: &str| s.replace("...", "…").trim().trim_end_matches('…').to_lowercase();
    let mut cur = app.el("AXMenuBar").ok_or("This app has no menu bar.")?;
    for step in path {
        let mut children = cur.els("AXChildren");
        if children.len() == 1 && children[0].role() == "AXMenu" {
            children = children[0].els("AXChildren");
        }
        let titles: Vec<String> = children.iter().map(|c| c.text("AXTitle").unwrap_or_default()).collect();
        match titles.iter().position(|t| norm(t) == norm(step)) {
            Some(i) => cur = children.swap_remove(i),
            None => {
                let have: Vec<_> = titles.iter().filter(|t| !t.is_empty()).cloned().collect();
                return Err(format!("No menu item {step:?}. Available: {}", have.join(", ")));
            }
        }
    }
    if cur.text("AXEnabled").as_deref() == Some("false") {
        return Err(format!("Menu item {:?} is disabled right now.", path.join(" > ")));
    }
    Ok(cur)
}
