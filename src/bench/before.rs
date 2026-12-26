//! What DeskPincer 0.4.1 sent, kept to compare with. Do not improve it.

use crate::input;
use serde_json::{json, Value};

pub const PROMPT: &str = include_str!("before_prompt.txt");

pub fn tool_list() -> Value {
    let spot = json!({
        "element": {"type": "integer", "description": "Id from the latest element list. Prefer this over x and y."},
        "x": {"type": "number", "description": "Pixel in the latest full screenshot"},
        "y": {"type": "number"}
    });
    let mut action = json!({
        "do": {"type": "string", "enum": ["click", "hover", "fill", "type", "key", "scroll", "drag", "menu", "open_app", "open_url", "wait", "wait_for"]},
        "right": {"description": "click: true for a right-click. scroll: lines to the right."},
        "count": {"type": "integer", "description": "click: 2 for a double-click"},
        "hold": {"type": "array", "items": {"type": "string"}, "description": input::HOLD_HELP},
        "text": {"type": "string", "description": "fill, type: the text. wait_for: text that should appear in the window."},
        "keys": {"type": "string", "description": input::KEYS_HELP},
        "times": {"type": "integer", "description": "key: how often to press"},
        "down": {"type": "integer", "description": "scroll: lines down, negative for up. About 10 is half a page."},
        "to_element": {"type": "integer"}, "to_x": {"type": "number"}, "to_y": {"type": "number"},
        "path": {"type": "array", "items": {"type": "string"}, "description": "menu: such as [\"File\", \"Save\"]"},
        "name": {"type": "string", "description": "open_app: such as \"Calculator\""},
        "url": {"type": "string"},
        "ms": {"type": "integer"},
        "risk": {"type": "string", "description": "Set this when the step sends, posts, buys, deletes, or is otherwise hard to undo. Say what will happen in a few words. The user is asked first."}
    });
    action.as_object_mut().unwrap().extend(spot.as_object().unwrap().clone());
    let mut mark = json!({"label": {"type": "string"}});
    mark.as_object_mut().unwrap().extend(spot.as_object().unwrap().clone());
    json!([
        {
            "name": "look",
            "description": "See the front window: a list of its controls and text, plus a screenshot of that display. Use zoom to read small details.",
            "inputSchema": {"type": "object", "properties": {
                "screenshot": {"type": "boolean", "description": "Default true. False is faster when the text list is enough."},
                "zoom": {"type": "array", "items": {"type": "number"}, "minItems": 4, "maxItems": 4, "description": "[x, y, width, height] in the latest full screenshot"}
            }},
            "annotations": {"readOnlyHint": true}
        },
        {
            "name": "act",
            "description": "Do one or more things in order, then return what the screen shows. Send every step you are sure of in one call. \
                `fill` replaces a field's content; `type` types into whatever has focus. `menu` picks from the app's menu bar by name. \
                After an action that loads something, add wait_for with text you expect. Stops at the first step that fails.",
            "inputSchema": {"type": "object", "required": ["actions"], "properties": {
                "actions": {"type": "array", "minItems": 1, "items": {"type": "object", "required": ["do"], "properties": action}},
                "screenshot": {"type": "boolean", "description": "Default true. False returns only the text list, which is faster."}
            }}
        },
        {
            "name": "point",
            "description": "Circle things on the user's screen, with short labels, to show them where something is. Does not click.",
            "inputSchema": {"type": "object", "required": ["marks"], "properties": {
                "marks": {"type": "array", "maxItems": 8, "items": {"type": "object", "properties": mark}}
            }},
            "annotations": {"readOnlyHint": true}
        }
    ])
}
