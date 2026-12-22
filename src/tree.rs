//! Turns a window's accessibility tree into the short text list the model reads.
//!
//! Shared by both systems. Roles use the macOS names (`AXButton` and so on) everywhere;
//! the Windows side translates its own control types into them, so that this list and the
//! safety rules in `guard.rs` work from one vocabulary.

use crate::ax::El;
use crate::geom::{Point, Rect, Size};
use std::time::{Duration, Instant};

pub struct Node {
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
    pub children: Vec<El>,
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
    pub frame: Rect,
    /// Text for the model, without its id or position.
    pub text: String,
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
            let visible_rows = if matches!(node.role.as_str(), "AXTable" | "AXOutline" | "AXList") { el.visible_rows() } else { vec![] };
            let children = if visible_rows.is_empty() { node.children } else { visible_rows };
            stack.extend(children.into_iter().rev().map(|c| (c, area, depth + 1, owner.clone())));
        }
    }
    tree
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
