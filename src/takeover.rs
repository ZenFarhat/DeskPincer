//! Watches for the user's own mouse and keyboard. Touching either takes control back at once.

use crate::control::Control;
use crate::input::TAG;
use core_foundation::runloop::{kCFRunLoopCommonModes, kCFRunLoopDefaultMode, CFRunLoop};
use core_graphics::event::*;
use std::cell::RefCell;
use std::sync::atomic::Ordering::SeqCst;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Points the mouse must travel within a moment to count. A nudged desk does not.
const TRAVEL: f64 = 40.0;
const MOMENT: Duration = Duration::from_millis(400);

struct Hands {
    last: Option<(f64, f64, Instant)>,
    travelled: f64,
    escape: Option<Instant>,
}

/// Runs for the life of the app. `stop` gets the reason to show.
pub fn watch(ctl: Arc<Control>, stop: impl Fn(&str) + Send + 'static) {
    std::thread::spawn(move || loop {
        let hands = RefCell::new(Hands { last: None, travelled: 0.0, escape: None });
        let ctl = ctl.clone();
        let (tx, rx) = std::sync::mpsc::channel::<&'static str>();
        let tap = CGEventTap::new(
            CGEventTapLocation::Session,
            CGEventTapPlacement::HeadInsertEventTap,
            CGEventTapOptions::ListenOnly,
            vec![CGEventType::MouseMoved, CGEventType::LeftMouseDown, CGEventType::RightMouseDown, CGEventType::LeftMouseDragged, CGEventType::KeyDown],
            // The callback only ever runs on this thread's run loop.
            SendOnly(move |kind: CGEventType, event: &CGEvent| {
                if let Some(why) = judge(&ctl, &mut hands.borrow_mut(), kind, event) {
                    let _ = tx.send(why);
                }
            })
            .into_callback(),
        );
        // Without Accessibility access the tap cannot exist yet; try again until it does.
        let Ok(tap) = tap else {
            std::thread::sleep(Duration::from_secs(2));
            continue;
        };
        let source = tap.mach_port().create_runloop_source(0).expect("run loop source");
        CFRunLoop::get_current().add_source(&source, unsafe { kCFRunLoopCommonModes });
        tap.enable();
        loop {
            CFRunLoop::run_in_mode(unsafe { kCFRunLoopDefaultMode }, Duration::from_millis(500), true);
            while let Ok(why) = rx.try_recv() {
                stop(why);
            }
            // macOS switches a tap off if it was ever slow; turning it on again is harmless.
            tap.enable();
        }
    });
}

struct SendOnly<F>(F);
unsafe impl<F> Send for SendOnly<F> {}
impl<F: Fn(CGEventType, &CGEvent) + 'static> SendOnly<F> {
    fn call(&self, kind: CGEventType, event: &CGEvent) {
        (self.0)(kind, event)
    }
    fn into_callback(self) -> impl Fn(CGEventTapProxy, CGEventType, &CGEvent) -> CallbackResult + Send + 'static {
        move |_, kind, event| {
            self.call(kind, event);
            CallbackResult::Keep
        }
    }
}

