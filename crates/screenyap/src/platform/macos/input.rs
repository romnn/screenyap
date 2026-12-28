//! Global keys and the pointer, from one active event tap.
//!
//! The tap runs on its own thread with a `CFRunLoop`, and sees key and mouse events in the
//! order the user made them, before any app.
//! Keys always pass through; they feed the key tracker, whose recording toggles go to the
//! daemon and whose tool decides where the next mouse-down goes.
//! While a take is armed and a drawing chord is held, a left mouse-down, its drags and its
//! mouse-up go to the overlay instead of the app, and a right-click clears the ink; during an
//! area selection the pointer drags out the area.
//! A press keeps its owner until its button comes up, so no app sees half of a click.

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::Arc;
use std::time::Instant;

use color_eyre::eyre::{self, OptionExt as _};
use dispatch2::DispatchQueue;
use objc2_core_foundation::{CFMachPort, CFRetained, CFRunLoop};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventMask, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement,
    CGEventTapProxy, CGEventType,
};
use parking_lot::Mutex;
use tokio::sync::mpsc;

use super::clock;
use super::overlay::{self, Pointer};
use crate::drawing::Tool;
use crate::geometry::{Point, Rect};
use crate::keys::{Action, DeviceId, Key, KeyEvent, KeyTracker, Modifier, Side, Toggle};
use crate::platform::{Click, ClickPosition};

/// The one keyboard an event tap reports, since it merges every keyboard.
const KEYBOARD: DeviceId = DeviceId(0);

/// The smallest side a dragged-out area needs, in points, to count as meant.
const MIN_AREA_SIDE: f64 = 8.0;

/// Who decides where the pointer goes, shared by the tap and the desktop.
#[derive(Debug, Default)]
pub struct Routing {
    /// The display a take's panel covers, while the take is armed; tool chords hand presses on
    /// it to the overlay.
    armed: Option<Rect>,
    /// The display an area selection's panel covers, while the selection runs.
    selecting: Option<Rect>,
    /// The tool whose chord is held, as the key tracker says.
    tool: Option<Tool>,
    /// Who the left button's press in progress belongs to.
    left: Option<Owner>,
    /// Whether the right button's press in progress was taken from the apps, with its drags.
    right_taken: bool,
}

/// Who a left mouse-down went to.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Owner {
    /// The overlay draws with it.
    Ink,
    /// It drags out the area of a selection, starting here.
    Selection { from: Point },
    /// It was taken from the apps, but its stroke has ended, so the rest is dropped.
    Taken,
    /// An app has it.
    App,
}

impl Routing {
    /// Arms the take on `display`: tool chords now hand presses there to the overlay.
    pub fn arm(&mut self, display: Rect) {
        self.armed = Some(display);
    }

    /// Disarms the take and finishes a stroke in progress, whose remaining drags and release
    /// the apps never see.
    pub fn disarm(&mut self) {
        self.armed = None;
        if self.left == Some(Owner::Ink) {
            self.left = Some(Owner::Taken);
            paint(Pointer::Finish { time: clock::now() });
        }
    }

    /// Starts an area selection on `display`, whose panel shows it: left presses there drag out the
    /// area until one is large enough, and a right-click cancels.
    pub fn select(&mut self, display: Rect) {
        self.selecting = Some(display);
    }

    /// Cancels an area selection, whose drag in progress the apps never see the end of.
    pub fn cancel_selection(&mut self) {
        self.selecting = None;
        if matches!(self.left, Some(Owner::Selection { .. })) {
            self.left = Some(Owner::Taken);
        }
        paint(Pointer::Select { area: None });
    }

    /// What a selection's drag from `from` to `to` spans on its display.
    fn spanned(&self, from: Point, to: Point) -> Option<Rect> {
        self.selecting
            .and_then(|display| Rect::spanning(from, to).intersect(&display))
    }
}

/// What the tap's callback needs, owned by the tap's thread.
struct Tap {
    tracker: KeyTracker,
    routing: Arc<Mutex<Routing>>,
    /// Dropped with the tap, which ends the daemon's wait for recording keys.
    toggles: mpsc::UnboundedSender<Toggle>,
    /// Presses of a pointer button that reach the apps.
    clicks: mpsc::UnboundedSender<Click>,
    /// The tap itself, to enable it again when the system disables it.
    port: Option<CFRetained<CFMachPort>>,
}

