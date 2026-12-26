//! Reads and drives other apps through Windows UI Automation, in the same terms as the
//! macOS side: control types are translated to the `AX` role names used by `tree.rs` and `guard.rs`.

#![allow(non_upper_case_globals)] // Windows names its constants its own way.

use crate::geom::{Point, Rect, Size};
use crate::tree::Node;
use anyhow::{anyhow, Result};
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use windows::core::Interface;
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::System::Variant::{VARIANT, VT_BSTR};
use windows::Win32::UI::Accessibility::*;

#[derive(Clone)]
pub struct El(IUIAutomationElement);

// UI Automation objects are free-threaded, and every thread here shares one multithreaded apartment.
unsafe impl Send for El {}
unsafe impl Sync for El {}

struct Automation {
    root: IUIAutomation,
    /// What to fetch along with every element, so that a window is read in few round trips.
    fetch: IUIAutomationCacheRequest,
    all: IUIAutomationCondition,
}
unsafe impl Send for Automation {}
unsafe impl Sync for Automation {}

const FETCHED: [UIA_PROPERTY_ID; 18] = [
    UIA_ControlTypePropertyId,
    UIA_NamePropertyId,
    UIA_HelpTextPropertyId,
    UIA_BoundingRectanglePropertyId,
    UIA_IsEnabledPropertyId,
    UIA_HasKeyboardFocusPropertyId,
    UIA_IsPasswordPropertyId,
    UIA_IsOffscreenPropertyId,
    UIA_ProcessIdPropertyId,
    UIA_ClassNamePropertyId,
    UIA_AriaPropertiesPropertyId,
    UIA_IsKeyboardFocusablePropertyId,
    UIA_IsTextPatternAvailablePropertyId,
    UIA_IsValuePatternAvailablePropertyId,
    UIA_ValueValuePropertyId,
    UIA_ValueIsReadOnlyPropertyId,
    UIA_ToggleToggleStatePropertyId,
    UIA_SelectionItemIsSelectedPropertyId,
];

fn automation() -> Result<&'static Automation> {
    static SHARED: OnceLock<Option<Automation>> = OnceLock::new();
    SHARED
        .get_or_init(|| unsafe {
            let root: IUIAutomation = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER).ok()?;
            if let Ok(v2) = root.cast::<IUIAutomation2>() {
                // A hung app must not hang the agent.
                let _ = v2.SetConnectionTimeout(1000);
                let _ = v2.SetTransactionTimeout(1000);
            }
            let fetch = root.CreateCacheRequest().ok()?;
            for p in FETCHED {
                fetch.AddProperty(p).ok()?;
            }
            let all = root.CreateTrueCondition().ok()?;
            Some(Automation { root, fetch, all })
        })
        .as_ref()
        .ok_or_else(|| anyhow!("Windows UI Automation is not available"))
}

fn role_name(kind: UIA_CONTROLTYPE_ID, text_input: bool, multiline: bool) -> &'static str {
    match kind {
        UIA_ButtonControlTypeId | UIA_HeaderItemControlTypeId => "AXButton",
        UIA_SplitButtonControlTypeId => "AXMenuButton",
        UIA_CheckBoxControlTypeId => "AXCheckBox",
        UIA_RadioButtonControlTypeId => "AXRadioButton",
        UIA_ComboBoxControlTypeId => "AXComboBox",
        UIA_EditControlTypeId if multiline => "AXTextArea",
        UIA_EditControlTypeId => "AXTextField",
        // Editors and rich text boxes are documents too, and so are web pages.
        UIA_DocumentControlTypeId if text_input => "AXTextArea",
        UIA_DocumentControlTypeId => "AXWebArea",
        UIA_HyperlinkControlTypeId => "AXLink",
        UIA_ImageControlTypeId => "AXImage",
        UIA_ListItemControlTypeId | UIA_TreeItemControlTypeId | UIA_DataItemControlTypeId => "AXRow",
        UIA_ListControlTypeId => "AXList",
        UIA_TreeControlTypeId => "AXOutline",
        UIA_DataGridControlTypeId | UIA_TableControlTypeId => "AXTable",
        UIA_MenuControlTypeId => "AXMenu",
        UIA_MenuBarControlTypeId => "AXMenuBar",
        UIA_MenuItemControlTypeId => "AXMenuItem",
        UIA_SliderControlTypeId => "AXSlider",
        UIA_SpinnerControlTypeId => "AXIncrementor",
        UIA_TabControlTypeId => "AXTabGroup",
        UIA_TabItemControlTypeId => "AXTab",
        UIA_TextControlTypeId => "AXStaticText",
        UIA_WindowControlTypeId => "AXWindow",
        // Web pages build editable areas out of plain groups.
        _ if text_input => "AXTextArea",
        UIA_CustomControlTypeId => "AXUnknown",
        _ => "AXGroup",
    }
}

