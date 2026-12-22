//! Positions on the desktop, counted from the top left of the main display.
//! macOS uses its own types and points; on Windows these are physical pixels.

#[cfg(target_os = "macos")]
pub use core_graphics::geometry::{CGPoint as Point, CGRect as Rect, CGSize as Size};

#[cfg(windows)]
pub use plain::{Point, Rect, Size};

#[cfg(windows)]
mod plain {
    #[derive(Clone, Copy, Debug, Default, PartialEq)]
    pub struct Point {
        pub x: f64,
        pub y: f64,
    }

    #[derive(Clone, Copy, Debug, Default, PartialEq)]
    pub struct Size {
        pub width: f64,
        pub height: f64,
    }

    #[derive(Clone, Copy, Debug, Default, PartialEq)]
    pub struct Rect {
        pub origin: Point,
        pub size: Size,
    }

    impl Point {
        pub fn new(x: f64, y: f64) -> Self {
            Point { x, y }
        }
    }

    impl Size {
        pub fn new(width: f64, height: f64) -> Self {
            Size { width, height }
        }
    }

    impl Rect {
        pub fn new(origin: &Point, size: &Size) -> Self {
            Rect { origin: *origin, size: *size }
        }

        pub fn contains(&self, p: &Point) -> bool {
            p.x >= self.origin.x && p.y >= self.origin.y && p.x < self.origin.x + self.size.width && p.y < self.origin.y + self.size.height
        }
    }
}
