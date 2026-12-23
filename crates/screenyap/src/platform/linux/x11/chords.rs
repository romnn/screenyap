//! The tool chords as the X server knows them.
//!
//! In an X11 session the server itself gives the overlay each press made with a tool's modifiers,
//! so the press is the overlay's however late screenyap hears of the keys: a window mapped once
//! the keys are down catches only the presses after it shows, and on a busy machine the first
//! ones went to the app below.

use x11rb::errors::ConnectionError;
use x11rb::protocol::xproto::{
    ButtonIndex, ConnectionExt as _, Cursor, EventMask, GrabMode, KeyButMask, ModMask, Window,
};
use x11rb::rust_connection::RustConnection;

use crate::drawing::Tool;
use crate::keys::{Bindings, Modifier, Side};

/// The modifiers a chord is made of; Caps Lock and Num Lock may be on with any of them.
const CHORD_MODIFIERS: [Modifier; 4] = [
    Modifier::Ctrl,
    Modifier::Shift,
    Modifier::Alt,
    Modifier::Super,
];

/// Each tool with the modifiers that ask for it.
#[derive(Debug)]
pub(super) struct Chords(Vec<(Tool, u16)>);

impl Chords {
    /// The chords of `bindings` that take their modifiers from either side of the keyboard, since
    /// the X server does not tell the sides apart.
    pub(super) fn new(bindings: &Bindings) -> Self {
        let chords = (1_u8..16).filter_map(|combination| {
            let held: Vec<Modifier> = CHORD_MODIFIERS
                .into_iter()
                .enumerate()
                .filter_map(|(bit, modifier)| (combination & (1 << bit) != 0).then_some(modifier))
                .collect();
            let tool = |side: Side| {
                bindings.tool(&held.iter().map(|modifier| (*modifier, side)).collect())
            };
            let tool = tool(Side::Left).filter(|left| tool(Side::Right) == Some(*left))?;
            let mask = held.into_iter().map(mask).fold(0, |all, one| all | one);
            Some((tool, mask))
        });
        Self(chords.collect())
    }

    /// No chords, for a session whose X server never sees the presses.
    pub(super) fn none() -> Self {
        Self(Vec::new())
    }

    /// The tool whose modifiers are exactly the ones held in `state`.
    pub(super) fn tool(&self, state: KeyButMask) -> Option<Tool> {
        let all = CHORD_MODIFIERS
            .map(mask)
            .into_iter()
            .fold(0, |all, one| all | one);
        let held = u16::from(state) & all;
        self.0
            .iter()
            .find(|(_, mask)| *mask == held)
            .map(|(tool, _)| *tool)
    }

    /// Whether `to`'s chord is `from`'s with modifiers added.
    pub(super) fn grows(&self, from: Tool, to: Tool) -> bool {
        let mask = |wanted: Tool| {
            self.0
                .iter()
                .find(|(tool, _)| *tool == wanted)
                .map(|(_, mask)| *mask)
        };
        matches!((mask(from), mask(to)), (Some(from), Some(to)) if from != to && from & to == from)
    }

    /// Has the X server give `root`'s client every left and right press made with a chord, and
    /// the pointer until its release, showing `cursor` meanwhile.
    ///
    /// A press another client has claimed on the root stays with that client, whatever windows
    /// the overlay shows.
    pub(super) fn claim(
        &self,
        connection: &RustConnection,
        root: Window,
        cursor: Cursor,
    ) -> Result<(), ConnectionError> {
        self.each(|button, modifiers| {
            connection.grab_button(
                false,
                root,
                EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE | EventMask::POINTER_MOTION,
                GrabMode::ASYNC,
                GrabMode::ASYNC,
                x11rb::NONE,
                cursor,
                button,
                modifiers,
            )?;
            Ok(())
        })
    }

    /// Leaves those presses to the apps again.
    pub(super) fn release(
        &self,
        connection: &RustConnection,
        root: Window,
    ) -> Result<(), ConnectionError> {
        self.each(|button, modifiers| {
            connection.ungrab_button(button, root, modifiers)?;
            Ok(())
        })
    }

    fn each(
        &self,
        request: impl Fn(ButtonIndex, ModMask) -> Result<(), ConnectionError>,
    ) -> Result<(), ConnectionError> {
        // The server matches modifiers exactly, locks included.
        let locks = [
            0,
            u16::from(ModMask::LOCK),
            u16::from(ModMask::M2),
            u16::from(ModMask::LOCK | ModMask::M2),
        ];
        for (_, mask) in &self.0 {
            for lock in locks {
                for button in [ButtonIndex::M1, ButtonIndex::M3] {
                    request(button, ModMask::from(mask | lock))?;
                }
            }
        }
        Ok(())
    }
}

/// The bit of a modifier in the X server's state.
fn mask(modifier: Modifier) -> u16 {
    u16::from(match modifier {
        Modifier::Ctrl => ModMask::CONTROL,
        Modifier::Shift => ModMask::SHIFT,
        Modifier::Alt => ModMask::M1,
        Modifier::Super => ModMask::M4,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::BindingsSpec;

    /// The X server takes a chord only when either side of the keyboard gives it, and tells the
    /// tools apart whatever locks are on.
    #[test]
    fn a_chord_that_names_a_side_stays_with_the_window() -> color_eyre::eyre::Result<()> {
        let chords = Chords::new(&Bindings::parse(&BindingsSpec {
            record_screen: "Alt Alt",
            record_window: "Ctrl+Super+W",
            hide: "Ctrl+Super+H",
            pen: "Ctrl",
            rectangle: "Ctrl+Shift",
            eraser: "RightCtrl+Alt",
        })?);
        let state = |modifiers: KeyButMask| chords.tool(modifiers);
        assert_eq!(state(KeyButMask::CONTROL), Some(Tool::Pen));
        assert_eq!(
            state(KeyButMask::CONTROL | KeyButMask::SHIFT | KeyButMask::MOD2 | KeyButMask::LOCK),
            Some(Tool::Rectangle)
        );
        assert_eq!(state(KeyButMask::CONTROL | KeyButMask::MOD1), None);
        assert_eq!(state(KeyButMask::default()), None);
        assert!(chords.grows(Tool::Pen, Tool::Rectangle));
        assert!(!chords.grows(Tool::Rectangle, Tool::Pen));
        Ok(())
    }
}
