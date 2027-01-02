//! The recording pill: a small panel of its own at the bottom center of the recorded area, which
//! the capture leaves out of the video.
//!
//! Every function here runs on the main thread, which owns the panel.

use std::cell::RefCell;
use std::time::Duration;

use dispatch2::{DispatchQueue, DispatchTime};
use objc2::rc::Retained;
use objc2::{MainThreadMarker, MainThreadOnly as _};
use objc2_app_kit::{
    NSBox, NSBoxType, NSColor, NSFont, NSFontWeightSemibold, NSPanel, NSTextField, NSTitlePosition,
    NSView,
};
use objc2_core_graphics::CGWindowID;
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};
use objc2_quartz_core::CATransaction;

use super::displays;
use super::overlay::make_panel;
use crate::drawing::pill::{
    DOT, DOT_COLOR, EDGE, FILL, GAP, HEIGHT, MARGIN, PADDING, TEXT_COLOR, TEXT_SIZE, WIDEST, label,
};
use crate::geometry::Rect;

/// How often the time is looked at, so it turns over close to each whole second.
const TICK: Duration = Duration::from_millis(250);

/// The pill of a take, in a panel as wide as the widest pill.
struct Pill {
    panel: Retained<NSPanel>,
    /// The panel's number, which tells this take's pill from an earlier one's.
    window: CGWindowID,
    /// Everything in the panel, which is hidden and shown as one.
    content: Retained<NSView>,
    capsule: Retained<NSBox>,
    dot: Retained<NSBox>,
    text: Retained<NSTextField>,
}

thread_local! {
    static PILL: RefCell<Option<Pill>> = const { RefCell::new(None) };
}

/// Puts the panel of a pill for a recording of `recorded`, in global points, on screen, and
/// returns its number, so that the capture can leave it out before [`show`] puts the pill in it.
///
/// An area too small to hold the pill goes without.
pub fn prepare(main: MainThreadMarker, recorded: Rect) -> Option<CGWindowID> {
    end();
    let panel = make_panel(main);
    panel.setBackgroundColor(Some(&NSColor::clearColor()));
    let content = panel.contentView()?;
    content.setHidden(true);
    let capsule = rounded(main, HEIGHT, FILL);
    capsule.setBorderColor(&color(EDGE));
    capsule.setBorderWidth(1.0);
    content.addSubview(&capsule);
    let dot = rounded(main, DOT, DOT_COLOR);
    content.addSubview(&dot);
    let text = NSTextField::labelWithString(&NSString::from_str(WIDEST), main);
    text.setFont(Some(&font()));
    text.setTextColor(Some(&color(TEXT_COLOR)));
    content.addSubview(&text);

    let pill = Pill {
        window: CGWindowID::try_from(panel.windowNumber()).ok()?,
        panel,
        content,
        capsule,
        dot,
        text,
    };
    let width = pill.width(WIDEST);
    if width > recorded.width || HEIGHT * 2.0 > recorded.height {
        return None;
    }
    let bounds = Rect {
        x: recorded.x + (recorded.width - width) / 2.0,
        y: recorded.y + recorded.height - HEIGHT - MARGIN,
        width,
        height: HEIGHT,
    };
    pill.panel
        .setFrame_display(displays::to_appkit(bounds), true);
    pill.panel.orderFrontRegardless();
    // The panel is in the list of windows the capture asks for next only once macOS has this.
    CATransaction::flush();
    let window = pill.window;
    PILL.set(Some(pill));
    Some(window)
}

/// Shows the prepared pill, if there is one, with the `time` of the video, which is `None` while
/// the recording is cut.
pub fn show(time: impl Fn() -> Option<Duration> + Send + 'static) {
    if let Some(window) = PILL.with_borrow(|pill| pill.as_ref().map(|pill| pill.window)) {
        tick(window, time);
        set_hidden(false);
    }
}

/// Hides the pill or shows it again.
pub fn set_hidden(hidden: bool) {
    PILL.with_borrow(|pill| {
        if let Some(pill) = pill {
            pill.content.setHidden(hidden);
        }
    });
}

/// Removes the pill, if there is one.
pub fn end() {
    if let Some(pill) = PILL.take() {
        pill.panel.orderOut(None);
        pill.panel.close();
    }
}

/// Keeps the time on the pill in `window` up to date until it is removed.
fn tick(window: CGWindowID, time: impl Fn() -> Option<Duration> + Send + 'static) {
    let there = PILL.with_borrow(|pill| {
        let pill = pill.as_ref().filter(|pill| pill.window == window);
        if let (Some(pill), Some(time)) = (pill, time()) {
            pill.write(&label(time));
        }
        pill.is_some()
    });
    if !there {
        return;
    }
    let Ok(when) = DispatchTime::try_from(TICK) else {
        return;
    };
    if DispatchQueue::main()
        .after(when, move || tick(window, time))
        .is_err()
    {
        tracing::warn!("failed to schedule the recording pill's next second");
    }
}

impl Pill {
    /// Writes `label` and returns how wide that makes the pill.
    fn width(&self, label: &str) -> f64 {
        self.text.setStringValue(&NSString::from_str(label));
        self.text.sizeToFit();
        PADDING + DOT + GAP + self.text.frame().size.width + PADDING
    }

    /// Writes `label` and fits the pill around it, in the middle of the panel.
    fn write(&self, label: &str) {
        if self.text.stringValue().to_string() == label {
            return;
        }
        let width = self.width(label);
        let left = (self.panel.frame().size.width - width) / 2.0;
        self.capsule.setFrame(NSRect::new(
            NSPoint::new(left, 0.0),
            NSSize::new(width, HEIGHT),
        ));
        self.dot
            .setFrameOrigin(NSPoint::new(left + PADDING, (HEIGHT - DOT) / 2.0));
        let line = self.text.frame().size.height;
        self.text.setFrameOrigin(NSPoint::new(
            left + PADDING + DOT + GAP,
            (HEIGHT - line) / 2.0,
        ));
    }
}

/// A box of `side` by `side` points with round ends, without a border.
fn rounded(main: MainThreadMarker, side: f64, fill: [u8; 4]) -> Retained<NSBox> {
    let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(side, side));
    let shape = NSBox::initWithFrame(NSBox::alloc(main), frame);
    shape.setBoxType(NSBoxType::Custom);
    shape.setTitlePosition(NSTitlePosition::NoTitle);
    shape.setBorderWidth(0.0);
    shape.setCornerRadius(side / 2.0);
    shape.setFillColor(&color(fill));
    shape
}

/// The system's font with digits of one width, so the time does not shift as it counts.
#[expect(
    unsafe_code,
    reason = "a font's weight is an extern static, which Rust reads only unsafely"
)]
fn font() -> Retained<NSFont> {
    // SAFETY: AppKit sets this constant when it loads and never changes it.
    let weight = unsafe { NSFontWeightSemibold };
    NSFont::monospacedDigitSystemFontOfSize_weight(TEXT_SIZE, weight)
}

fn color([red, green, blue, alpha]: [u8; 4]) -> Retained<NSColor> {
    let part = |part: u8| f64::from(part) / 255.0;
    NSColor::colorWithSRGBRed_green_blue_alpha(part(red), part(green), part(blue), part(alpha))
}
