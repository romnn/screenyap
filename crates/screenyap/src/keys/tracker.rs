//! The configured bindings, and the tracker that turns key events into actions with them.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use super::{Chord, ChordError, DeviceId, Key, KeyEvent, Modifier, Shortcut, Side};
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
    /// Hand the pointer to the overlay with this tool, because a key was added to the ones held
    /// for the last tool. A drag in progress becomes this tool's too: the key only came late.
    GrowTool(Tool),
}

/// The configured shortcuts and chords, validated.
#[derive(Clone, Debug)]
pub struct Bindings {
    pub record_screen: Shortcut,
    pub record_window: Shortcut,
    pub hide: Shortcut,
    pub pen: Chord,
    pub rectangle: Chord,
    pub eraser: Chord,
}

/// The shortcuts and chords as written in the configuration.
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
    /// Parses and validates the configured shortcuts and chords.
    ///
    /// # Errors
    ///
    /// Returns a [`ChordError`] when a chord does not parse, a recording or hiding shortcut is
    /// neither a chord with a key nor a double tap, or a tool chord is not made of modifiers
    /// only.
    pub fn parse(spec: &BindingsSpec<'_>) -> Result<Self, ChordError> {
        Ok(Self {
            record_screen: Shortcut::parse(spec.record_screen, "record_screen")?,
            record_window: Shortcut::parse(spec.record_window, "record_window")?,
            hide: Shortcut::parse(spec.hide, "hide")?,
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

    /// The tool whose chord is made of exactly the `held` modifiers.
    pub fn tool(&self, held: &HashSet<(Modifier, Side)>) -> Option<Tool> {
        [
            (&self.pen, Tool::Pen),
            (&self.rectangle, Tool::Rectangle),
            (&self.eraser, Tool::Eraser),
        ]
        .into_iter()
        .find_map(|(chord, tool)| chord.modifiers_match(held).then_some(tool))
    }
}

/// The longest a modifier may stay down and still count as a tap.
const TAP_HOLD: Duration = Duration::from_millis(300);

/// The longest pause between the two taps of a double tap.
const TAP_GAP: Duration = Duration::from_millis(400);

/// A modifier key on one keyboard, and when it went down or came up.
#[derive(Debug)]
struct TapEdge {
    device: DeviceId,
    key: Key,
    at: Instant,
}

/// Tracks which keys are down and turns key events into [`Action`]s.
#[derive(Debug)]
pub struct KeyTracker {
    pub bindings: Bindings,
    held: HashSet<(DeviceId, Key)>,
    tool: Option<Tool>,
    /// The press of a modifier while no other key was down, which its release makes a tap.
    pressed: Option<TapEdge>,
    /// The release that ended the last tap, which a second tap may follow.
    tapped: Option<TapEdge>,
}

impl KeyTracker {
    /// Starts with no key held and no tool active.
    #[must_use]
    pub fn new(bindings: Bindings) -> Self {
        Self {
            bindings,
            held: HashSet::new(),
            tool: None,
            pressed: None,
            tapped: None,
        }
    }

    /// Applies one key event that happened at `at` and returns the actions it triggers, in
    /// order.
    pub fn handle(&mut self, event: KeyEvent, at: Instant) -> Vec<Action> {
        let mut actions = Vec::new();
        let added = matches!(event, KeyEvent::Pressed { .. });
        match event {
            KeyEvent::Pressed { device, key } => {
                // Key repeat arrives as presses of a key that is already down, so only an
                // edge counts.
                if self.held.insert((device, key)) {
                    self.tap_down(device, key, at);
                    if !matches!(key, Key::Modifier { .. }) {
                        let modifiers = self.held_modifiers();
                        actions.extend(self.toggles(|shortcut| match shortcut {
                            Shortcut::Chord(chord) => {
                                chord.key == Some(key) && chord.modifiers_match(&modifiers)
                            }
                            Shortcut::DoubleTap(_) => false,
                        }));
                    }
                }
            }
            KeyEvent::Released { device, key } => {
                if self.held.remove(&(device, key)) {
                    actions.extend(self.tap_up(device, key, at));
                }
            }
            KeyEvent::DeviceReset { device } => {
                self.held.retain(|&(held_device, _)| held_device != device);
                self.interrupt();
            }
        }
        let tool = self.held_tool();
        if tool != self.tool {
            let last = std::mem::replace(&mut self.tool, tool);
            actions.push(match (last, tool) {
                (Some(_), Some(tool)) if added => Action::GrowTool(tool),
                _ => Action::SetTool(tool),
            });
        }
        actions
    }

    /// Forgets a double tap in progress, for input that comes between its taps without being a
    /// key, such as a mouse click.
    pub fn interrupt(&mut self) {
        self.pressed = None;
        self.tapped = None;
    }

    /// The toggles of the shortcuts that `pressed` says were pressed, logged: every recording
    /// shortcut, or else the hiding one.
    fn toggles(&self, pressed: impl Fn(&Shortcut) -> bool) -> Vec<Action> {
        let bindings = &self.bindings;
        let recordings = [
            (
                &bindings.record_screen,
                Toggle::Recording(RecordingKind::Screen),
                "start or stop a screen recording",
            ),
            (
                &bindings.record_window,
                Toggle::Recording(RecordingKind::Window),
                "start or stop a window recording",
            ),
        ];
        let hide = (&bindings.hide, Toggle::Hidden, "hide or show the drawings");
        let mut toggles: Vec<_> = recordings
            .into_iter()
            .filter(|(shortcut, ..)| pressed(shortcut))
            .collect();
        if toggles.is_empty() && pressed(hide.0) {
            toggles.push(hide);
        }
        toggles
            .into_iter()
            .map(|(shortcut, toggle, does)| {
                tracing::info!(%shortcut, "pressed the shortcut to {does}");
                Action::Toggle(toggle)
            })
            .collect()
    }

    /// Starts a tap on a modifier pressed while no other key is down, and ends any tap on
    /// another key.
    fn tap_down(&mut self, device: DeviceId, key: Key, at: Instant) {
        let fresh = matches!(key, Key::Modifier { .. }) && self.held.len() == 1;
        if fresh {
            self.pressed = Some(TapEdge { device, key, at });
        } else {
            self.interrupt();
        }
    }

    /// Completes the tap on `key` released at `at`, and returns the toggles it completes as
    /// the second tap of a double tap.
    fn tap_up(&mut self, device: DeviceId, key: Key, at: Instant) -> Vec<Action> {
        let Some(pressed) = self.pressed.take() else {
            return Vec::new();
        };
        let same_key = |edge: &TapEdge| edge.device == device && edge.key == key;
        if !same_key(&pressed) || at.duration_since(pressed.at) > TAP_HOLD {
            self.interrupt();
            return Vec::new();
        }
        let doubled = self.tapped.take().is_some_and(|first| {
            same_key(&first) && pressed.at.duration_since(first.at) <= TAP_GAP
        });
        if !doubled {
            self.tapped = Some(TapEdge { device, key, at });
            return Vec::new();
        }
        self.toggles(|shortcut| match shortcut {
            Shortcut::DoubleTap(chord) => chord.is_tapped_by(key),
            Shortcut::Chord(_) => false,
        })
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
        self.bindings.tool(&modifiers)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEYBOARD: DeviceId = DeviceId(1);

    fn defaults() -> Bindings {
        Bindings::parse(&BindingsSpec {
            record_screen: "Alt Alt",
            record_window: "Ctrl+Super+W",
            hide: "Ctrl+Super+H",
            pen: "Ctrl",
            rectangle: "Ctrl+Shift",
            eraser: "Ctrl+Alt",
        })
        .unwrap()
    }

    /// A tracker fed by a clock the test moves on.
    struct Typing {
        keys: KeyTracker,
        now: Instant,
    }

    impl Typing {
        fn new(bindings: Bindings) -> Self {
            Self {
                keys: KeyTracker::new(bindings),
                now: Instant::now(),
            }
        }

        fn handle(&mut self, event: KeyEvent) -> Vec<Action> {
            self.keys.handle(event, self.now)
        }

        fn wait(&mut self, time: Duration) {
            self.now += time;
        }

        /// Presses `key` and lets go of it after `hold`, returning what both did.
        fn tap(&mut self, key: Key, hold: Duration) -> Vec<Action> {
            let mut actions = self.handle(press(key));
            self.wait(hold);
            actions.extend(self.handle(release(key)));
            actions
        }
    }

    /// A quick tap's hold, and a quick pause between taps.
    const QUICK: Duration = Duration::from_millis(100);

    /// Time enough for any double tap in progress to lapse.
    const LATER: Duration = Duration::from_secs(1);

    /// A double tap of left Alt, the default screen shortcut, returning what its second tap did.
    fn double_tap_alt(keys: &mut Typing) -> Vec<Action> {
        keys.tap(LEFT_ALT, QUICK);
        keys.wait(QUICK);
        keys.tap(LEFT_ALT, QUICK)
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
    const LEFT_ALT: Key = Key::Modifier {
        modifier: Modifier::Alt,
        side: Side::Left,
    };
    const LEFT_SUPER: Key = Key::Modifier {
        modifier: Modifier::Super,
        side: Side::Left,
    };
    const SCREEN: Action = Action::Toggle(Toggle::Recording(RecordingKind::Screen));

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
            Err(ChordError::NotAShortcut {
                binding: "record_window",
                ..
            })
        ));
    }

    #[test]
    fn holding_a_chord_selects_its_tool_and_releasing_returns_the_pointer() {
        let mut keys = Typing::new(defaults());

        // Ctrl alone is the pen; adding Shift turns it into the rectangle.
        assert_eq!(
            keys.handle(press(LEFT_CTRL)),
            [Action::SetTool(Some(Tool::Pen))]
        );
        assert_eq!(
            keys.handle(press(LEFT_SHIFT)),
            [Action::GrowTool(Tool::Rectangle)]
        );

        // Releasing Shift falls back to the pen without growing it, so it ends a rectangle in
        // progress, and releasing Ctrl hands the pointer back.
        assert_eq!(
            keys.handle(release(LEFT_SHIFT)),
            [Action::SetTool(Some(Tool::Pen))]
        );
        assert_eq!(keys.handle(release(LEFT_CTRL)), [Action::SetTool(None)]);
    }

    #[test]
    fn a_shortcut_typed_with_ctrl_cancels_the_pen() {
        let mut keys = Typing::new(defaults());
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
        let mut keys = Typing::new(defaults());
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
        let mut keys = Typing::new(bindings);
        assert_eq!(keys.handle(press(LEFT_CTRL)), []);
    }

    #[test]
    fn recording_chords_fire_once_per_press_with_exact_modifiers() {
        let mut keys = Typing::new(defaults());
        keys.handle(press(LEFT_CTRL));
        keys.handle(press(LEFT_SUPER));

        // The first press of W toggles; key repeat of the held W does not.
        let window = Action::Toggle(Toggle::Recording(RecordingKind::Window));
        assert_eq!(keys.handle(press(Key::Letter('W'))), [window]);
        assert_eq!(keys.handle(press(Key::Letter('W'))), []);
        keys.handle(release(Key::Letter('W')));

        // An extra modifier makes it a different chord.
        keys.handle(press(LEFT_SHIFT));
        assert_eq!(keys.handle(press(Key::Letter('W'))), []);
    }

    #[test]
    fn the_hide_chord_toggles_on_each_press() {
        let mut keys = Typing::new(defaults());
        keys.handle(press(LEFT_CTRL));
        keys.handle(press(LEFT_SUPER));
        let hide = Action::Toggle(Toggle::Hidden);
        assert_eq!(keys.handle(press(Key::Letter('H'))), [hide]);
        assert_eq!(keys.handle(press(Key::Letter('H'))), []);
        keys.handle(release(Key::Letter('H')));
        assert_eq!(keys.handle(press(Key::Letter('H'))), [hide]);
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
        let mut keys = Typing::new(bindings);
        keys.handle(press(LEFT_SUPER));
        keys.handle(press(LEFT_ALT));
        assert_eq!(keys.handle(press(Key::Letter('R'))), [SCREEN]);
    }

    #[test]
    fn a_double_tap_toggles_once_on_its_second_release() {
        let mut keys = Typing::new(defaults());
        assert_eq!(keys.tap(LEFT_ALT, QUICK), []);
        keys.wait(QUICK);
        assert_eq!(keys.handle(press(LEFT_ALT)), []);
        keys.wait(QUICK);
        assert_eq!(keys.handle(release(LEFT_ALT)), [SCREEN]);

        // A third tap starts the next double tap rather than finishing this one again.
        keys.wait(QUICK);
        assert_eq!(keys.tap(LEFT_ALT, QUICK), []);
        keys.wait(QUICK);
        assert_eq!(keys.tap(LEFT_ALT, QUICK), [SCREEN]);
    }

    #[test]
    fn slow_or_held_taps_are_no_double_tap() {
        let mut keys = Typing::new(defaults());
        keys.tap(LEFT_ALT, QUICK);
        keys.wait(TAP_GAP + Duration::from_millis(1));
        assert_eq!(keys.tap(LEFT_ALT, QUICK), []);

        keys.wait(LATER);
        keys.tap(LEFT_ALT, TAP_HOLD + Duration::from_millis(1));
        keys.wait(QUICK);
        assert_eq!(keys.tap(LEFT_ALT, QUICK), []);
        keys.wait(QUICK);
        assert_eq!(keys.tap(LEFT_ALT, TAP_HOLD + Duration::from_millis(1)), []);

        // Each Alt key taps on its own.
        keys.wait(LATER);
        keys.tap(LEFT_ALT, QUICK);
        keys.wait(QUICK);
        assert_eq!(keys.tap(modifier(Modifier::Alt, Side::Right), QUICK), []);
    }

    #[test]
    fn any_other_input_between_the_taps_is_no_double_tap() {
        let mut keys = Typing::new(defaults());

        // Alt+C, as when copying with Alt remapped to Ctrl.
        keys.tap(LEFT_ALT, QUICK);
        keys.wait(QUICK);
        keys.handle(press(LEFT_ALT));
        keys.tap(Key::Letter('C'), QUICK);
        assert_eq!(keys.handle(release(LEFT_ALT)), []);
        keys.wait(QUICK);
        assert_eq!(keys.tap(LEFT_ALT, QUICK), []);

        // Releasing Ctrl of the eraser first leaves Alt held, which is no tap.
        keys.wait(LATER);
        keys.tap(LEFT_ALT, QUICK);
        keys.wait(QUICK);
        keys.handle(press(LEFT_CTRL));
        keys.handle(press(LEFT_ALT));
        keys.handle(release(LEFT_CTRL));
        assert_eq!(keys.handle(release(LEFT_ALT)), []);
        keys.wait(QUICK);
        assert_eq!(keys.tap(LEFT_ALT, QUICK), []);

        // A click, which only the platform sees.
        keys.wait(LATER);
        keys.tap(LEFT_ALT, QUICK);
        keys.keys.interrupt();
        keys.wait(QUICK);
        assert_eq!(keys.tap(LEFT_ALT, QUICK), []);

        // A keyboard that drops events.
        keys.wait(LATER);
        keys.tap(LEFT_ALT, QUICK);
        keys.handle(KeyEvent::DeviceReset { device: KEYBOARD });
        keys.wait(QUICK);
        assert_eq!(keys.tap(LEFT_ALT, QUICK), []);

        keys.wait(LATER);
        assert_eq!(double_tap_alt(&mut keys), [SCREEN]);
    }

    #[test]
    fn a_reset_keyboard_releases_its_keys() {
        let mut keys = Typing::new(defaults());
        keys.handle(press(LEFT_CTRL));
        assert_eq!(
            keys.handle(KeyEvent::DeviceReset { device: KEYBOARD }),
            [Action::SetTool(None)]
        );
    }
}