/// Starts the tap on its own thread.
///
/// # Errors
///
/// Returns an error when the system refuses the tap, which happens until Accessibility is
/// allowed for screenyap.
pub fn spawn(
    tracker: KeyTracker,
    routing: Arc<Mutex<Routing>>,
    toggles: mpsc::UnboundedSender<Toggle>,
    clicks: mpsc::UnboundedSender<Click>,
) -> eyre::Result<()> {
    let (started, start) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("event tap".to_owned())
        .spawn(move || {
            run(
                Tap {
                    tracker,
                    routing,
                    toggles,
                    clicks,
                    port: None,
                },
                &started,
            );
        })?;
    start
        .recv()
        .map_err(|_| eyre::eyre!("the event tap's thread ended before it started"))?
}

/// Creates the tap, reports to `started` whether that worked, and runs the tap's loop until
/// the tap goes away.
///
/// The tap's context is reached only through one raw pointer, from creation until the loop has
/// ended and the port is invalidated, when it is reclaimed.
#[expect(
    unsafe_code,
    reason = "the tap's context is a raw pointer the window server hands back to the callback"
)]
fn run(tap: Tap, started: &std::sync::mpsc::Sender<eyre::Result<()>>) {
    let context = Box::into_raw(Box::new(tap));
    let port = start(context);
    let running = port.is_ok();
    if started
        .send(
            port.as_ref()
                .map(|_| ())
                .map_err(|err| eyre::eyre!("{err}")),
        )
        .is_err()
    {
        tracing::debug!("nobody waited for the event tap");
    }
    if let Ok(port) = port {
        // Returns once the port is invalidated, which removes the tap's only source.
        CFRunLoop::run();
        port.invalidate();
    }
    // SAFETY: the port is invalidated or was never made, so the callback cannot run again, and
    // nothing else holds the pointer.
    drop(unsafe { Box::from_raw(context) });
    if running {
        tracing::error!("the event tap stopped, so screenyap no longer sees its keys");
        // A selection waits for a click that can no longer come; a take's overlay ignores this.
        paint(Pointer::Select { area: None });
    }
}

/// Creates the tap with `context`, and adds it to this thread's run loop.
#[expect(
    unsafe_code,
    reason = "the tap's context is written through its raw pointer before the loop runs"
)]
fn start(context: *mut Tap) -> eyre::Result<CFRetained<CFMachPort>> {
    let port = create(context).ok_or_eyre(
        "macOS refused screenyap's event tap; allow screenyap under System Settings > Privacy & \
         Security > Accessibility, or run `screenyap setup`",
    )?;
    // SAFETY: the callback runs only inside this thread's run loop, which has not started, so
    // nothing else reaches the context now.
    unsafe { (*context).port = Some(CFRetained::clone(&port)) };
    let source = CFMachPort::new_run_loop_source(None, Some(&port), 0)
        .ok_or_eyre("failed to make a run loop source of the event tap")?;
    let run_loop = CFRunLoop::current().ok_or_eyre("the event tap's thread has no run loop")?;
    run_loop.add_source(Some(&source), common_modes());
    CGEvent::tap_enable(&port, true);
    Ok(port)
}

/// The events the tap receives: keys, modifiers, and the mouse buttons and drags.
const TAPPED: [CGEventType; 10] = [
    CGEventType::KeyDown,
    CGEventType::KeyUp,
    CGEventType::FlagsChanged,
    CGEventType::LeftMouseDown,
    CGEventType::LeftMouseDragged,
    CGEventType::LeftMouseUp,
    CGEventType::RightMouseDown,
    CGEventType::RightMouseDragged,
    CGEventType::OtherMouseDown,
    CGEventType::RightMouseUp,
];

#[expect(
    unsafe_code,
    reason = "creating an event tap hands a raw callback context to the window server"
)]
fn create(context: *mut Tap) -> Option<CFRetained<CFMachPort>> {
    let events = TAPPED
        .iter()
        .fold(0, |mask: CGEventMask, event| mask | (1 << event.0));
    // SAFETY: `context` stays valid until the port is invalidated, and only the tap's thread,
    // which runs the callback, uses it.
    unsafe {
        CGEvent::tap_create(
            CGEventTapLocation::SessionEventTap,
            CGEventTapPlacement::HeadInsertEventTap,
            CGEventTapOptions::Default,
            events,
            Some(callback),
            context.cast::<c_void>(),
        )
    }
}

