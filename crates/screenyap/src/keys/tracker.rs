//! The configured bindings, and the tracker that turns key events into actions with them.

use std::collections::HashSet;

use super::{Chord, ChordError, DeviceId, Key, KeyEvent, Modifier, Side};
use crate::drawing::Tool;

/// What a recording records.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordingKind {
    /// The whole monitor.
    Screen,
    /// A window, or an area the user drags out, fixed when the recording starts.
    Window,
}

/// What a chord asks the daemon to toggle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Toggle {
    /// Start a recording of this kind, or stop the running one.
    Recording(RecordingKind),
    /// Hide everything screenyap draws during the recording, or show it again.
    Hidden,
}

/// What the daemon should do in response to keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Pass this toggle to the daemon.
    Toggle(Toggle),
    /// Hand the pointer to the overlay with this tool, or back to the apps with `None`.
    SetTool(Option<Tool>),
}

/// The configured chords, validated.
#[derive(Clone, Debug)]
pub struct Bindings {
    pub record_screen: Chord,
    pub record_window: Chord,
    pub hide: Chord,
    pub pen: Chord,
    pub rectangle: Chord,
    pub eraser: Chord,
}

/// The chords as written in the configuration.
#[derive(Clone, Debug)]
pub struct BindingsSpec<'a> {
    pub record_screen: &'a str,
    pub record_window: &'a str,
    pub hide: &'a str,
    pub pen: &'a str,
    pub rectangle: &'a str,
    pub eraser: &'a str,
}

impl Bindings {
    /// Parses and validates the configured chords.
    ///
    /// # Errors
    ///
    /// Returns a [`ChordError`] when a chord does not parse, a recording or hiding chord lacks a
    /// key, or a tool chord is not made of modifiers only.
    pub fn parse(spec: &BindingsSpec<'_>) -> Result<Self, ChordError> {
        Ok(Self {
            record_screen: spec
                .record_screen
                .parse::<Chord>()?
                .require_key("record_screen")?,
            record_window: spec
                .record_window
                .parse::<Chord>()?
                .require_key("record_window")?,
            hide: spec.hide.parse::<Chord>()?.require_key("hide")?,
            pen: spec.pen.parse::<Chord>()?.require_modifiers_only("pen")?,
            rectangle: spec
                .rectangle
                .parse::<Chord>()?
                .require_modifiers_only("rectangle")?,
            eraser: spec
                .eraser
                .parse::<Chord>()?
                .require_modifiers_only("eraser")?,
        })
    }
}

/// Tracks which keys are down and turns key events into [`Action`]s.
#[derive(Debug)]
pub struct KeyTracker {
    bindings: Bindings,
    held: HashSet<(DeviceId, Key)>,
    tool: Option<Tool>,
}

impl KeyTracker {
    /// Starts with no key held and no tool active.
    #[must_use]
    pub fn new(bindings: Bindings) -> Self {
        Self {
            bindings,
            held: HashSet::new(),
            tool: None,
        }
    }

    /// Applies one key event and returns the actions it triggers, in order.
    pub fn handle(&mut self, event: KeyEvent) -> Vec<Action> {
        let mut actions = Vec::new();
        match event {
            KeyEvent::Pressed { device, key } => {
                // Key repeat arrives as presses of a key that is already down, so only an
                // edge counts.
                let is_edge = self.held.insert((device, key));
                if is_edge && !matches!(key, Key::Modifier { .. }) {
                    let modifiers = self.held_modifiers();
                    for (chord, kind) in [
                        (&self.bindings.record_screen, RecordingKind::Screen),
                        (&self.bindings.record_window, RecordingKind::Window),
                    ] {
                        if chord.key == Some(key) && chord.modifiers_match(&modifiers) {
                            actions.push(Action::Toggle(Toggle::Recording(kind)));
                        }
                    }
                    // A recording chord wins over a hiding chord bound to the same keys.
                    let hide = &self.bindings.hide;
                    if actions.is_empty()
                        && hide.key == Some(key)
                        && hide.modifiers_match(&modifiers)
                    {
                        actions.push(Action::Toggle(Toggle::Hidden));
                    }
                }
            }
            KeyEvent::Released { device, key } => {
                self.held.remove(&(device, key));
            }
            KeyEvent::DeviceReset { device } => {
                self.held.retain(|&(held_device, _)| held_device != device);
            }
        }
        let tool = self.held_tool();
        if tool != self.tool {
            self.tool = tool;
            actions.push(Action::SetTool(tool));
        }
        actions
    }