fn rect(r: RECT) -> Rect {
    Rect::new(&Point::new(r.left as f64, r.top as f64), &Size::new((r.right - r.left) as f64, (r.bottom - r.top) as f64))
}

impl El {
    pub fn window(hwnd: HWND) -> Option<El> {
        let a = automation().ok()?;
        unsafe { a.root.ElementFromHandleBuildCache(hwnd, &a.fetch) }.ok().map(El)
    }

    pub fn at_point(p: Point) -> Option<El> {
        let a = automation().ok()?;
        unsafe { a.root.ElementFromPointBuildCache(POINT { x: p.x.round() as i32, y: p.y.round() as i32 }, &a.fetch) }.ok().map(El)
    }

    pub fn focused() -> Option<El> {
        let a = automation().ok()?;
        unsafe { a.root.GetFocusedElementBuildCache(&a.fetch) }.ok().map(El)
    }

    /// The same element with its properties fetched again.
    fn fresh(&self) -> Option<El> {
        let a = automation().ok()?;
        unsafe { self.0.BuildUpdatedCache(&a.fetch) }.ok().map(El)
    }

    fn prop(&self, id: UIA_PROPERTY_ID) -> Option<VARIANT> {
        unsafe { self.0.GetCachedPropertyValue(id) }.ok()
    }

    fn flag(&self, id: UIA_PROPERTY_ID) -> bool {
        self.prop(id).and_then(|v| bool::try_from(&v).ok()).unwrap_or(false)
    }

    fn string(&self, id: UIA_PROPERTY_ID) -> String {
        let Some(v) = self.prop(id) else { return String::new() };
        // Safe because the type tag says that this member of the union is the one in use.
        let text = unsafe {
            let inner = &v.Anonymous.Anonymous;
            if inner.vt == VT_BSTR { inner.Anonymous.bstrVal.to_string() } else { String::new() }
        };
        if text.trim().is_empty() { String::new() } else { text }
    }

    fn kind(&self) -> UIA_CONTROLTYPE_ID {
        unsafe { self.0.CachedControlType() }.unwrap_or(UIA_CustomControlTypeId)
    }

