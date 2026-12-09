//! Global keys and pointer button presses read from the kernel's input devices with evdev.
//!
//! Reading is passive: devices are not grabbed, so every key still reaches the focused app.
//! This works the same under every Wayland compositor and X11, and needs read access to
//! `/dev/input`, which `screenyap setup` grants (see [`access`]).

mod access;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use color_eyre::eyre;
use evdev::raw_stream::{EventStream, RawDevice};
use evdev::{EventSummary, KeyCode, SynchronizationCode};
use parking_lot::Mutex;
use tokio::sync::mpsc;

use crate::clock::MonotonicTime;
use crate::keys::{DeviceId, Key, KeyEvent, Modifier, Side};

pub use access::setup;

/// What the input devices report, in the order screenyap reads it.
///
/// Each device is read on its own, so the order between devices can lag the order the events
/// happened in; `kernel`, the kernel's time for each, which every device shares, says that.
#[derive(Debug)]
pub enum Input {
    /// A key event and when screenyap read it, which a double tap is timed by.
    Key {
        event: KeyEvent,
        at: Instant,
        kernel: SystemTime,
    },
    /// A pointer button went down; which one stays out, as keys do.
    Press {
        at: MonotonicTime,
        kernel: SystemTime,
    },
}

/// How often `/dev/input` is scanned for keyboards plugged in later.
const RESCAN_INTERVAL: Duration = Duration::from_secs(2);

/// Starts forwarding key events from every keyboard and button presses from every pointer,
/// including ones plugged in later.
///
/// Reading pointers is optional: without them clicks go unseen, and keys work as before.
///
/// # Errors
///
/// Returns an error when no keyboard can be opened, usually because `screenyap setup` has not
/// run yet.
pub fn spawn(events: mpsc::UnboundedSender<Input>) -> eyre::Result<()> {
    let opened = Arc::new(Mutex::new(HashSet::new()));
    let Opened {
        keyboards,
        pointers,
    } = open_new_devices(&opened, &events);
    tracing::info!(keyboards, pointers, "reading the keyboards and pointers");
    if keyboards == 0 {
        eyre::bail!(
            "screenyap could not open any keyboard under /dev/input, where it reads global keys; \
             run `screenyap setup` once to let this login read keyboards, without logging out"
        );
    }
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(RESCAN_INTERVAL);
        while !events.is_closed() {
            interval.tick().await;
            open_new_devices(&opened, &events);
        }
    });
    Ok(())
}

/// How many devices of each kind opened.
#[derive(Debug, Default)]
struct Opened {
    keyboards: usize,
    pointers: usize,
}

/// Opens every keyboard and pointer not opened yet and returns how many of each it opened.
fn open_new_devices(
    opened: &Arc<Mutex<HashSet<PathBuf>>>,
    events: &mpsc::UnboundedSender<Input>,
) -> Opened {
    let mut found = Opened::default();
    for (path, device) in readable_devices() {
        let keyboard = is_keyboard(&device);
        if opened.lock().contains(&path) || !(keyboard || is_pointer(&device)) {
            continue;
        }
        let Some(device_id) = device_id(&path) else {
            continue;
        };
        let stream = match device.into_event_stream() {
            Ok(stream) => stream,
            Err(err) => {
                tracing::warn!(?err, path = %path.display(), "failed to read input device");
                continue;
            }
        };
        tracing::debug!(path = %path.display(), keyboard, "reading input device");
        if keyboard {
            found.keyboards += 1;
        } else {
            found.pointers += 1;
        }
        opened.lock().insert(path.clone());
        tokio::spawn(read_device(
            stream,
            device_id,
            path,
            Arc::clone(opened),
            events.clone(),
        ));
    }
    found
}

