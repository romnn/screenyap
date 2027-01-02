//! What the overlays written in Rust share of the recording pill: its measures, its colors and how
//! it writes the time.

use std::time::Duration;

/// The capsule's size and spacing, in logical pixels.
pub const HEIGHT: f64 = 40.0;
pub const PADDING: f64 = 16.0;
pub const DOT: f64 = 14.0;
pub const GAP: f64 = 10.0;
pub const TEXT_SIZE: f64 = 20.0;
/// How far the capsule sits above the recorded area's bottom edge.
pub const MARGIN: f64 = 24.0;

/// The capsule, a near-black with a little transparency.
pub const FILL: [u8; 4] = [28, 28, 30, 230];
/// A faint edge, so the capsule stays visible on a dark screen.
pub const EDGE: [u8; 4] = [255, 255, 255, 36];
/// The dot: a warm red with no blue, unlike the ink's pink.
pub const DOT_COLOR: [u8; 4] = [255, 56, 0, 255];
pub const TEXT_COLOR: [u8; 4] = [242, 242, 247, 255];

/// The widest time below ten hours.
pub const WIDEST: &str = "0:00:00";

/// `elapsed` as `M:SS`, or `H:MM:SS` from an hour on.
pub fn label(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_label_counts_minutes_and_then_hours() {
        assert_eq!(label(Duration::from_secs(0)), "0:00");
        assert_eq!(label(Duration::from_secs(42)), "0:42");
        assert_eq!(label(Duration::from_secs(605)), "10:05");
        assert_eq!(label(Duration::from_secs(3725)), "1:02:05");
    }
}