    fn cached_role(&self) -> &'static str {
        let kind = self.kind();
        let aria = self.string(UIA_AriaPropertiesPropertyId);
        let writable = self.flag(UIA_IsValuePatternAvailablePropertyId) && !self.flag(UIA_ValueIsReadOnlyPropertyId);
        let typed_into = self.flag(UIA_IsKeyboardFocusablePropertyId) && self.flag(UIA_IsTextPatternAvailablePropertyId);
        let text_input = match kind {
            // Editors that offer no value are still editors, but a web page is not one.
            UIA_DocumentControlTypeId => typed_into && (writable || !self.flag(UIA_IsValuePatternAvailablePropertyId)),
            UIA_GroupControlTypeId | UIA_CustomControlTypeId => typed_into,
            _ => false,
        };
        role_name(kind, text_input, aria.contains("multiline=true"))
    }

    fn cached_label(&self) -> String {
        let name = self.string(UIA_NamePropertyId);
        if name.is_empty() { self.string(UIA_HelpTextPropertyId) } else { name }
    }

    pub fn pid(&self) -> Option<u32> {
        unsafe { self.0.CurrentProcessId() }.ok().filter(|p| *p > 0).map(|p| p as u32)
    }

    pub fn role(&self) -> String {
        self.fresh().map(|e| e.cached_role().to_string()).unwrap_or_default()
    }

    pub fn label(&self) -> String {
        self.fresh().map(|e| e.cached_label()).unwrap_or_default()
    }

    pub fn title(&self) -> Option<String> {
        unsafe { self.0.CurrentName() }.ok().map(|s| s.to_string()).filter(|s| !s.trim().is_empty())
    }

    pub fn is_secure(&self) -> bool {
        unsafe { self.0.CurrentIsPassword() }.is_ok_and(|b| b.as_bool())
    }

    pub fn frame(&self) -> Option<Rect> {
        unsafe { self.0.CurrentBoundingRectangle() }.ok().filter(|r| r.right > r.left && r.bottom > r.top).map(rect)
    }

    pub fn parent(&self) -> Option<El> {
        let a = automation().ok()?;
        unsafe { a.root.ControlViewWalker().ok()?.GetParentElementBuildCache(&self.0, &a.fetch) }.ok().map(El)
    }

    /// Rows out of view are marked hidden instead, see `describe`.
    pub fn visible_rows(&self) -> Vec<El> {
        vec![]
    }

    pub fn children(&self) -> Vec<El> {
        let Ok(a) = automation() else { return vec![] };
        unsafe {
            let Ok(found) = self.0.FindAllBuildCache(TreeScope_Children, &a.all, &a.fetch) else { return vec![] };
            (0..found.Length().unwrap_or(0)).filter_map(|i| found.GetElement(i).ok()).map(El).collect()
        }
    }

    /// Only fetch children after the tree reader has checked visibility and its budget.
    pub fn tree_children(&self, role: &str) -> Vec<El> {
        if matches!(role, "AXStaticText" | "AXImage") { vec![] } else { self.children() }
    }

    /// The innermost element here that holds the point, for windows that something else covers.
    pub fn descend(self, p: Point) -> El {
        let mut cur = self;
        for _ in 0..40 {
            let next = cur.children().into_iter().find(|c| {
                !c.flag(UIA_IsOffscreenPropertyId) && unsafe { c.0.CachedBoundingRectangle() }.is_ok_and(|r| rect(r).contains(&p))
            });
            match next {
                Some(c) => cur = c,
                None => break,
            }
        }
        cur
    }

    /// Selects a field's whole text, for apps where Control-A is not wired up.
    pub fn select_all(&self) {
        unsafe {
            if let Ok(text) = self.0.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId) {
                let _ = text.DocumentRange().and_then(|r| r.Select());
            }
        }
    }

    fn press(&self) -> Result<()> {
        unsafe {
            if let Ok(p) = self.0.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId) {
                // Items that open a dialog report a timeout because they never return in time.
                let _ = p.Invoke();
                return Ok(());
            }
            if let Ok(p) = self.0.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId) {
                return Ok(p.Toggle()?);
            }
            if let Ok(p) = self.0.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId) {
                return Ok(p.Select()?);
            }
        }
        Err(anyhow!("That menu item cannot be chosen by name. Click it instead."))
    }

    fn expand(&self) -> bool {
        unsafe { self.0.GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(UIA_ExpandCollapsePatternId).and_then(|p| p.Expand()) }.is_ok()
    }

    /// Everything the list needs, from properties that arrived with the element itself.
    pub fn describe(&self) -> Option<Node> {
        let role = self.cached_role();
        let secure = self.flag(UIA_IsPasswordPropertyId);
        let value = match self.kind() {
            UIA_CheckBoxControlTypeId | UIA_ButtonControlTypeId => match self.prop(UIA_ToggleToggleStatePropertyId).and_then(|v| i32::try_from(&v).ok()) {
                Some(1) => "on".into(),
                Some(0) if role == "AXCheckBox" => "off".into(),
                _ => String::new(),
            },
            _ if secure => String::new(),
            _ => self.string(UIA_ValueValuePropertyId),
        };
        let frame = unsafe { self.0.CachedBoundingRectangle() }.ok().map(rect);
        let sized = frame.is_some_and(|f| f.size.width >= 2.0 && f.size.height >= 2.0);
        Some(Node {
            role: role.into(),
            secure,
            label: self.cached_label(),
            value,
            frame,
            enabled: self.flag(UIA_IsEnabledPropertyId),
            focused: self.flag(UIA_HasKeyboardFocusPropertyId),
            selected: self.flag(UIA_SelectionItemIsSelectedPropertyId),
            hidden: sized && self.flag(UIA_IsOffscreenPropertyId),
            children: None,
        })
    }
}