/// Forwards one device's key edges and button presses until it goes away.
///
/// The raw stream is read, without evdev's state synchronization: that applies a dropped
/// block's events to its cached state before comparing against it, so a release lost to an
/// overflow would never be reported.
/// After `SYN_DROPPED` the keyboard counts as reset instead, and the rest of that block is
/// ignored, as the kernel's input documentation asks.
async fn read_device(
    mut stream: EventStream,
    device: DeviceId,
    path: PathBuf,
    opened: Arc<Mutex<HashSet<PathBuf>>>,
    events: mpsc::UnboundedSender<Input>,
) {
    let mut dropping = false;
    loop {
        let event = match stream.next_event().await {
            Ok(event) => event,
            Err(err) => {
                tracing::debug!(?err, path = %path.display(), "keyboard went away");
                // The reset goes out before the path may be opened again, so it never clears
                // keys the reopened keyboard reports.
                send(
                    &events,
                    KeyEvent::DeviceReset { device },
                    Instant::now(),
                    SystemTime::now(),
                );
                opened.lock().remove(&path);
                return;
            }
        };
        let key_event = match event.destructure() {
            EventSummary::Synchronization(_, SynchronizationCode::SYN_DROPPED, _) => {
                tracing::debug!(path = %path.display(), "keyboard dropped events");
                dropping = true;
                Some(KeyEvent::DeviceReset { device })
            }
            EventSummary::Synchronization(_, SynchronizationCode::SYN_REPORT, _) => {
                dropping = false;
                None
            }
            EventSummary::Key(_, code, 1) if !dropping && is_button(code) => {
                if events
                    .send(Input::Press {
                        at: super::monotonic_now(),
                        kernel: event.timestamp(),
                    })
                    .is_err()
                {
                    return;
                }
                None
            }
            EventSummary::Key(_, code, value) if !dropping => {
                key(code).and_then(|key| match value {
                    1 => Some(KeyEvent::Pressed { device, key }),
                    0 => Some(KeyEvent::Released { device, key }),
                    // Value 2 is key repeat, which carries no new edge.
                    _ => None,
                })
            }
            _ => None,
        };
        if let Some(key_event) = key_event {
            // How long the event waited between the kernel and screenyap; which key it was stays
            // out, since a trace would otherwise record what the user types elsewhere.
            let age = event.timestamp().elapsed().unwrap_or_default();
            let _key = tracing::debug_span!("key", age_us = age.as_micros()).entered();
            // Read as it arrives, before the queue the overlay's calls may hold it in; the
            // kernel's timestamp is wall-clock time, which can jump.
            if !send(&events, key_event, Instant::now(), event.timestamp()) {
                return;
            }
        }
    }
}

/// Sends a key event that happened `at`, and says whether the daemon still listens.
fn send(
    events: &mpsc::UnboundedSender<Input>,
    event: KeyEvent,
    at: Instant,
    kernel: SystemTime,
) -> bool {
    events.send(Input::Key { event, at, kernel }).is_ok()
}

/// Whether a mouse opens, as the daemon opens it.
fn pointer_readable() -> bool {
    readable_devices().any(|(_, device)| is_pointer(&device) && !is_keyboard(&device))
}

/// Whether a keyboard opens, as the daemon opens it.
fn keyboard_readable() -> bool {
    readable_devices().any(|(_, device)| is_keyboard(&device))
}

/// Every input device this process may read, opened read-only: screenyap only listens, even
/// where it may also write, which would let it type.
fn readable_devices() -> impl Iterator<Item = (PathBuf, RawDevice)> {
    std::fs::read_dir("/dev/input")
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| device_id(path).is_some())
        .filter_map(|path| {
            let file = std::fs::File::open(&path).ok()?;
            let device = RawDevice::from_fd(file.into()).ok()?;
            Some((path, device))
        })
}

/// Whether a device has a mouse's buttons, as a mouse, a trackball or a clickpad does.
fn is_pointer(device: &RawDevice) -> bool {
    device
        .supported_keys()
        .is_some_and(|keys| keys.contains(KeyCode::BTN_LEFT))
}

/// Whether a key code is a pointer button.
fn is_button(code: KeyCode) -> bool {
    [KeyCode::BTN_LEFT, KeyCode::BTN_RIGHT, KeyCode::BTN_MIDDLE].contains(&code)
}

