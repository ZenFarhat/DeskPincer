pub mod apps;
pub mod ax;
pub mod capture;
pub mod hooks;
pub mod input;
pub mod mic;
mod motion;
mod paint;
pub mod process;
pub mod ui;
pub mod update;

/// Must run before anything asks for a position on the screen.
pub fn prepare() {
    use windows::Win32::System::Com::CoIncrementMTAUsage;
    use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
    unsafe {
        // Real pixels everywhere, also on displays with different scaling.
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        // Lets every thread use UI Automation without setting up COM itself.
        let _ = CoIncrementMTAUsage();
    }
}

/// Set DESKPINCER_DEV in a debug build to take pictures of our own windows, and to run on a
/// desktop that is not on screen, where screenshots come out black.
fn developing() -> bool {
    cfg!(debug_assertions) && std::env::var_os("DESKPINCER_DEV").is_some()
}
