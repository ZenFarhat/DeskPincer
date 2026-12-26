//! Screenshots through ScreenCaptureKit, always leaving out DeskPincer's own windows.

use anyhow::{anyhow, bail, Result};
use block2::RcBlock;
use core_graphics::display::CGDisplay;
use core_graphics::geometry::{CGPoint, CGRect, CGSize};
use objc2::rc::Retained;
use objc2::AnyThread;
use objc2_core_graphics::{CGDataProvider, CGImage};
use objc2_foundation::{NSArray, NSError};
use objc2_screen_capture_kit::*;
use std::sync::mpsc;
use std::time::Duration;

#[derive(Clone)]
pub struct Shot {
    pub jpeg: Vec<u8>,
    pub width: usize,
    pub height: usize,
    /// The part of the desktop shown, in global points.
    pub area: CGRect,
}

impl Shot {
    pub fn to_screen(&self, x: f64, y: f64) -> CGPoint {
        CGPoint::new(
            self.area.origin.x + x * self.area.size.width / self.width as f64,
            self.area.origin.y + y * self.area.size.height / self.height as f64,
        )
    }

    pub fn to_image(&self, p: CGPoint) -> (i64, i64) {
        (
            ((p.x - self.area.origin.x) * self.width as f64 / self.area.size.width).round() as i64,
            ((p.y - self.area.origin.y) * self.height as f64 / self.area.size.height).round() as i64,
        )
    }

    pub fn contains(&self, x: f64, y: f64) -> bool {
        x >= 0.0 && y >= 0.0 && x < self.width as f64 && y < self.height as f64
    }
}

struct Carry<T>(T);
// ScreenCaptureKit hands results over on its own queue; ownership moves once, to the waiting thread.
unsafe impl<T> Send for Carry<T> {}

pub fn allowed() -> bool {
    core_graphics::access::ScreenCaptureAccess.preflight()
}

pub fn request_access() {
    core_graphics::access::ScreenCaptureAccess.request();
}

/// Tries to use the permission, which makes macOS notice the app. `request_access` alone can return at
/// once without asking or listing anything. Waits a moment for the answer, which is no if it is not on yet.
pub fn knock() {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(content().is_ok());
    });
    let _ = rx.recv_timeout(Duration::from_millis(1500));
}

fn content() -> Result<Retained<SCShareableContent>> {
    let (tx, rx) = mpsc::channel();
    let done = RcBlock::new(move |content: *mut SCShareableContent, error: *mut NSError| {
        let result = unsafe { Retained::retain(content) }.ok_or_else(|| describe(error));
        let _ = tx.send(Carry(result));
    });
    unsafe { SCShareableContent::getShareableContentExcludingDesktopWindows_onScreenWindowsOnly_completionHandler(false, true, &done) };
    let Carry(result) = rx.recv_timeout(Duration::from_secs(5)).map_err(|_| anyhow!("macOS did not answer the screen capture request"))?;
    result.map_err(|e| anyhow!("Screen capture failed: {e}"))
}

fn describe(error: *mut NSError) -> String {
    unsafe { error.as_ref() }.map(|e| e.localizedDescription().to_string()).unwrap_or_else(|| "unknown error".into())
}

/// Size in pixels of a picture of this area whose longest side is at most `side`.
fn fit(area: CGRect, max_scale: f64, side: f64) -> (usize, usize) {
    let scale = (side / area.size.width.max(area.size.height)).min(max_scale);
    ((area.size.width * scale).round() as usize, (area.size.height * scale).round() as usize)
}

/// What a full screenshot of the display that contains `near` would cover, without taking one.
pub fn measure(near: CGPoint, side: f64) -> Result<Shot> {
    let displays = CGDisplay::active_displays().map_err(|e| anyhow!("Could not list the displays ({e})"))?;
    let areas: Vec<CGRect> = displays.into_iter().map(|id| CGDisplay::new(id).bounds()).collect();
    let area = *areas.iter().find(|a| a.contains(&near)).or(areas.first()).ok_or_else(|| anyhow!("No display found"))?;
    let (width, height) = fit(area, 1.0, side);
    Ok(Shot { jpeg: vec![], width, height, area })
}

/// Captures the display that contains `near`, or only `region` of it (global points).
pub fn capture(near: CGPoint, region: Option<CGRect>, side: f64) -> Result<Shot> {
    let content = content()?;
    unsafe {
        let displays = content.displays();
        let inside = |d: &SCDisplay| {
            let f = d.frame();
            near.x >= f.origin.x && near.y >= f.origin.y && near.x < f.origin.x + f.size.width && near.y < f.origin.y + f.size.height
        };
        let display = displays.iter().find(|d| inside(d)).or_else(|| displays.firstObject()).ok_or_else(|| anyhow!("No display found"))?;
        let frame = display.frame();

        let me = std::process::id() as i32;
        let own: Vec<_> = content.applications().iter().filter(|a| a.processID() == me).collect();
        let filter = SCContentFilter::initWithDisplay_excludingApplications_exceptingWindows(
            SCContentFilter::alloc(),
            &display,
            &NSArray::from_retained_slice(&own),
            &NSArray::new(),
        );

        let config = SCStreamConfiguration::new();
        let mut area = CGRect::new(&CGPoint::new(frame.origin.x, frame.origin.y), &CGSize::new(frame.size.width, frame.size.height));
        let mut max_scale = 1.0;
        if let Some(r) = region {
            // sourceRect is relative to the display.
            let mut source = frame;
            source.origin.x = r.origin.x - frame.origin.x;
            source.origin.y = r.origin.y - frame.origin.y;
            source.size.width = r.size.width;
            source.size.height = r.size.height;
            config.setSourceRect(source);
            area = r;
            max_scale = 2.0;
        }
        let (width, height) = fit(area, max_scale, side);
        config.setWidth(width);
        config.setHeight(height);
        config.setShowsCursor(true);

        let (tx, rx) = mpsc::channel();
        let done = RcBlock::new(move |image: *mut CGImage, error: *mut NSError| {
            let result = image.as_ref().ok_or_else(|| describe(error)).and_then(pixels);
            let _ = tx.send(result);
        });
        SCScreenshotManager::captureImageWithFilter_configuration_completionHandler(&filter, &config, Some(&done));
        let (width, height, rgb) = rx
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| anyhow!("The screenshot timed out"))?
            .map_err(|e| anyhow!("Screenshot failed: {e}"))?;

        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 72).encode(&rgb, width as u32, height as u32, image::ExtendedColorType::Rgb8)?;
        if jpeg.is_empty() {
            bail!("The screenshot was empty");
        }
        Ok(Shot { jpeg, width, height, area })
    }
}

/// ScreenCaptureKit images are 32-bit BGRA.
fn pixels(image: &CGImage) -> Result<(usize, usize, Vec<u8>), String> {
    let (width, height) = (CGImage::width(Some(image)), CGImage::height(Some(image)));
    let stride = CGImage::bytes_per_row(Some(image));
    if CGImage::bits_per_pixel(Some(image)) != 32 {
        return Err("unexpected pixel format".into());
    }
    let provider = CGImage::data_provider(Some(image)).ok_or("no pixel data")?;
    let data = CGDataProvider::data(Some(&provider)).ok_or("no pixel data")?;
    let bytes = data.to_vec();
    let mut rgb = Vec::with_capacity(width * height * 3);
    for row in bytes.chunks(stride).take(height) {
        for px in row[..width * 4].chunks_exact(4) {
            rgb.extend_from_slice(&[px[2], px[1], px[0]]);
        }
    }
    Ok((width, height, rgb))
}
