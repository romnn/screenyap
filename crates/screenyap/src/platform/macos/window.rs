//! The focused window, which the frontmost app names through Accessibility.

use std::ptr::NonNull;

use objc2_app_kit::NSWorkspace;
use objc2_application_services::{AXError, AXUIElement, AXValue, AXValueType};
use objc2_core_foundation::{CFRetained, CFString, CFType, CGPoint, CGSize};

use crate::geometry::Rect;
use crate::platform::WindowInfo;

/// The process ID of the app that owns the menu bar, whose focused window a window recording
/// records.
pub fn frontmost_app() -> Option<i32> {
    NSWorkspace::sharedWorkspace()
        .frontmostApplication()
        .map(|app| app.processIdentifier())
}

/// The focused window of the app `pid`, in global coordinates with the origin at the top left
/// of the main display, or `None` when the app names none or Accessibility is not allowed.
///
/// Accessibility asks the app over IPC, so this blocks; call it off the async runtime.
pub fn focused_window(pid: i32) -> Option<WindowInfo> {
    let app = application(pid);
    let window = attribute(&app, "AXFocusedWindow")?
        .downcast::<AXUIElement>()
        .ok()?;
    let position = attribute(&window, "AXPosition")?
        .downcast::<AXValue>()
        .ok()?;
    let position = point(&position)?;
    let size = attribute(&window, "AXSize")?.downcast::<AXValue>().ok()?;
    let size = size_of(&size)?;
    let title = attribute(&window, "AXTitle")
        .and_then(|title| title.downcast::<CFString>().ok())
        .map(|title| title.to_string())
        .filter(|title| !title.is_empty());
    Some(WindowInfo {
        frame: Rect {
            x: position.x,
            y: position.y,
            width: size.width,
            height: size.height,
        },
        title,
    })
}

#[expect(
    unsafe_code,
    reason = "creating an Accessibility element is an FFI call that objc2 marks unsafe"
)]
fn application(pid: i32) -> CFRetained<AXUIElement> {
    // SAFETY: any process ID is accepted; one without an app gives an element whose
    // attributes fail to copy.
    unsafe { AXUIElement::new_application(pid) }
}

/// The value of the attribute `name` of `element`, or `None` when it has none.
#[expect(
    unsafe_code,
    reason = "copying an Accessibility attribute writes through a raw out-pointer"
)]
fn attribute(element: &AXUIElement, name: &'static str) -> Option<CFRetained<CFType>> {
    let mut value: *const CFType = std::ptr::null();
    // SAFETY: `value` is a valid place for the attribute, which the call stores retained.
    let copied = unsafe {
        element.copy_attribute_value(&CFString::from_static_str(name), NonNull::from(&mut value))
    };
    if copied != AXError::Success {
        return None;
    }
    let value = NonNull::new(value.cast_mut())?;
    // SAFETY: a successful copy hands over one reference, which `CFRetained` now owns.
    Some(unsafe { CFRetained::from_raw(value) })
}

#[expect(
    unsafe_code,
    reason = "reading an Accessibility value writes through a raw out-pointer"
)]
fn point(value: &AXValue) -> Option<CGPoint> {
    let mut point = CGPoint::new(0.0, 0.0);
    // SAFETY: `point` is a `CGPoint`, the type the call writes for `AXValueType::CGPoint`.
    unsafe { value.value(AXValueType::CGPoint, NonNull::from(&mut point).cast()) }.then_some(point)
}

#[expect(
    unsafe_code,
    reason = "reading an Accessibility value writes through a raw out-pointer"
)]
fn size_of(value: &AXValue) -> Option<CGSize> {
    let mut size = CGSize::new(0.0, 0.0);
    // SAFETY: `size` is a `CGSize`, the type the call writes for `AXValueType::CGSize`.
    unsafe { value.value(AXValueType::CGSize, NonNull::from(&mut size).cast()) }.then_some(size)
}
