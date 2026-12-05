//! Global key events and the bindings that turn them into actions.
//!
//! Keys are observed, not swallowed, so the focused app sees them too.
//! A drawing tool is active exactly while its modifier chord is held and no other key is down,
//! and a recording or hiding shortcut acts on the press of its key, or on the second of two
//! quick taps of its modifiers.

mod chord;
mod tracker;

pub use chord::{Chord, ChordError, Shortcut};
pub use tracker::{Action, Bindings, BindingsSpec, KeyTracker, RecordingKind, Toggle};

/// A modifier key, regardless of its side.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Modifier {
    Ctrl,
    Shift,
    Alt,
    /// The Super, Windows or Command key.
    Super,
}

/// The side of the keyboard a modifier key sits on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Side {
    Left,
    Right,
}

/// A physical key, as an input source reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    Modifier {
        modifier: Modifier,
        side: Side,
    },
    /// A letter `A` to `Z`, in upper case.
    Letter(char),
    /// A digit `0` to `9`.
    Digit(char),
    /// A function key `F1` to `F24`.
    Function(u8),
    /// Any other key, by the input source's own code; bindings cannot name it.
    Other(u32),
}

/// Identifies the keyboard a key event came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DeviceId(pub u32);

/// A key going down or up, or a keyboard whose state can no longer be trusted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyEvent {
    Pressed {
        device: DeviceId,
        key: Key,
    },
    Released {
        device: DeviceId,
        key: Key,
    },
    /// The keyboard disappeared or dropped events, so every key on it counts as released.
    DeviceReset {
        device: DeviceId,
    },
}
