//! Screenshots of one display. DeskCaptain's own windows ask Windows to leave them out (see `ui.rs`).

use crate::geom::{Point, Rect, Size};
use anyhow::{bail, Result};
use windows::Win32::Foundation::POINT;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// Longest side of a full screenshot, in pixels: readable text without slow uploads.
const MAX_SIDE: f64 = 1440.0;

#[derive(Clone)]
pub struct Shot {
    pub jpeg: Vec<u8>,
    pub width: usize,
    pub height: usize,
    /// The part of the desktop shown, in screen pixels.
    pub area: Rect,
}

impl Shot {
    pub fn to_screen(&self, x: f64, y: f64) -> Point {
        Point::new(
            self.area.origin.x + x * self.area.size.width / self.width as f64,
            self.area.origin.y + y * self.area.size.height / self.height as f64,
        )
    }

    pub fn to_image(&self, p: Point) -> (i64, i64) {
        (
            ((p.x - self.area.origin.x) * self.width as f64 / self.area.size.width).round() as i64,
            ((p.y - self.area.origin.y) * self.height as f64 / self.area.size.height).round() as i64,
        )
    }

    pub fn contains(&self, x: f64, y: f64) -> bool {
        x >= 0.0 && y >= 0.0 && x < self.width as f64 && y < self.height as f64
    }
}

/// The display that holds this point, or the nearest one.
pub fn display(near: Point) -> Rect {
    unsafe {
        let monitor = MonitorFromPoint(POINT { x: near.x.round() as i32, y: near.y.round() as i32 }, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(monitor, &mut info);
        let r = info.rcMonitor;
        Rect::new(&Point::new(r.left as f64, r.top as f64), &Size::new((r.right - r.left) as f64, (r.bottom - r.top) as f64))
    }
}

/// Scale and size in pixels of a picture of this area.
fn fit(area: Rect, max_scale: f64) -> (f64, i32, i32) {
    let scale = (MAX_SIDE / area.size.width.max(area.size.height)).min(max_scale);
    (scale, (area.size.width * scale).round() as i32, (area.size.height * scale).round() as i32)
}

/// What a full screenshot of the display that contains `near` would cover, without taking one.
pub fn measure(near: Point) -> Result<Shot> {
    let area = display(near);
    let (_, width, height) = fit(area, 1.0);
    if width < 1 || height < 1 {
        bail!("No display found.");
    }
    Ok(Shot { jpeg: vec![], width: width as usize, height: height as usize, area })
}

/// Captures the display that contains `near`, or only `region` of it (screen pixels).
pub fn capture(near: Point, region: Option<Rect>) -> Result<Shot> {
    let area = region.unwrap_or_else(|| display(near));
    let max_scale = if region.is_some() { 2.0 } else { 1.0 };
    let (scale, width, height) = fit(area, max_scale);
    if width < 1 || height < 1 {
        bail!("That area is too small to capture.");
    }
    let rgb = unsafe { grab(area, scale, width, height)? };
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 72).encode(&rgb, width as u32, height as u32, image::ExtendedColorType::Rgb8)?;
    Ok(Shot { jpeg, width: width as usize, height: height as usize, area })
}

unsafe fn grab(area: Rect, scale: f64, width: i32, height: i32) -> Result<Vec<u8>> {
    let screen = GetDC(None);
    let memory = CreateCompatibleDC(Some(screen));
    let bitmap = CreateCompatibleBitmap(screen, width, height);
    let old = SelectObject(memory, bitmap.into());
    SetStretchBltMode(memory, HALFTONE);
    let (x, y) = (area.origin.x.round() as i32, area.origin.y.round() as i32);
    let copied = StretchBlt(memory, 0, 0, width, height, Some(screen), x, y, area.size.width.round() as i32, area.size.height.round() as i32, SRCCOPY).as_bool();
    draw_pointer(memory, area, scale);
    SelectObject(memory, old);
    let mut info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bgra = vec![0u8; width as usize * height as usize * 4];
    let lines = GetDIBits(memory, bitmap, 0, height as u32, Some(bgra.as_mut_ptr() as *mut _), &mut info, DIB_RGB_COLORS);
    let _ = DeleteObject(bitmap.into());
    let _ = DeleteDC(memory);
    ReleaseDC(None, screen);
    if (!copied && !super::developing()) || lines != height {
        bail!("Windows did not allow a screenshot. Is the PC locked, or a permission prompt open?");
    }
    Ok(bgra.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0]]).collect())
}

unsafe fn draw_pointer(dc: HDC, area: Rect, scale: f64) {
    let mut c = CURSORINFO { cbSize: size_of::<CURSORINFO>() as u32, ..Default::default() };
    if GetCursorInfo(&mut c).is_err() || c.flags != CURSOR_SHOWING {
        return;
    }
    let mut info = ICONINFO::default();
    if GetIconInfo(c.hCursor.into(), &mut info).is_err() {
        return;
    }
    let _ = DeleteObject(info.hbmMask.into());
    let _ = DeleteObject(info.hbmColor.into());
    let side = (GetSystemMetrics(SM_CXCURSOR) as f64 * scale).round().max(8.0);
    let hot = side / GetSystemMetrics(SM_CXCURSOR).max(1) as f64;
    let x = (c.ptScreenPos.x as f64 - area.origin.x) * scale - info.xHotspot as f64 * hot;
    let y = (c.ptScreenPos.y as f64 - area.origin.y) * scale - info.yHotspot as f64 * hot;
    let _ = DrawIconEx(dc, x.round() as i32, y.round() as i32, c.hCursor.into(), side as i32, side as i32, 0, None, DI_NORMAL);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positions_survive_the_round_trip() {
        // A display to the left of the main one has negative positions.
        let area = Rect::new(&Point::new(-2560.0, 0.0), &Size::new(2560.0, 1440.0));
        let shot = Shot { jpeg: vec![], width: 1440, height: 810, area };
        assert_eq!(shot.to_image(shot.to_screen(100.0, 200.0)), (100, 200));
        assert_eq!(shot.to_screen(0.0, 0.0), area.origin);
        assert!(shot.contains(0.0, 0.0) && !shot.contains(1440.0, 0.0));
    }

    #[test]
    fn captures_the_right_size() {
        let shot = capture(Point::new(0.0, 0.0), None).unwrap();
        assert!(shot.width.max(shot.height) <= 1440 && shot.jpeg.starts_with(&[0xFF, 0xD8]));
    }
}
