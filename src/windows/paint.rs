//! Draws smooth shapes into the see-through windows of the overlay.

use crate::geom::{Point, Rect, Size};
use windows::Win32::Foundation::{COLORREF, HWND, POINT, RECT, SIZE};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::{UpdateLayeredWindow, ULW_ALPHA};

pub const AMBER: [f64; 3] = [255.0, 184.0, 77.0];
pub const INK: [f64; 3] = [13.0, 36.0, 48.0];

pub fn rgb(c: [f64; 3]) -> COLORREF {
    COLORREF(c[0] as u32 | (c[1] as u32) << 8 | (c[2] as u32) << 16)
}

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

pub fn font(pixels: f64, weight: i32) -> HFONT {
    styled_font(pixels, weight, false, false)
}

pub fn styled_font(pixels: f64, weight: i32, italic: bool, code: bool) -> HFONT {
    let name = if code { windows::core::w!("Consolas") } else { windows::core::w!("Segoe UI") };
    unsafe { CreateFontW(-pixels.round() as i32, 0, 0, 0, weight, italic as u32, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, 0, name) }
}

/// Measures many short texts on one line, each with the spaces around it.
pub struct Ruler(HDC);

impl Ruler {
    pub fn new() -> Ruler {
        Ruler(unsafe { CreateCompatibleDC(None) })
    }

    pub fn size(&self, font: HFONT, text: &str) -> (i32, i32) {
        let mut size = SIZE::default();
        unsafe {
            let old = SelectObject(self.0, font.into());
            let _ = GetTextExtentPoint32W(self.0, &wide(text), &mut size);
            SelectObject(self.0, old);
        }
        (size.cx, size.cy)
    }
}

impl Drop for Ruler {
    fn drop(&mut self) {
        let _ = unsafe { DeleteDC(self.0) };
    }
}

/// Size of a text, wrapped to `width`.
pub fn measure(font: HFONT, text: &str, width: i32) -> (i32, i32) {
    let mut r = RECT { right: width, ..Default::default() };
    unsafe {
        let dc = GetDC(None);
        let old = SelectObject(dc, font.into());
        DrawTextW(dc, &mut wide(text), &mut r, DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX | DT_EDITCONTROL);
        SelectObject(dc, old);
        ReleaseDC(None, dc);
    }
    (r.right, r.bottom)
}

/// A picture with transparency, in the form layered windows take.
pub struct Canvas {
    dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
    pub w: i32,
    pub h: i32,
    /// Rows that shapes may touch.
    rows: (i32, i32),
}

