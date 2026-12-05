//! The recording pill on macOS: a small panel of its own at the bottom center of the recorded
//! area, which the capture leaves out of the video and the stills.
//!
//! Every function here runs on the main thread, which owns the panel; the pill is drawn as on
//! Linux and shown as the panel's layer contents.

use std::cell::{Cell, RefCell};
use std::time::Duration;

use dispatch2::{DispatchQueue, DispatchTime};
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_app_kit::{NSColor, NSPanel};
use objc2_core_foundation::{CFRetained, CFType, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGBitmapContextCreateImage, CGColorSpace, CGImage, CGImageAlphaInfo,
};
use objc2_quartz_core::CALayer;
use tiny_skia::Pixmap;

use super::displays;
use super::overlay::make_panel;
use crate::geometry::{Point, Rect};
use crate::pill::Pill;

/// How often the time is checked, so it turns over close to each whole second.
const TICK: Duration = Duration::from_millis(250);

/// The pill of the current take and its panel.
struct Shown {
    panel: Retained<NSPanel>,
    /// The layer showing the pill, which the panel's own AppKit layer holds.
    image: Retained<CALayer>,
    pill: Pill,
    /// Pixels per point on the recorded display; the pill is drawn in pixels.
    scale: f64,
    /// Tells this take's ticks from those of an earlier one still scheduled.
    take: u64,
}

thread_local! {
    static SHOWN: RefCell<Option<Shown>> = const { RefCell::new(None) };
    static TAKES: Cell<u64> = const { Cell::new(0) };
}

/// Builds the pill for a recording of `recorded`, in global points, on a display with `scale`
/// pixels per point, and puts its panel on screen still empty, so ScreenCaptureKit lists it;
/// returns the panel's window number, which the capture leaves out, or `None` when the area is
/// too small to hold the pill.
pub fn prepare(main: MainThreadMarker, recorded: Rect, scale: f64) -> Option<isize> {
    hide();
    let in_pixels = Rect {
        x: recorded.x * scale,
        y: recorded.y * scale,
        width: recorded.width * scale,
        height: recorded.height * scale,
    };
    let pill = Pill::new(in_pixels, scale)?;
    let panel = make_panel(main);
    panel.setBackgroundColor(Some(&NSColor::clearColor()));
    let view = panel.contentView()?;
    view.setWantsLayer(true);
    // AppKit owns the view's layer, so the pill goes on a layer of its own.
    let image = CALayer::new();
    view.layer()?.addSublayer(&image);
    let take = TAKES.get() + 1;
    TAKES.set(take);
    let shown = Shown {
        panel,
        image,
        pill,
        scale,
        take,
    };
    shown.place();
    shown.panel.orderFrontRegardless();
    let number = shown.panel.windowNumber();
    SHOWN.set(Some(shown));
    Some(number)
}

/// Draws the prepared pill, counting from now, once the capture leaves it out.
pub fn reveal() {
    let take = SHOWN.with_borrow_mut(|shown| {
        let shown = shown.as_mut()?;
        shown.pill.restart();
        shown.draw();
        Some(shown.take)
    });
    if let Some(take) = take {
        schedule_tick(take);
    }
}

/// Hides the pill without forgetting it, or shows it again; its clock keeps running, since
/// macOS keeps recording while hidden.
pub fn set_hidden(hidden: bool) {
    SHOWN.with_borrow(|shown| {
        if let Some(shown) = shown {
            if hidden {
                shown.panel.orderOut(None);
            } else {
                shown.panel.orderFrontRegardless();
            }
        }
    });
}

/// Removes the pill, once the recording stops or does not start.
pub fn hide() {
    if let Some(shown) = SHOWN.take() {
        shown.panel.orderOut(None);
    }
}

/// Turns the time over every tick while `take`'s pill shows.
fn schedule_tick(take: u64) {
    let Ok(when) = DispatchTime::try_from(TICK) else {
        return;
    };
    let scheduled = DispatchQueue::main().after(when, move || {
        let showing = SHOWN.with_borrow_mut(|shown| match shown {
            Some(shown) if shown.take == take => {
                if shown.pill.tick().is_some() {
                    shown.draw();
                }
                true
            }
            _ => false,
        });
        if showing {
            schedule_tick(take);
        }
    });
    if scheduled.is_err() {
        tracing::debug!("failed to schedule the recording pill's next tick");
    }
}

impl Shown {
    /// Fits the panel and its layer around the pill.
    fn place(&self) {
        let bounds = self.pill.bounds();
        let in_points = Rect {
            x: bounds.x / self.scale,
            y: bounds.y / self.scale,
            width: bounds.width / self.scale,
            height: bounds.height / self.scale,
        };
        self.panel
            .setFrame_display(displays::to_appkit(in_points), true);
        self.image.setFrame(CGRect::new(
            CGPoint::new(0.0, 0.0),
            CGSize::new(in_points.width, in_points.height),
        ));
    }

    /// Draws the pill into its layer.
    #[expect(
        unsafe_code,
        reason = "setting a layer's contents is a call objc2 marks unsafe"
    )]
    fn draw(&self) {
        self.place();
        let Some(image) = image(&self.pill, self.pill.bounds()) else {
            tracing::debug!("failed to draw the recording pill");
            return;
        };
        let contents: &CFType = &image;
        // SAFETY: a layer's contents may be a CGImage, which the layer retains.
        unsafe { self.image.setContents(Some(contents.as_ref())) };
    }
}

/// The pill drawn over `bounds`, in pixels, as an image.
#[expect(
    unsafe_code,
    reason = "a bitmap context over the pixmap's memory is created through FFI"
)]
fn image(pill: &Pill, bounds: Rect) -> Option<CFRetained<CGImage>> {
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "the pill is a few hundred pixels wide"
    )]
    let (width, height) = (bounds.width.ceil() as u32, bounds.height.ceil() as u32);
    let mut pixmap = Pixmap::new(width, height)?;
    pill.render(
        &mut pixmap,
        Point {
            x: bounds.x,
            y: bounds.y,
        },
    );
    let (width, height) = (usize::try_from(width).ok()?, usize::try_from(height).ok()?);
    let space = CGColorSpace::new_device_rgb()?;
    // SAFETY: the pixmap holds `height` rows of `width` premultiplied RGBA pixels and outlives
    // the context; the image copies them.
    let context = unsafe {
        CGBitmapContextCreate(
            pixmap.data_mut().as_mut_ptr().cast(),
            width,
            height,
            8,
            width * 4,
            Some(&space),
            CGImageAlphaInfo::PremultipliedLast.0,
        )
    }?;
    CGBitmapContextCreateImage(Some(&context))
}
