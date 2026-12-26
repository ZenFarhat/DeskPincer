//! Turns a window's accessibility tree into the short text list the model reads.
//!
//! Shared by both systems. Roles use the macOS names (`AXButton` and so on) everywhere;
//! the Windows side translates its own control types into them, so that this list and the
//! safety rules in `guard.rs` work from one vocabulary.

use crate::ax::El;
use crate::geom::{Point, Rect, Size};
use std::time::{Duration, Instant};

pub struct Node<E = El> {
    pub role: String,
    pub secure: bool,
    pub label: String,
    pub value: String,
    pub frame: Option<Rect>,
    pub enabled: bool,
    pub focused: bool,
    pub selected: bool,
    /// Scrolled or clipped out of view, with everything inside it.
    pub hidden: bool,
    /// Already fetched on macOS; deferred on Windows until this node is visible.
    pub children: Option<Vec<E>>,
}

fn is_control(role: &str) -> bool {
    matches!(
        role,
        "AXButton" | "AXLink" | "AXTextField" | "AXTextArea" | "AXCheckBox" | "AXRadioButton" | "AXPopUpButton"
            | "AXMenuButton" | "AXMenuItem" | "AXMenuBarItem" | "AXComboBox" | "AXSlider" | "AXIncrementor"
            | "AXDisclosureTriangle" | "AXTab" | "AXSwitch" | "AXColorWell" | "AXDockItem" | "AXSearchField"
    )
}

pub struct Item<E = El> {
    pub el: E,
    pub frame: Rect,
    /// Text for the model, without its id or position.
    pub text: String,
    /// The part of the text that stays when the value or state changes.
    pub key: String,
    /// The text says more than what kind of thing it is.
    pub named: bool,
    /// False for plain text, which is listed for reading only.
    pub control: bool,
}

pub struct Tree {
    pub items: Vec<Item>,
    pub truncated: bool,
}

fn intersect(a: Rect, b: Rect) -> Option<Rect> {
    let x0 = a.origin.x.max(b.origin.x);
    let y0 = a.origin.y.max(b.origin.y);
    let x1 = (a.origin.x + a.size.width).min(b.origin.x + b.size.width);
    let y1 = (a.origin.y + a.size.height).min(b.origin.y + b.size.height);
    (x1 - x0 >= 2.0 && y1 - y0 >= 2.0).then(|| Rect::new(&Point::new(x0, y0), &Size::new(x1 - x0, y1 - y0)))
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
    let mut items = vec![];
    let truncated = walk(window, max_items, budget, |item| { items.push(item); false });
    Tree { items, truncated }
}

/// Stops as soon as the requested visible text is found, without building a whole list.
pub fn contains_text(window: &El, wanted: &str, max_items: usize, budget: Duration) -> bool {
    contains(window, wanted, max_items, budget)
}

fn contains<E: Element>(window: &E, wanted: &str, max_items: usize, budget: Duration) -> bool {
    let mut found = false;
    walk(window, max_items, budget, |item| {
        found = item.text.to_lowercase().contains(wanted);
        found
    });
    found
}

// Keep traversal independent of OS calls so visibility, early exits and limits can be tested.
trait Element: Clone {
    fn frame(&self) -> Option<Rect>;
    fn describe(&self) -> Option<Node<Self>>;
    fn visible_rows(&self) -> Vec<Self>;
    fn children(&self, role: &str) -> Vec<Self>;
}

impl Element for El {
    fn frame(&self) -> Option<Rect> { self.frame() }
    fn describe(&self) -> Option<Node> { self.describe() }
    fn visible_rows(&self) -> Vec<Self> { self.visible_rows() }
    fn children(&self, role: &str) -> Vec<Self> { self.tree_children(role) }
}

/// Returns whether the size/time limit cut the list short. A visitor returning true stops it.
fn walk<E: Element>(window: &E, max_items: usize, budget: Duration, mut visit: impl FnMut(Item<E>) -> bool) -> bool {
    if max_items == 0 || budget.is_zero() {
        return true;
    }
    let started = Instant::now();
    let Some(bounds) = window.frame() else { return false };
    let mut count = 0;
    // (element, visible area, depth, name of the enclosing control)
    let mut stack = vec![(window.clone(), bounds, 0usize, String::new())];
    while let Some((el, area, depth, owner)) = stack.pop() {
        if count >= max_items || started.elapsed() >= budget {
            return true;
        }
        let Some(node) = el.describe() else { continue };
        if node.hidden {
            continue;
        }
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
                let key = text.clone();
                let mut named = !label.is_empty();
                if node.secure {
                    text += " (password)";
                } else if !node.value.is_empty() && node.value != node.label {
                    text += &format!(" ={:?}", clip(&node.value, 200));
                    named = true;
                }
                for (on, word) in [(node.focused, "focused"), (node.selected, "selected"), (!node.enabled, "disabled")] {
                    if on {
                        text += &format!(" ({word})");
                    }
                }
                owner = label;
                count += 1;
                if visit(Item { el: el.clone(), frame, text, key, named, control: true }) { return false; }
            } else if matches!(node.role.as_str(), "AXStaticText" | "AXHeading") {
                let words = clip(if node.value.is_empty() { &node.label } else { &node.value }, 240);
                // Skip text that only repeats the name of the button it sits in.
                if !words.is_empty() && !owner.contains(&words) {
                    count += 1;
                    if visit(Item { el: el.clone(), frame, key: words.clone(), text: words, named: true, control: false }) { return false; }
                }
            }
        }
        // Do not make another cross-process child query after exhausting the budget.
        if count >= max_items || started.elapsed() >= budget {
            return true;
        }
        if depth < 60 {
            // Long tables report every row; ask only for the ones on screen.
            let visible_rows = if matches!(node.role.as_str(), "AXTable" | "AXOutline" | "AXList") { el.visible_rows() } else { vec![] };
            let children = if visible_rows.is_empty() { node.children.unwrap_or_else(|| el.children(&node.role)) } else { visible_rows };
            stack.extend(children.into_iter().rev().map(|c| (c, area, depth + 1, owner.clone())));
        }
    }
    false
}