#[expect(
    unsafe_code,
    reason = "the common run loop modes are an extern static, which Rust reads only unsafely"
)]
fn common_modes() -> Option<&'static objc2_core_foundation::CFRunLoopMode> {
    // SAFETY: Core Foundation sets this constant when it loads and never changes it.
    unsafe { objc2_core_foundation::kCFRunLoopCommonModes }
}

/// The tap's callback: returns the event to pass it on, or null to take it from the apps.
#[expect(
    unsafe_code,
    reason = "the window server calls this with the raw context the tap was made with"
)]
unsafe extern "C-unwind" fn callback(
    _proxy: CGEventTapProxy,
    kind: CGEventType,
    event: NonNull<CGEvent>,
    context: *mut c_void,
) -> *mut CGEvent {
    // SAFETY: `context` is the tap's context, valid until its port is invalidated, and only
    // this callback, on the tap's thread, holds a reference to it, for the call.
    let Some(tap) = (unsafe { context.cast::<Tap>().as_mut() }) else {
        return event.as_ptr();
    };
    // SAFETY: the window server passes a valid event for the duration of the call.
    let event_ref = unsafe { event.as_ref() };
    if tap.handle(kind, event_ref) {
        event.as_ptr()
    } else {
        std::ptr::null_mut()
    }
}

impl Tap {
    /// Handles one event; true passes it on to the apps.
    fn handle(&mut self, kind: CGEventType, event: &CGEvent) -> bool {
        let at = || {
            let location = CGEvent::location(Some(event));
            Point {
                x: location.x,
                y: location.y,
            }
        };
        match kind {
            CGEventType::TapDisabledByTimeout | CGEventType::TapDisabledByUserInput => {
                self.restart();
                true
            }
            CGEventType::KeyDown | CGEventType::KeyUp => {
                let code =
                    CGEvent::integer_value_field(Some(event), CGEventField::KeyboardEventKeycode);
                let key = key(code);
                let event = if kind == CGEventType::KeyDown {
                    KeyEvent::Pressed {
                        device: KEYBOARD,
                        key,
                    }
                } else {
                    KeyEvent::Released {
                        device: KEYBOARD,
                        key,
                    }
                };
                self.key(event);
                true
            }
            CGEventType::FlagsChanged => {
                let code =
                    CGEvent::integer_value_field(Some(event), CGEventField::KeyboardEventKeycode);
                if let Some((key, mask)) = modifier(code) {
                    let flags = CGEvent::flags(Some(event)).0;
                    let event = if flags & mask == 0 {
                        KeyEvent::Released {
                            device: KEYBOARD,
                            key,
                        }
                    } else {
                        KeyEvent::Pressed {
                            device: KEYBOARD,
                            key,
                        }
                    };
                    self.key(event);
                } else {
                    // Caps Lock, or a modifier screenyap does not track, comes between taps.
                    self.tracker.interrupt();
                }
                true
            }
            CGEventType::LeftMouseDown => {
                // A click with Option, such as adding a cursor, is no tap of Option.
                self.tracker.interrupt();
                let to_app = self.left_down(at());
                if to_app {
                    self.click(at());
                }
                to_app
            }
            CGEventType::LeftMouseDragged => self.left_dragged(at()),
            CGEventType::LeftMouseUp => self.left_up(at()),
            CGEventType::RightMouseDown => {
                self.tracker.interrupt();
                let to_app = self.right_down(at());
                if to_app {
                    self.click(at());
                }
                to_app
            }
            CGEventType::OtherMouseDown => {
                self.tracker.interrupt();
                self.click(at());
                true
            }
            CGEventType::RightMouseDragged => !self.routing.lock().right_taken,
            CGEventType::RightMouseUp => !std::mem::take(&mut self.routing.lock().right_taken),
            _ => true,
        }
    }