fn is_keyboard(device: &RawDevice) -> bool {
    device
        .supported_keys()
        .is_some_and(|keys| keys.contains(KeyCode::KEY_A) || keys.contains(KeyCode::KEY_LEFTCTRL))
}

/// The device's number from its `/dev/input/eventN` path.
fn device_id(path: &Path) -> Option<DeviceId> {
    let name = path.file_name()?.to_str()?;
    name.strip_prefix("event")?.parse().ok().map(DeviceId)
}

/// Maps an evdev key code, which names a physical key position, to a [`Key`].
fn key(code: KeyCode) -> Option<Key> {
    let modifier = |modifier, side| Some(Key::Modifier { modifier, side });
    let code = code.code();
    match code {
        29 => modifier(Modifier::Ctrl, Side::Left),
        97 => modifier(Modifier::Ctrl, Side::Right),
        42 => modifier(Modifier::Shift, Side::Left),
        54 => modifier(Modifier::Shift, Side::Right),
        56 => modifier(Modifier::Alt, Side::Left),
        100 => modifier(Modifier::Alt, Side::Right),
        125 => modifier(Modifier::Super, Side::Left),
        126 => modifier(Modifier::Super, Side::Right),
        2..=10 => char::from_digit(u32::from(code - 1), 10).map(Key::Digit),
        11 => Some(Key::Digit('0')),
        59..=68 => u8::try_from(code - 58).ok().map(Key::Function),
        87 => Some(Key::Function(11)),
        88 => Some(Key::Function(12)),
        183..=194 => u8::try_from(code - 170).ok().map(Key::Function),
        // Only mouse buttons and the like have codes this high, and they are no keys.
        256.. => None,
        _ => Some(letter(code).map_or(Key::Other(u32::from(code)), Key::Letter)),
    }
}

/// The letter at a physical key position, named as on a US layout.
fn letter(code: u16) -> Option<char> {
    const LETTERS: [(u16, char); 26] = [
        (30, 'A'),
        (48, 'B'),
        (46, 'C'),
        (32, 'D'),
        (18, 'E'),
        (33, 'F'),
        (34, 'G'),
        (35, 'H'),
        (23, 'I'),
        (36, 'J'),
        (37, 'K'),
        (38, 'L'),
        (50, 'M'),
        (49, 'N'),
        (24, 'O'),
        (25, 'P'),
        (16, 'Q'),
        (19, 'R'),
        (31, 'S'),
        (20, 'T'),
        (22, 'U'),
        (47, 'V'),
        (17, 'W'),
        (45, 'X'),
        (21, 'Y'),
        (44, 'Z'),
    ];
    LETTERS
        .iter()
        .find_map(|&(letter_code, letter)| (letter_code == code).then_some(letter))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_physical_key_codes() {
        assert_eq!(key(KeyCode::KEY_R), Some(Key::Letter('R')));
        assert_eq!(key(KeyCode::KEY_1), Some(Key::Digit('1')));
        assert_eq!(key(KeyCode::KEY_0), Some(Key::Digit('0')));
        assert_eq!(key(KeyCode::KEY_F1), Some(Key::Function(1)));
        assert_eq!(key(KeyCode::KEY_F12), Some(Key::Function(12)));
        assert_eq!(key(KeyCode::KEY_F13), Some(Key::Function(13)));
        assert_eq!(
            key(KeyCode::KEY_RIGHTMETA),
            Some(Key::Modifier {
                modifier: Modifier::Super,
                side: Side::Right
            })
        );
        assert_eq!(key(KeyCode::KEY_SPACE), Some(Key::Other(57)));
        assert_eq!(key(KeyCode::BTN_LEFT), None);
    }

    #[test]
    fn reads_the_device_number_from_its_path() {
        assert_eq!(
            device_id(Path::new("/dev/input/event12")),
            Some(DeviceId(12))
        );
        assert_eq!(device_id(Path::new("/dev/input/mice")), None);
    }
}