    fn held_modifiers(&self) -> HashSet<(Modifier, Side)> {
        self.held
            .iter()
            .filter_map(|&(_, key)| match key {
                Key::Modifier { modifier, side } => Some((modifier, side)),
                _ => None,
            })
            .collect()
    }

    /// The tool whose chord is held exactly, if no other key is down.
    fn held_tool(&self) -> Option<Tool> {
        let other_key_down = self
            .held
            .iter()
            .any(|&(_, key)| !matches!(key, Key::Modifier { .. }));
        if other_key_down {
            return None;
        }
        let modifiers = self.held_modifiers();
        if modifiers.is_empty() {
            return None;
        }
        [
            (&self.bindings.pen, Tool::Pen),
            (&self.bindings.rectangle, Tool::Rectangle),
            (&self.bindings.eraser, Tool::Eraser),
        ]
        .into_iter()
        .find_map(|(chord, tool)| chord.modifiers_match(&modifiers).then_some(tool))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEYBOARD: DeviceId = DeviceId(1);

    fn defaults() -> Bindings {
        Bindings::parse(&BindingsSpec {
            record_screen: "Super+Alt+R",
            record_window: "Super+Alt+W",
            hide: "Super+Alt+Shift+H",
            pen: "Ctrl",
            rectangle: "Ctrl+Shift",
            eraser: "Ctrl+Alt",
        })
        .unwrap()
    }

    fn modifier(modifier: Modifier, side: Side) -> Key {
        Key::Modifier { modifier, side }
    }

    fn press(key: Key) -> KeyEvent {
        KeyEvent::Pressed {
            device: KEYBOARD,
            key,
        }
    }

    fn release(key: Key) -> KeyEvent {
        KeyEvent::Released {
            device: KEYBOARD,
            key,
        }
    }

    const LEFT_CTRL: Key = Key::Modifier {
        modifier: Modifier::Ctrl,
        side: Side::Left,
    };
    const LEFT_SHIFT: Key = Key::Modifier {
        modifier: Modifier::Shift,
        side: Side::Left,
    };

    #[test]
    fn rejects_tool_chords_with_keys_and_recording_chords_without() {
        let mut spec = BindingsSpec {
            record_screen: "Super+Alt+R",
            record_window: "Super+Alt+W",
            hide: "Super+Alt+Shift+H",
            pen: "Ctrl+P",
            rectangle: "Ctrl+Shift",
            eraser: "Ctrl+Alt",
        };
        assert!(matches!(
            Bindings::parse(&spec),
            Err(ChordError::NotModifiersOnly { binding: "pen", .. })
        ));
        spec.pen = "Ctrl";
        spec.record_window = "Super+Alt";
        assert!(matches!(
            Bindings::parse(&spec),
            Err(ChordError::NoKey {
                binding: "record_window",
                ..
            })
        ));
    }

    #[test]
    fn holding_a_chord_selects_its_tool_and_releasing_returns_the_pointer() {
        let mut keys = KeyTracker::new(defaults());

        // Ctrl alone is the pen; adding Shift turns it into the rectangle.
        assert_eq!(
            keys.handle(press(LEFT_CTRL)),
            [Action::SetTool(Some(Tool::Pen))]
        );
        assert_eq!(
            keys.handle(press(LEFT_SHIFT)),
            [Action::SetTool(Some(Tool::Rectangle))]
        );

        // Releasing Shift falls back to the pen, releasing Ctrl hands the pointer back.
        assert_eq!(
            keys.handle(release(LEFT_SHIFT)),
            [Action::SetTool(Some(Tool::Pen))]
        );
        assert_eq!(keys.handle(release(LEFT_CTRL)), [Action::SetTool(None)]);
    }

    #[test]
    fn a_shortcut_typed_with_ctrl_cancels_the_pen() {
        let mut keys = KeyTracker::new(defaults());
        keys.handle(press(LEFT_CTRL));

        // Ctrl+C is a shortcut for the app, so the pen gives the pointer back at once.
        assert_eq!(
            keys.handle(press(Key::Letter('C'))),
            [Action::SetTool(None)]
        );
        assert_eq!(
            keys.handle(release(Key::Letter('C'))),
            [Action::SetTool(Some(Tool::Pen))]
        );
    }

    #[test]
    fn either_side_satisfies_a_sideless_modifier() {
        let mut keys = KeyTracker::new(defaults());
        assert_eq!(
            keys.handle(press(modifier(Modifier::Ctrl, Side::Right))),
            [Action::SetTool(Some(Tool::Pen))]
        );
    }

    #[test]
    fn a_sided_binding_ignores_the_other_side() {
        let bindings = Bindings::parse(&BindingsSpec {
            record_screen: "Super+Alt+R",
            record_window: "Super+Alt+W",
            hide: "Super+Alt+Shift+H",
            pen: "RightCtrl",
            rectangle: "RightCtrl+Shift",
            eraser: "RightCtrl+Alt",
        })
        .unwrap();
        let mut keys = KeyTracker::new(bindings);
        assert_eq!(keys.handle(press(LEFT_CTRL)), []);
    }

    #[test]
    fn recording_chords_fire_once_per_press_with_exact_modifiers() {
        let mut keys = KeyTracker::new(defaults());
        keys.handle(press(modifier(Modifier::Super, Side::Left)));
        keys.handle(press(modifier(Modifier::Alt, Side::Left)));

        // The first press of R toggles; key repeat of the held R does not.
        assert_eq!(
            keys.handle(press(Key::Letter('R'))),
            [Action::Toggle(Toggle::Recording(RecordingKind::Screen))]
        );
        assert_eq!(keys.handle(press(Key::Letter('R'))), []);
        keys.handle(release(Key::Letter('R')));

        // An extra modifier makes it a different chord.
        keys.handle(press(LEFT_SHIFT));
        assert_eq!(keys.handle(press(Key::Letter('W'))), []);
    }

    #[test]
    fn the_hide_chord_toggles_on_each_press() {
        let mut keys = KeyTracker::new(defaults());
        for key in [
            modifier(Modifier::Super, Side::Left),
            modifier(Modifier::Alt, Side::Left),
            LEFT_SHIFT,
        ] {
            keys.handle(press(key));
        }
        assert_eq!(
            keys.handle(press(Key::Letter('H'))),
            [Action::Toggle(Toggle::Hidden)]
        );
        assert_eq!(keys.handle(press(Key::Letter('H'))), []);
        keys.handle(release(Key::Letter('H')));
        assert_eq!(
            keys.handle(press(Key::Letter('H'))),
            [Action::Toggle(Toggle::Hidden)]
        );
    }

    #[test]
    fn a_recording_chord_wins_over_a_hiding_chord_on_the_same_keys() {
        let bindings = Bindings::parse(&BindingsSpec {
            record_screen: "Super+Alt+R",
            record_window: "Super+Alt+W",
            hide: "Super+Alt+R",
            pen: "Ctrl",
            rectangle: "Ctrl+Shift",
            eraser: "Ctrl+Alt",
        })
        .unwrap();
        let mut keys = KeyTracker::new(bindings);
        keys.handle(press(modifier(Modifier::Super, Side::Left)));
        keys.handle(press(modifier(Modifier::Alt, Side::Left)));
        assert_eq!(
            keys.handle(press(Key::Letter('R'))),
            [Action::Toggle(Toggle::Recording(RecordingKind::Screen))]
        );
    }

    #[test]
    fn a_reset_keyboard_releases_its_keys() {
        let mut keys = KeyTracker::new(defaults());
        keys.handle(press(LEFT_CTRL));
        assert_eq!(
            keys.handle(KeyEvent::DeviceReset { device: KEYBOARD }),
            [Action::SetTool(None)]
        );
    }
}