/// Names of this element and the control that contains it. A click on the word inside
/// a button hits the text, so the button's own name has to be looked up as well.
pub fn control_label(el: &El) -> String {
    let mut names = vec![];
    let mut cur = Some(el.clone());
    for _ in 0..5 {
        let Some(el) = cur else { break };
        let label = el.label();
        if !label.is_empty() && !names.contains(&label) {
            names.push(label);
        }
        if is_control(&el.role()) {
            break;
        }
        cur = el.parent();
    }
    names.join(" / ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;

    #[derive(Clone)]
    struct Fake(Rc<Data>);

    struct Data {
        role: &'static str,
        label: String,
        value: String,
        frame: Rect,
        hidden: bool,
        secure: bool,
        children: Vec<Fake>,
        reads: Cell<usize>,
        expansions: Cell<usize>,
    }

    impl Fake {
        fn new(role: &'static str, label: &str, children: Vec<Fake>) -> Self {
            Self(Rc::new(Data {
                role, label: label.into(), value: String::new(),
                frame: Rect::new(&Point::new(0.0, 0.0), &Size::new(100.0, 100.0)),
                hidden: false, secure: false, children,
                reads: Cell::new(0), expansions: Cell::new(0),
            }))
        }
    }

    impl Element for Fake {
        fn frame(&self) -> Option<Rect> { Some(self.0.frame) }
        fn describe(&self) -> Option<Node<Self>> {
            let d = &self.0;
            d.reads.set(d.reads.get() + 1);
            Some(Node {
                role: d.role.into(), label: d.label.clone(), value: d.value.clone(), frame: Some(d.frame),
                secure: d.secure, hidden: d.hidden, enabled: true, focused: false, selected: false, children: None,
            })
        }
        fn visible_rows(&self) -> Vec<Self> { vec![] }
        fn children(&self, _: &str) -> Vec<Self> {
            self.0.expansions.set(self.0.expansions.get() + 1);
            self.0.children.clone()
        }
    }

    const BUDGET: Duration = Duration::from_secs(1);

    #[test]
    fn finding_text_skips_the_remaining_tree_and_matching_nodes_children() {
        let match_node = Fake::new("AXButton", "Inbox", vec![Fake::new("AXStaticText", "nested", vec![])]);
        let later = Fake::new("AXButton", "Later", vec![]);
        let root = Fake::new("AXWindow", "", vec![match_node.clone(), later.clone()]);
        assert!(contains(&root, "inbox", 1500, BUDGET));
        assert_eq!(root.0.reads.get() + match_node.0.reads.get() + later.0.reads.get(), 2);
        assert_eq!(match_node.0.expansions.get(), 0);
        assert_eq!(later.0.reads.get(), 0);
        let mut labels = vec![];
        assert!(!walk(&root, 1500, BUDGET, |item| { labels.push(item.text); false }));
        assert_eq!(labels, ["button \"Inbox\"", "nested", "button \"Later\""]);
    }

    #[test]
    fn hidden_and_clipped_nodes_never_fetch_children_or_match() {
        for hidden in [true, false] {
            let mut node = Fake::new("AXGroup", "", vec![Fake::new("AXButton", "Inbox", vec![])]);
            let data = Rc::get_mut(&mut node.0).unwrap();
            data.hidden = hidden;
            if !hidden { data.frame.origin.x = 200.0; }
            let root = Fake::new("AXWindow", "", vec![node.clone()]);
            assert!(!contains(&root, "inbox", 1500, BUDGET));
            assert_eq!(node.0.expansions.get(), 0);
        }
    }

    #[test]
    fn passwords_and_repeated_labels_stay_out_of_the_text() {
        let mut password = Fake::new("AXTextField", "Login", vec![]);
        let data = Rc::get_mut(&mut password.0).unwrap();
        data.secure = true;
        data.value = "secret-value".into();
        let button = Fake::new("AXButton", "Inbox", vec![Fake::new("AXStaticText", "Inbox", vec![])]);
        let root = Fake::new("AXWindow", "", vec![password, button]);
        let mut labels = vec![];
        walk(&root, 10, BUDGET, |item| { labels.push(item.text); false });
        assert_eq!(labels, ["textfield \"Login\" (password)", "button \"Inbox\""]);
        assert!(!contains(&root, "secret-value", 10, BUDGET));
    }

    #[test]
    fn exhausted_budgets_do_not_query_more_elements() {
        let first = Fake::new("AXButton", "First", vec![]);
        let later = Fake::new("AXButton", "Later", vec![]);
        let root = Fake::new("AXWindow", "", vec![first.clone(), later.clone()]);
        assert!(walk(&root, 0, BUDGET, |_| panic!("no budget")));
        assert!(walk(&root, 10, Duration::ZERO, |_| panic!("no budget")));
        assert_eq!(root.0.reads.get(), 0);
        assert!(walk(&root, 1, BUDGET, |_| false));
        assert_eq!(first.0.expansions.get(), 0);
        assert_eq!(later.0.reads.get(), 0);
    }
}
