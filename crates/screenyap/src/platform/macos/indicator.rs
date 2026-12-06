//! The recording icon in the menu bar, shown while a recording runs; a click asks to stop it.

use std::cell::RefCell;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol};
use objc2::{DefinedClass as _, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{NSColor, NSImage, NSStatusBar, NSStatusItem, NSVariableStatusItemLength};
use objc2_foundation::ns_string;
use tokio::sync::mpsc;

use crate::platform::TakeId;

thread_local! {
    /// The menu bar item showing now and its click target, which the item's button holds only
    /// weakly. Only the main thread touches it.
    static SHOWN: RefCell<Option<(Retained<NSStatusItem>, Retained<StopClick>)>> =
        const { RefCell::new(None) };
}

/// Shows the icon for `take`, in place of any shown, and sends `take` to `stops` on a click.
pub fn show(main: MainThreadMarker, take: TakeId, stops: mpsc::UnboundedSender<TakeId>) {
    hide();
    let bar = NSStatusBar::systemStatusBar();
    let item = bar.statusItemWithLength(NSVariableStatusItemLength);
    let Some(button) = item.button(main) else {
        bar.removeStatusItem(&item);
        tracing::warn!("the menu bar item has no button; this recording shows no icon");
        return;
    };
    let Some(image) = NSImage::imageWithSystemSymbolName_accessibilityDescription(
        ns_string!("record.circle"),
        Some(ns_string!("screenyap is recording")),
    ) else {
        bar.removeStatusItem(&item);
        tracing::warn!("macOS has no record symbol; this recording shows no icon");
        return;
    };
    button.setImage(Some(&image));
    button.setContentTintColor(Some(&NSColor::systemRedColor()));
    button.setToolTip(Some(ns_string!("Stop the screenyap recording")));
    let click = StopClick::new(main, take, stops);
    let target: &AnyObject = &click;
    #[expect(
        unsafe_code,
        reason = "AppKit's target and action setters are raw messages objc2 marks unsafe"
    )]
    // SAFETY: the target is a `StopClick`, which answers `stop:`, and `SHOWN` keeps it alive as
    // long as the button shows.
    unsafe {
        button.setTarget(Some(target));
        button.setAction(Some(sel!(stop:)));
    }
    SHOWN.with(|slot| *slot.borrow_mut() = Some((item, click)));
}

/// Removes the icon, if one shows.
pub fn hide() {
    if let Some((item, _click)) = SHOWN.with(|slot| slot.borrow_mut().take()) {
        NSStatusBar::systemStatusBar().removeStatusItem(&item);
    }
}

/// The take a click stops, and where the request goes.
struct Click {
    take: TakeId,
    stops: mpsc::UnboundedSender<TakeId>,
}

define_class!(
    // SAFETY: `NSObject` has no subclassing requirements, and `StopClick` does not implement
    // `Drop`.
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[name = "ScreenyapStopClick"]
    #[ivars = Click]
    struct StopClick;

    // SAFETY: `NSObjectProtocol` has no safety requirements.
    unsafe impl NSObjectProtocol for StopClick {}

    impl StopClick {
        // SAFETY: an action message passes its sender and expects nothing back.
        #[unsafe(method(stop:))]
        fn stop(&self, _sender: Option<&AnyObject>) {
            let Click { take, stops } = self.ivars();
            if stops.send(*take).is_err() {
                tracing::debug!("nobody listens for the recording icon's clicks");
            }
        }
    }
);

impl StopClick {
    fn new(
        main: MainThreadMarker,
        take: TakeId,
        stops: mpsc::UnboundedSender<TakeId>,
    ) -> Retained<Self> {
        let this = Self::alloc(main).set_ivars(Click { take, stops });
        // SAFETY: `NSObject`'s `init` is the designated initializer.
        #[expect(
            unsafe_code,
            reason = "calling a superclass initializer is a raw message send"
        )]
        unsafe {
            msg_send![super(this), init]
        }
    }
}
