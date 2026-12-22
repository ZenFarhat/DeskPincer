//! Smooth movement: values that glide to where they should be, in step with the display.

use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::OnceLock;
use std::thread::Thread;
use std::time::{Duration, Instant};
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::UI::WindowsAndMessaging::{SystemParametersInfoW, SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS};

/// Closes most of the remaining distance every `pace` seconds, so a new target never makes it jerk.
#[derive(Clone, Copy)]
pub struct Glide {
    pub now: f64,
    pub to: f64,
    pace: f64,
    /// Close enough to count as there.
    near: f64,
}

impl Glide {
    pub fn new(at: f64, pace: f64, near: f64) -> Self {
        Glide { now: at, to: at, pace, near }
    }

    pub fn jump(&mut self, to: f64) {
        self.now = to;
        self.to = to;
    }

    /// Moves on by `dt` seconds. Returns whether anything changed.
    pub fn step(&mut self, dt: f64) -> bool {
        if self.now == self.to {
            return false;
        }
        self.now += (self.to - self.now) * (1.0 - (-dt / self.pace).exp());
        if (self.to - self.now).abs() < self.near {
            self.now = self.to;
        }
        true
    }
}

/// Whether the user left animations on in Windows' accessibility settings.
pub fn wanted() -> bool {
    let mut on = windows::core::BOOL(1);
    let _ = unsafe { SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, Some(&mut on as *mut _ as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)) };
    on.as_bool()
}

static RUNNING: AtomicBool = AtomicBool::new(false);
static WAITING: AtomicBool = AtomicBool::new(false);
static CLOCK: OnceLock<Thread> = OnceLock::new();

/// Starts the clock that calls `tick` once per display refresh while `run(true)` is in effect.
pub fn start(tick: impl Fn() + Send + 'static) {
    let clock = std::thread::spawn(move || loop {
        if !RUNNING.load(SeqCst) {
            std::thread::park();
            continue;
        }
        let begun = Instant::now();
        let _ = unsafe { DwmFlush() };
        // Without a compositor to wait for, this would spin.
        std::thread::sleep(Duration::from_millis(4).saturating_sub(begun.elapsed()));
        // Never let frames pile up behind a slow one.
        if !WAITING.swap(true, SeqCst) {
            tick();
        }
    });
    let _ = CLOCK.set(clock.thread().clone());
}

pub fn run(on: bool) {
    if RUNNING.swap(on, SeqCst) != on && on {
        if let Some(c) = CLOCK.get() {
            c.unpark();
        }
    }
}

/// The frame that `tick` asked for has been drawn.
pub fn drawn() {
    WAITING.store(false, SeqCst);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glides_arrive_without_overshooting() {
        let mut g = Glide::new(0.0, 0.05, 0.5);
        g.to = 100.0;
        let mut last = 0.0;
        for _ in 0..60 {
            g.step(1.0 / 60.0);
            assert!(g.now >= last && g.now <= 100.0);
            last = g.now;
        }
        assert_eq!(g.now, 100.0);
        assert!(!g.step(1.0 / 60.0));
    }
}
