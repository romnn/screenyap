//! The displays, in global coordinates: points with the origin at the top left of the main
//! display and y growing downwards, as events, Accessibility and ScreenCaptureKit use them.

use objc2_core_foundation::{CGPoint, CGRect};
use objc2_core_graphics::{
    CGDirectDisplayID, CGDisplayBounds, CGDisplayCopyDisplayMode, CGDisplayMode,
    CGGetActiveDisplayList, CGGetDisplaysWithPoint, CGMainDisplayID,
};
use objc2_foundation::NSRect;

use crate::geometry::{Point, Rect};

/// How many displays screenyap looks at, more than any desk has.
const MAX_DISPLAYS: usize = 32;

/// A display and where it lies.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Display {
    pub id: CGDirectDisplayID,
    pub bounds: Rect,
}

/// Every active display.
#[expect(
    unsafe_code,
    reason = "listing displays writes into a caller-provided buffer through raw pointers"
)]
pub fn all() -> Vec<Display> {
    let mut ids = [0; MAX_DISPLAYS];
    let mut count = 0;
    // SAFETY: `ids` holds `MAX_DISPLAYS` entries, and `count` is a valid place for the count.
    let listed = unsafe {
        CGGetActiveDisplayList(
            u32::try_from(MAX_DISPLAYS).unwrap_or(u32::MAX),
            ids.as_mut_ptr(),
            &raw mut count,
        )
    };
    if listed.0 != 0 {
        return Vec::new();
    }
    ids.iter()
        .take(usize::try_from(count).unwrap_or(0))
        .map(|&id| Display {
            id,
            bounds: rect(CGDisplayBounds(id)),
        })
        .collect()
}

/// The display under `point`, or the main display when none is.
#[expect(
    unsafe_code,
    reason = "finding a display writes into a caller-provided buffer through raw pointers"
)]
pub fn at(point: Point) -> Display {
    let mut id = 0;
    let mut count = 0;
    // SAFETY: `id` holds one display ID, and `count` is a valid place for the count.
    let found = unsafe {
        CGGetDisplaysWithPoint(
            CGPoint::new(point.x, point.y),
            1,
            &raw mut id,
            &raw mut count,
        )
    };
    if found.0 != 0 || count == 0 {
        id = CGMainDisplayID();
    }
    Display {
        id,
        bounds: rect(CGDisplayBounds(id)),
    }
}

/// `rect` in AppKit's coordinates, whose origin is the bottom left of the main display.
pub fn to_appkit(rect: Rect) -> NSRect {
    let main_height = CGDisplayBounds(CGMainDisplayID()).size.height;
    NSRect::new(
        objc2_foundation::NSPoint::new(rect.x, main_height - (rect.y + rect.height)),
        objc2_foundation::NSSize::new(rect.width, rect.height),
    )
}

fn rect(bounds: CGRect) -> Rect {
    Rect {
        x: bounds.origin.x,
        y: bounds.origin.y,
        width: bounds.size.width,
        height: bounds.size.height,
    }
}

/// How many pixels make one point on `display`: 2 on a Retina display at its default mode.
pub fn scale(display: CGDirectDisplayID) -> f64 {
    let mode = CGDisplayCopyDisplayMode(display);
    let (points, pixels) = (
        CGDisplayMode::width(mode.as_deref()),
        CGDisplayMode::pixel_width(mode.as_deref()),
    );
    if points == 0 {
        return 1.0;
    }
    #[expect(
        clippy::cast_precision_loss,
        reason = "display widths are a few thousand pixels, exact in f64"
    )]
    let scale = pixels as f64 / points as f64;
    scale
}
