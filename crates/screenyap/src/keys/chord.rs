//! Key chords as the configuration writes them, such as `Ctrl+Super+W` or `RightCtrl`, and the
//! shortcuts made of them, such as `Alt Alt` for a double tap of Alt.

use std::collections::HashSet;
use std::fmt;
use std::str::FromStr;

use super::{Key, Modifier, Side};

/// One modifier of a chord, optionally restricted to one side.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ModifierSpec {
    modifier: Modifier,
    side: Option<Side>,
}

/// A key combination from the configuration, such as `Ctrl+Super+W` or `Ctrl+Shift`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chord {
    modifiers: Vec<ModifierSpec>,
    pub(super) key: Option<Key>,
    text: String,
}

/// A chord in the configuration could not be parsed.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ChordError {
    #[error("empty key chord")]
    Empty,
    #[error("unknown key {name:?} in chord {chord:?}")]
    UnknownKey { chord: String, name: String },
    #[error("chord {chord:?} names more than one non-modifier key")]
    SeveralKeys { chord: String },
    #[error(r#"chord {chord:?} for {binding} must be modifiers only, such as "Ctrl+Shift""#)]
    NotModifiersOnly {
        chord: String,
        binding: &'static str,
    },
    #[error(
        "shortcut {chord:?} for {binding} needs modifiers and one other key, such as \"Ctrl+Super+W\", \
         or one modifier tapped twice, such as \"Alt Alt\""
    )]
    NotAShortcut {
        chord: String,
        binding: &'static str,
    },
}

impl FromStr for Chord {
    type Err = ChordError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let mut modifiers = Vec::new();
        let mut key = None;
        for name in text
            .split('+')
            .map(str::trim)
            .filter(|name| !name.is_empty())
        {
            if let Some(spec) = parse_modifier(name) {
                modifiers.push(spec);
                continue;
            }
            let parsed = parse_key(name).ok_or_else(|| ChordError::UnknownKey {
                chord: text.to_owned(),
                name: name.to_owned(),
            })?;
            if key.replace(parsed).is_some() {
                return Err(ChordError::SeveralKeys {
                    chord: text.to_owned(),
                });
            }
        }
        if modifiers.is_empty() && key.is_none() {
            return Err(ChordError::Empty);
        }
        Ok(Self {
            modifiers,
            key,
            text: text.trim().to_owned(),
        })
    }
}

impl fmt::Display for Chord {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.text)
    }
}

fn parse_modifier(name: &str) -> Option<ModifierSpec> {
    let lower = name.to_ascii_lowercase();
    let (side, base) = if let Some(base) = lower.strip_prefix("left") {
        (Some(Side::Left), base)
    } else if let Some(base) = lower.strip_prefix("right") {
        (Some(Side::Right), base)
    } else {
        (None, lower.as_str())
    };
    let modifier = match base {
        "ctrl" | "control" => Modifier::Ctrl,
        "shift" => Modifier::Shift,
        "alt" | "option" => Modifier::Alt,
        "super" | "meta" | "cmd" | "command" | "win" => Modifier::Super,
        _ => return None,
    };
    Some(ModifierSpec { modifier, side })
}

fn parse_key(name: &str) -> Option<Key> {
    let upper = name.to_ascii_uppercase();
    let mut chars = upper.chars();
    match (chars.next(), chars.next()) {
        (Some(letter @ 'A'..='Z'), None) => return Some(Key::Letter(letter)),
        (Some(digit @ '0'..='9'), None) => return Some(Key::Digit(digit)),
        _ => {}
    }
    let number = upper.strip_prefix('F')?.parse::<u8>().ok()?;
    (1..=24).contains(&number).then_some(Key::Function(number))
}

impl Chord {
    /// Whether the held modifiers are exactly this chord's modifiers, with none missing or extra.
    pub(super) fn modifiers_match(&self, held: &HashSet<(Modifier, Side)>) -> bool {
        let every_spec_held = self.modifiers.iter().all(|spec| {
            held.iter()
                .any(|&(modifier, side)| spec_covers(*spec, modifier, side))
        });
        let every_held_wanted = held.iter().all(|&(modifier, side)| {
            self.modifiers
                .iter()
                .any(|spec| spec_covers(*spec, modifier, side))
        });
        every_spec_held && every_held_wanted
    }