    /// Feeds a key to the tracker and carries out what it decides.
    fn key(&mut self, event: KeyEvent) {
        for action in self.tracker.handle(event, Instant::now()) {
            match action {
                Action::Toggle(toggle) => {
                    if self.toggles.send(toggle).is_err() {
                        tracing::debug!("the daemon stopped listening for recording keys");
                    }
                }
                Action::GrowTool(tool) => {
                    let mut routing = self.routing.lock();
                    routing.tool = Some(tool);
                    if routing.left == Some(Owner::Ink) {
                        paint(Pointer::Grow { tool });
                    }
                }
                Action::SetTool(tool) => {
                    let mut routing = self.routing.lock();
                    routing.tool = tool;
                    if tool.is_some() && routing.armed.is_some() {
                        tracing::debug!("the overlay has the pointer");
                    }
                    // Letting go of any of the chord's keys ends the stroke.
                    if routing.left == Some(Owner::Ink) {
                        routing.left = Some(Owner::Taken);
                        paint(Pointer::Finish { time: clock::now() });
                    }
                }
            }
        }
    }

    /// A press on the selection's display drags out the area, and a press with a tool chord on
    /// the take's display draws; any other press is the apps'.
    fn left_down(&self, at: Point) -> bool {
        let mut routing = self.routing.lock();
        let on = |display: Option<Rect>| display.is_some_and(|display| display.contains(at));
        let owner = if on(routing.selecting) {
            Owner::Selection { from: at }
        } else if let (true, Some(tool)) = (on(routing.armed), routing.tool) {
            paint(Pointer::Press {
                at,
                tool,
                time: clock::now(),
            });
            Owner::Ink
        } else {
            Owner::App
        };
        routing.left = Some(owner);
        owner == Owner::App
    }

    /// Reports a press that reaches the apps, where the event says it was.
    fn click(&self, point: Point) {
        let click = Click {
            at: clock::now(),
            position: ClickPosition { point, exact: true },
        };
        if self.clicks.send(click).is_err() {
            tracing::debug!("the daemon stopped listening for clicks");
        }
    }

    fn left_dragged(&self, at: Point) -> bool {
        let routing = self.routing.lock();
        match routing.left {
            Some(Owner::Ink) => paint(Pointer::Drag { at }),
            Some(Owner::Selection { from }) => paint(Pointer::Outline {
                area: routing.spanned(from, at),
            }),
            Some(Owner::Taken) => {}
            Some(Owner::App) | None => return true,
        }
        false
    }

    fn left_up(&self, at: Point) -> bool {
        let mut routing = self.routing.lock();
        match routing.left.take() {
            Some(Owner::Ink) => paint(Pointer::Release {
                at,
                time: clock::now(),
            }),
            Some(Owner::Selection { from }) => {
                let area = routing
                    .spanned(from, at)
                    .filter(|area| area.width >= MIN_AREA_SIDE && area.height >= MIN_AREA_SIDE);
                if area.is_some() {
                    routing.selecting = None;
                    paint(Pointer::Select { area });
                } else {
                    // A click is not an area, so the selection waits for the next drag.
                    paint(Pointer::Outline { area: None });
                }
            }
            Some(Owner::Taken) => {}
            Some(Owner::App) | None => return true,
        }
        false
    }

    /// A right-click on the selection's display cancels it, and one with a tool chord on the
    /// take's display clears the ink; either takes the click and its drags from the apps.
    fn right_down(&self, at: Point) -> bool {
        let mut routing = self.routing.lock();
        if routing
            .selecting
            .is_some_and(|display| display.contains(at))
        {
            routing.cancel_selection();
        } else if routing.tool.is_some()
            && routing.armed.is_some_and(|display| display.contains(at))
        {
            paint(Pointer::Clear);
        } else {
            return true;
        }
        routing.right_taken = true;
        false
    }

    /// Enables the tap again after the system disabled it, which loses the events in between:
    /// held keys count as released, and a stroke in progress ends.
    fn restart(&mut self) {
        tracing::warn!("the system disabled the event tap; enabling it again");
        if let Some(port) = &self.port {
            CGEvent::tap_enable(port, true);
        }
        self.key(KeyEvent::DeviceReset { device: KEYBOARD });
        let mut routing = self.routing.lock();
        if routing.left == Some(Owner::Ink) {
            paint(Pointer::Finish { time: clock::now() });
        }
        routing.left = None;
        routing.right_taken = false;
    }
}

/// Hands a pointer event to the overlay on the main thread, after every earlier one.
fn paint(pointer: Pointer) {
    DispatchQueue::main().exec_async(move || overlay::handle(pointer));
}