fn judge(ctl: &Control, hands: &mut Hands, kind: CGEventType, event: &CGEvent) -> Option<&'static str> {
    if event.get_integer_value_field(EventField::EVENT_SOURCE_USER_DATA) == TAG {
        // The agent moved the pointer, so distances start over from there.
        hands.last = None;
        hands.travelled = 0.0;
        return None;
    }
    if !ctl.busy.load(SeqCst) {
        return None;
    }
    let now = Instant::now();
    if let CGEventType::KeyDown = kind {
        if event.get_integer_value_field(EventField::KEYBOARD_EVENT_KEYCODE) == 53 {
            if hands.escape.replace(now).is_some_and(|t| now - t < Duration::from_millis(600)) {
                hands.escape = None;
                return Some("Stopped.");
            }
            return None;
        }
    }
    // While a question is open the user is expected to use the mouse, and before the first action there is nothing to take over.
    if ctl.confirming.load(SeqCst) || !ctl.acted.load(SeqCst) {
        return None;
    }
    let p = event.location();
    match kind {
        CGEventType::KeyDown => (!ctl.panel_has_keyboard.load(SeqCst)).then_some("You took over."),
        CGEventType::MouseMoved | CGEventType::LeftMouseDragged => {
            match hands.last {
                Some((x, y, t)) if now - t < MOMENT => hands.travelled += (p.x - x).hypot(p.y - y),
                _ => hands.travelled = 0.0,
            }
            hands.last = Some((p.x, p.y, now));
            (hands.travelled > TRAVEL).then_some("You took over.")
        }
        _ => {
            let on_panel = ctl.panel_frame.lock().unwrap().is_some_and(|r| r.contains(&p));
            (!on_panel).then_some("You took over.")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
    use core_graphics::geometry::{CGPoint, CGRect, CGSize};

    // These events are only built and judged, never posted.
    fn source() -> CGEventSource {
        CGEventSource::new(CGEventSourceStateID::Private).unwrap()
    }
    fn mouse(kind: CGEventType, x: f64) -> CGEvent {
        CGEvent::new_mouse_event(source(), kind, CGPoint::new(x, 100.0), CGMouseButton::Left).unwrap()
    }
    fn key(code: u16) -> CGEvent {
        CGEvent::new_keyboard_event(source(), code, true).unwrap()
    }
    fn working() -> (Control, Hands) {
        let c = Control::new(|_| {});
        c.busy.store(true, SeqCst);
        c.acted.store(true, SeqCst);
        (c, Hands { last: None, travelled: 0.0, escape: None })
    }
    fn sweep(c: &Control, h: &mut Hands, tag: bool, step: f64) -> bool {
        (0..10).any(|i| {
            let e = mouse(CGEventType::MouseMoved, i as f64 * step);
            if tag {
                e.set_integer_value_field(EventField::EVENT_SOURCE_USER_DATA, TAG);
            }
            judge(c, h, CGEventType::MouseMoved, &e).is_some()
        })
    }

    #[test]
    fn moving_the_mouse_takes_over() {
        let (c, mut h) = working();
        assert!(!sweep(&c, &mut h, false, 1.0), "a nudge must not count");
        let (c, mut h) = working();
        assert!(sweep(&c, &mut h, false, 20.0));
    }

    #[test]
    fn the_agents_own_events_do_not() {
        let (c, mut h) = working();
        assert!(!sweep(&c, &mut h, true, 200.0));
    }

    #[test]
    fn keys_and_clicks() {
        let (c, mut h) = working();
        assert!(judge(&c, &mut h, CGEventType::KeyDown, &key(0)).is_some());
        c.panel_has_keyboard.store(true, SeqCst);
        assert!(judge(&c, &mut h, CGEventType::KeyDown, &key(0)).is_none(), "typing to the agent is not a takeover");
        assert!(judge(&c, &mut h, CGEventType::LeftMouseDown, &mouse(CGEventType::LeftMouseDown, 5.0)).is_some());
        *c.panel_frame.lock().unwrap() = Some(CGRect::new(&CGPoint::new(0.0, 0.0), &CGSize::new(200.0, 200.0)));
        assert!(judge(&c, &mut h, CGEventType::LeftMouseDown, &mouse(CGEventType::LeftMouseDown, 5.0)).is_none());
    }

    #[test]
    fn escape_twice_always_stops() {
        let (c, mut h) = working();
        c.acted.store(false, SeqCst);
        c.confirming.store(true, SeqCst);
        assert!(judge(&c, &mut h, CGEventType::KeyDown, &key(53)).is_none());
        assert_eq!(judge(&c, &mut h, CGEventType::KeyDown, &key(53)), Some("Stopped."));
    }

    #[test]
    fn nothing_counts_while_idle_or_asking() {
        let (c, mut h) = working();
        c.confirming.store(true, SeqCst);
        assert!(!sweep(&c, &mut h, false, 50.0));
        c.confirming.store(false, SeqCst);
        c.busy.store(false, SeqCst);
        assert!(!sweep(&c, &mut h, false, 50.0));
    }
}