impl Canvas {
    pub fn new(w: i32, h: i32) -> Option<Canvas> {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, ..Default::default() },
            ..Default::default()
        };
        unsafe {
            let dc = CreateCompatibleDC(None);
            let mut bits = std::ptr::null_mut();
            let bitmap = match CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) {
                Ok(b) if w > 0 && h > 0 && !bits.is_null() => b,
                _ => {
                    let _ = DeleteDC(dc);
                    return None;
                }
            };
            let old = SelectObject(dc, bitmap.into());
            Some(Canvas { dc, bitmap, old, bits: bits as *mut u8, w, h, rows: (0, h) })
        }
    }

    fn pixels(&mut self) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(self.bits, self.w as usize * self.h as usize * 4) }
    }

    fn blend(&mut self, x: i32, y: i32, color: [f64; 3], alpha: f64) {
        let i = (y as usize * self.w as usize + x as usize) * 4;
        let p = &mut self.pixels()[i..i + 4];
        for (k, c) in [color[2], color[1], color[0], 255.0].into_iter().enumerate() {
            p[k] = (c * alpha + p[k] as f64 * (1.0 - alpha)).round() as u8;
        }
    }

    /// A rounded box, filled or as an outline `stroke` wide centred on its edge.
    pub fn round_box(&mut self, r: Rect, radius: f64, stroke: Option<f64>, color: [f64; 3], alpha: f64) {
        let (cx, cy) = (r.origin.x + r.size.width / 2.0, r.origin.y + r.size.height / 2.0);
        let (hw, hh) = (r.size.width / 2.0, r.size.height / 2.0);
        let pad = stroke.unwrap_or(0.0) / 2.0 + 1.0;
        let (x0, x1) = (((cx - hw - pad).floor() as i32).max(0), ((cx + hw + pad).ceil() as i32).min(self.w));
        let (y0, y1) = (((cy - hh - pad).floor() as i32).max(self.rows.0), ((cy + hh + pad).ceil() as i32).min(self.rows.1));
        // The middle of an outline is empty; skipping it matters when it is as large as the display.
        let edge = radius + pad + 1.0;
        for y in y0..y1 {
            let py = y as f64 + 0.5 - cy;
            let mut x = x0;
            while x < x1 {
                let px = x as f64 + 0.5 - cx;
                if stroke.is_some() && py.abs() < hh - edge && px.abs() < hw - edge {
                    x = ((cx + hw - edge).floor() as i32).max(x + 1);
                    continue;
                }
                let (qx, qy) = (px.abs() - hw + radius, py.abs() - hh + radius);
                let mut d = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - radius;
                if let Some(s) = stroke {
                    d = d.abs() - s / 2.0;
                }
                let cover = (0.5 - d).clamp(0.0, 1.0);
                if cover > 0.0 {
                    self.blend(x, y, color, cover * alpha);
                }
                x += 1;
            }
        }
    }

    /// White text. Must lie on something opaque, because GDI knows nothing about transparency.
    pub fn text(&mut self, text: &str, font: HFONT, x: i32, y: i32, w: i32, h: i32) {
        unsafe {
            let old = SelectObject(self.dc, font.into());
            SetBkMode(self.dc, TRANSPARENT);
            SetTextColor(self.dc, COLORREF(0xFFFFFF));
            let mut r = RECT { left: x, top: y, right: x + w, bottom: y + h };
            DrawTextW(self.dc, &mut wide(text), &mut r, DT_NOPREFIX | DT_SINGLELINE | DT_END_ELLIPSIS);
            let _ = GdiFlush();
            SelectObject(self.dc, old);
        }
        let width = self.w;
        for py in y.max(0)..(y + h).min(self.h) {
            for px in x.max(0)..(x + w).min(width) {
                self.pixels()[(py as usize * width as usize + px as usize) * 4 + 3] = 255;
            }
        }
    }

    /// Limits everything drawn from now on to this box, or lifts the limit.
    pub fn clip(&mut self, to: Option<RECT>) {
        self.rows = to.map_or((0, self.h), |r| (r.top.clamp(0, self.h), r.bottom.clamp(0, self.h)));
        unsafe {
            SelectClipRgn(self.dc, None);
            if let Some(r) = to {
                IntersectClipRect(self.dc, r.left, r.top, r.right, r.bottom);
            }
        }
    }

    /// Text on an opaque part. Call `seal` afterwards, because GDI spoils the transparency it touches.
    pub fn write(&mut self, text: &str, font: HFONT, color: [f64; 3], mut r: RECT, how: DRAW_TEXT_FORMAT) {
        unsafe {
            let old = SelectObject(self.dc, font.into());
            SetBkMode(self.dc, TRANSPARENT);
            SetTextColor(self.dc, rgb(color));
            DrawTextW(self.dc, &mut wide(text), &mut r, how | DT_NOPREFIX);
            let _ = GdiFlush();
            SelectObject(self.dc, old);
        }
    }

    /// Makes a rounded box fully opaque again, leaving its smooth corners alone.
    pub fn seal(&mut self, r: Rect, radius: f64) {
        let (x0, x1) = (r.origin.x.ceil() as i32, (r.origin.x + r.size.width).floor() as i32);
        let (y0, y1) = (r.origin.y.ceil() as i32, (r.origin.y + r.size.height).floor() as i32);
        let corner = radius.ceil() as i32;
        let w = self.w;
        for y in y0.max(0)..y1.min(self.h) {
            let inset = if y < y0 + corner || y >= y1 - corner { corner } else { 0 };
            for x in (x0 + inset).max(0)..(x1 - inset).min(w) {
                self.pixels()[(y as usize * w as usize + x as usize) * 4 + 3] = 255;
            }
        }
    }

    /// A soft shadow around a rounded box that is drawn over it afterwards.
    pub fn shadow(&mut self, r: Rect, radius: f64, reach: f64, alpha: f64) {
        let (cx, cy) = (r.origin.x + r.size.width / 2.0, r.origin.y + r.size.height / 2.0);
        for y in 0..self.h {
            for x in 0..self.w {
                let (qx, qy) = ((x as f64 + 0.5 - cx).abs() - r.size.width / 2.0 + radius, (y as f64 + 0.5 - cy).abs() - r.size.height / 2.0 + radius);
                if qx < 0.0 && qy < 0.0 {
                    continue;
                }
                let d = qx.max(0.0).hypot(qy.max(0.0)) - radius;
                if d > -2.0 && d < reach {
                    let fade = 1.0 - d.max(0.0) / reach;
                    self.blend(x, y, [0.0; 3], alpha * fade * fade);
                }
            }
        }
    }

    /// A line with round ends.
    pub fn line(&mut self, a: Point, b: Point, width: f64, color: [f64; 3]) {
        let pad = width / 2.0 + 1.0;
        let (dx, dy) = (b.x - a.x, b.y - a.y);
        let long = (dx * dx + dy * dy).max(1e-6);
        for y in ((a.y.min(b.y) - pad).floor() as i32).max(self.rows.0)..((a.y.max(b.y) + pad).ceil() as i32).min(self.rows.1) {
            for x in ((a.x.min(b.x) - pad).floor() as i32).max(0)..((a.x.max(b.x) + pad).ceil() as i32).min(self.w) {
                let (px, py) = (x as f64 + 0.5 - a.x, y as f64 + 0.5 - a.y);
                let t = ((px * dx + py * dy) / long).clamp(0.0, 1.0);
                let cover = (0.5 + width / 2.0 - (px - t * dx).hypot(py - t * dy)).clamp(0.0, 1.0);
                if cover > 0.0 {
                    self.blend(x, y, color, cover);
                }
            }
        }
    }

    /// Makes this the content of a layered window, and puts the window there.
    pub fn show_in(&self, hwnd: HWND, x: i32, y: i32, alpha: f64) {
        let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, SourceConstantAlpha: (alpha.clamp(0.0, 1.0) * 255.0).round() as u8, AlphaFormat: AC_SRC_ALPHA as u8, ..Default::default() };
        let (at, size, from) = (POINT { x, y }, SIZE { cx: self.w, cy: self.h }, POINT::default());
        let _ = unsafe { UpdateLayeredWindow(hwnd, None, Some(&at), Some(&size), Some(self.dc), Some(&from), COLORREF(0), Some(&blend), ULW_ALPHA) };
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

