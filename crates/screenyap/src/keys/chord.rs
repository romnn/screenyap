//! Key chords as the configuration writes them, such as `Super+Alt+R` or `RightCtrl`.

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

/// A key combination from the configuration, such as `Super+Alt+R` or `Ctrl+Shift`.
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
    #[error("chord {chord:?} for {binding} must be modifiers only, such as \"Ctrl+Shift\"")]
    NotModifiersOnly {
        chord: String,
        binding: &'static str,
    },
    #[error("chord {chord:?} for {binding} needs a non-modifier key, such as \"Super+Alt+R\"")]
    NoKey {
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

    pub(super) fn require_key(self, binding: &'static str) -> Result<Self, ChordError> {
        if self.key.is_none() {
            return Err(ChordError::NoKey {
                chord: self.text,
                binding,
            });
        }
        Ok(self)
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
}