/// The key a virtual key code names; codes name key positions, like evdev's.
fn key(code: i64) -> Key {
    const LETTERS: [(i64, char); 26] = [
        (0x00, 'A'),
        (0x0B, 'B'),
        (0x08, 'C'),
        (0x02, 'D'),
        (0x0E, 'E'),
        (0x03, 'F'),
        (0x05, 'G'),
        (0x04, 'H'),
        (0x22, 'I'),
        (0x26, 'J'),
        (0x28, 'K'),
        (0x25, 'L'),
        (0x2E, 'M'),
        (0x2D, 'N'),
        (0x1F, 'O'),
        (0x23, 'P'),
        (0x0C, 'Q'),
        (0x0F, 'R'),
        (0x01, 'S'),
        (0x11, 'T'),
        (0x20, 'U'),
        (0x09, 'V'),
        (0x0D, 'W'),
        (0x07, 'X'),
        (0x10, 'Y'),
        (0x06, 'Z'),
    ];
    const DIGITS: [(i64, char); 10] = [
        (0x1D, '0'),
        (0x12, '1'),
        (0x13, '2'),
        (0x14, '3'),
        (0x15, '4'),
        (0x17, '5'),
        (0x16, '6'),
        (0x1A, '7'),
        (0x1C, '8'),
        (0x19, '9'),
    ];
    const FUNCTIONS: [(i64, u8); 20] = [
        (0x7A, 1),
        (0x78, 2),
        (0x63, 3),
        (0x76, 4),
        (0x60, 5),
        (0x61, 6),
        (0x62, 7),
        (0x64, 8),
        (0x65, 9),
        (0x6D, 10),
        (0x67, 11),
        (0x6F, 12),
        (0x69, 13),
        (0x6B, 14),
        (0x71, 15),
        (0x6A, 16),
        (0x40, 17),
        (0x4F, 18),
        (0x50, 19),
        (0x5A, 20),
    ];
    if let Some(letter) = find(&LETTERS, code) {
        return Key::Letter(letter);
    }
    if let Some(digit) = find(&DIGITS, code) {
        return Key::Digit(digit);
    }
    if let Some(function) = find(&FUNCTIONS, code) {
        return Key::Function(function);
    }
    Key::Other(u32::try_from(code).unwrap_or(u32::MAX))
}

/// The value `code` maps to in `table`.
fn find<T: Copy>(table: &[(i64, T)], code: i64) -> Option<T> {
    table
        .iter()
        .find(|(known, _)| *known == code)
        .map(|(_, value)| *value)
}

/// The modifier a key code names, with the device flag that is set while it is down.
///
/// The device flags tell the two sides apart, which the general flags do not: releasing one
/// Control while the other is held clears only its own flag.
fn modifier(code: i64) -> Option<(Key, u64)> {
    let (modifier, side, mask) = match code {
        0x3B => (Modifier::Ctrl, Side::Left, 0x0000_0001),
        0x3E => (Modifier::Ctrl, Side::Right, 0x0000_2000),
        0x38 => (Modifier::Shift, Side::Left, 0x0000_0002),
        0x3C => (Modifier::Shift, Side::Right, 0x0000_0004),
        0x3A => (Modifier::Alt, Side::Left, 0x0000_0020),
        0x3D => (Modifier::Alt, Side::Right, 0x0000_0040),
        0x37 => (Modifier::Super, Side::Left, 0x0000_0008),
        0x36 => (Modifier::Super, Side::Right, 0x0000_0010),
        _ => return None,
    };
    Some((Key::Modifier { modifier, side }, mask))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_codes_name_positions() {
        assert_eq!(key(0x0F), Key::Letter('R'));
        assert_eq!(key(0x0D), Key::Letter('W'));
        assert_eq!(key(0x1D), Key::Digit('0'));
        assert_eq!(key(0x7A), Key::Function(1));
        assert_eq!(key(0x69), Key::Function(13));
        assert_eq!(key(0x31), Key::Other(0x31));
    }

    #[test]
    fn each_side_of_a_modifier_has_its_own_flag() {
        let left = modifier(0x3B);
        let right = modifier(0x3E);
        assert_ne!(left.map(|(_, mask)| mask), right.map(|(_, mask)| mask));
        assert_eq!(modifier(0x00), None);
    }
}