fn same_name(have: &str, want: &str) -> bool {
    // Classic menus put the shortcut after a tab.
    let norm = |s: &str| s.split('\t').next().unwrap_or("").replace("...", "…").replace('&', "").trim().trim_end_matches('…').to_lowercase();
    norm(have) == norm(want)
}

fn menu_bar(window: &El) -> Option<El> {
    // The window's own system menu is a menu bar as well; the app's one has more than one entry.
    let end = Instant::now() + Duration::from_millis(900);
    let mut level = vec![window.clone()];
    for _ in 0..8 {
        let mut next = vec![];
        for el in level {
            if Instant::now() > end {
                return None;
            }
            for c in el.children() {
                if c.cached_role() == "AXMenuBar" && c.children().len() > 1 {
                    return Some(c);
                }
                if !matches!(c.cached_role(), "AXWebArea" | "AXTextArea" | "AXList" | "AXTable" | "AXOutline") {
                    next.push(c);
                }
            }
        }
        level = next;
    }
    None
}

fn names(items: &[El]) -> String {
    items.iter().map(|c| c.cached_label().split('\t').next().unwrap_or("").to_string()).filter(|t| !t.is_empty()).collect::<Vec<_>>().join(", ")
}

/// Checks the first step only: the rest does not exist until the menu is opened.
pub fn check_menu(window: &El, path: &[String]) -> Result<()> {
    let bar = menu_bar(window).ok_or_else(|| anyhow!("This app has no menu bar. Use the listed controls or a shortcut."))?;
    let items = bar.children();
    let first = path.first().ok_or_else(|| anyhow!("The menu path is empty."))?;
    if !items.iter().any(|c| same_name(&c.cached_label(), first)) {
        return Err(anyhow!("No menu {first:?}. Available: {}", names(&items)));
    }

    Ok(())
}

/// Opens each menu in turn and chooses the last item. `popups` lists the menus now open.
pub fn choose_menu(window: &El, path: &[String], popups: impl Fn() -> Vec<El>) -> Result<()> {
    let mut items = menu_bar(window).map(|b| b.children()).unwrap_or_default();
    for (n, step) in path.iter().enumerate() {
        let item = items.iter().find(|c| same_name(&c.cached_label(), step)).cloned();
        let item = item.ok_or_else(|| anyhow!("No menu item {step:?}. Available: {}", names(&items)))?;
        if !item.flag(UIA_IsEnabledPropertyId) {
            return Err(anyhow!("Menu item {:?} is disabled right now.", path[..=n].join(" > ")));
        }
        if n + 1 == path.len() {
            return item.press().or_else(|e| if item.expand() { Ok(()) } else { Err(e) });
        }
        if !item.expand() {
            item.press()?;
        }
        // The submenu shows up below the item, or as a window of its own.
        let end = Instant::now() + Duration::from_millis(1500);
        let wanted = &path[n + 1];
        loop {
            let mut found = vec![];
            let mut look = vec![item.clone()];
            look.extend(popups());
            for _ in 0..4 {
                let mut deeper = vec![];
                for c in look.iter().flat_map(|e| e.children()) {
                    if c.cached_role() == "AXMenuItem" { found.push(c) } else { deeper.push(c) }
                }
                look = deeper;
            }
            let there = found.iter().any(|c| same_name(&c.cached_label(), wanted));
            items = found;
            if there || Instant::now() > end {
                break;
            }
            std::thread::sleep(Duration::from_millis(40));
        }
    }
    Err(anyhow!("The menu path is empty."))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_names() {
        assert!(same_name("&Save As...\tCtrl+Shift+S", "save as"));
        assert!(!same_name("Delete", "Save"));
    }

    #[test]
    fn roles() {
        assert_eq!(role_name(UIA_ButtonControlTypeId, false, false), "AXButton");
        assert_eq!(role_name(UIA_EditControlTypeId, false, true), "AXTextArea");
        assert_eq!(role_name(UIA_EditControlTypeId, false, false), "AXTextField");
        assert_eq!(role_name(UIA_DocumentControlTypeId, true, false), "AXTextArea");
        assert_eq!(role_name(UIA_DocumentControlTypeId, false, false), "AXWebArea");
        assert_eq!(role_name(UIA_GroupControlTypeId, true, false), "AXTextArea");
    }
}