    pub(super) fn require_modifiers_only(self, binding: &'static str) -> Result<Self, ChordError> {
        if self.key.is_some() || self.modifiers.is_empty() {
            return Err(ChordError::NotModifiersOnly {
                chord: self.text,
                binding,
            });
        }
        Ok(self)
    }
}

/// A recording or hiding shortcut from the configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Shortcut {
    /// Acts on the press of the chord's key with exactly its modifiers held, such as
    /// `Ctrl+Super+W`.
    Chord(Chord),
    /// Acts when one modifier key is tapped twice in quick succession with no other key,
    /// written as the modifier twice, such as `Alt Alt`.
    DoubleTap(Chord),
}

impl Shortcut {
    /// Parses the shortcut configured for `binding`.
    ///
    /// # Errors
    ///
    /// Returns a [`ChordError`] when a chord does not parse, or the text is neither a chord with
    /// a key nor one modifier written twice.
    pub fn parse(text: &str, binding: &'static str) -> Result<Self, ChordError> {
        let not_a_shortcut = || ChordError::NotAShortcut {
            chord: text.to_owned(),
            binding,
        };
        // Spaces around a `+` belong to one chord, so only the rest separate the taps.
        let compact = text.split('+').map(str::trim).collect::<Vec<_>>().join("+");
        let chords = compact
            .split_whitespace()
            .map(str::parse::<Chord>)
            .collect::<Result<Vec<_>, _>>()?;
        match chords.as_slice() {
            [] => Err(ChordError::Empty),
            [chord] if chord.key.is_some() => Ok(Self::Chord(chord.clone())),
            [first, second]
                if first.key.is_none()
                    && second.key.is_none()
                    && first.modifiers.len() == 1
                    && first.modifiers == second.modifiers =>
            {
                Ok(Self::DoubleTap(first.clone()))
            }
            _ => Err(not_a_shortcut()),
        }
    }
}

impl fmt::Display for Shortcut {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Chord(chord) => write!(formatter, "{chord}"),
            Self::DoubleTap(chord) => write!(formatter, "{chord} tapped twice"),
        }
    }
}

impl Chord {
    /// Whether tapping `key` alone taps this chord's one modifier.
    pub(super) fn is_tapped_by(&self, key: Key) -> bool {
        let Key::Modifier { modifier, side } = key else {
            return false;
        };
        matches!(self.modifiers.as_slice(), [spec] if spec_covers(*spec, modifier, side))
    }
}

fn spec_covers(spec: ModifierSpec, modifier: Modifier, side: Side) -> bool {
    spec.modifier == modifier && spec.side.is_none_or(|wanted| wanted == side)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_chords_with_sides_and_aliases() {
        let chord: Chord = "rightctrl + cmd + f12".parse().unwrap();
        assert_eq!(chord.key, Some(Key::Function(12)));
        assert_eq!(chord.modifiers.len(), 2);
        assert_eq!(
            "Ctrl+Bogus".parse::<Chord>(),
            Err(ChordError::UnknownKey {
                chord: "Ctrl+Bogus".to_owned(),
                name: "Bogus".to_owned()
            })
        );
        assert!(matches!(
            "Ctrl+A+B".parse::<Chord>(),
            Err(ChordError::SeveralKeys { .. })
        ));
    }

    #[test]
    fn a_shortcut_is_a_chord_with_a_key_or_a_modifier_tapped_twice() {
        let chord = |text: &str| text.parse::<Chord>().unwrap();
        assert_eq!(
            Shortcut::parse("Ctrl + Super + W", "hide"),
            Ok(Shortcut::Chord(chord("Ctrl+Super+W")))
        );
        assert_eq!(
            Shortcut::parse(" Alt  alt ", "hide"),
            Ok(Shortcut::DoubleTap(chord("Alt")))
        );
        assert_eq!(
            Shortcut::parse("RightCtrl RightCtrl", "hide"),
            Ok(Shortcut::DoubleTap(chord("RightCtrl")))
        );
        for text in [
            "Alt",
            "Alt Ctrl",
            "Alt+R Alt+R",
            "Alt Alt Alt",
            "Ctrl+Shift Ctrl+Shift",
        ] {
            assert!(
                matches!(
                    Shortcut::parse(text, "hide"),
                    Err(ChordError::NotAShortcut {
                        binding: "hide",
                        ..
                    })
                ),
                "{text}"
            );
        }
    }
}