pub fn rect(x: f64, y: f64, w: f64, h: f64) -> Rect {
    Rect::new(&Point::new(x, y), &Size::new(w, h))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sealed_text_is_opaque_and_corners_stay_smooth() {
        let mut c = Canvas::new(120, 60).unwrap();
        let body = rect(10.0, 10.0, 100.0, 40.0);
        c.round_box(body, 10.0, None, INK, 1.0);
        c.clip(Some(RECT { left: 10, top: 10, right: 110, bottom: 50 }));
        let f = font(14.0, 400);
        c.write("Hello there", f, [255.0; 3], RECT { left: 20, top: 20, right: 100, bottom: 45 }, DT_SINGLELINE);
        c.clip(None);
        c.seal(body, 10.0);
        let _ = unsafe { DeleteObject(f.into()) };
        let mut alpha = |x: usize, y: usize| c.pixels()[(y * 120 + x) * 4 + 3];
        assert!((20..100).all(|x| (20..45).all(|y| alpha(x, y) == 255)));
        assert_eq!(alpha(10, 10), 0);
        assert_eq!(alpha(5, 30), 0);
    }

    #[test]
    fn outlines_are_hollow() {
        let mut c = Canvas::new(200, 100).unwrap();
        c.round_box(rect(10.0, 10.0, 180.0, 80.0), 8.0, Some(4.0), AMBER, 1.0);
        let mut alpha = |x: usize, y: usize| c.pixels()[(y * 200 + x) * 4 + 3];
        assert_eq!(alpha(10, 50), 255);
        assert_eq!(alpha(189, 50), 255);
        assert_eq!(alpha(100, 10), 255);
        assert_eq!(alpha(100, 50), 0);
        assert_eq!(alpha(2, 2), 0);
    }
}
