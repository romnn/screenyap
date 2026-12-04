//! Formatting helpers for building documents in a [`String`].

use std::fmt;
use std::time::Duration;

/// Gives [`String`] a `write_fmt` that cannot fail, so `write!` into a string stands alone.
///
/// Import it in place of [`std::fmt::Write`].
pub trait WriteString {
    /// Appends formatted text.
    fn write_fmt(&mut self, arguments: fmt::Arguments<'_>);
}

impl WriteString for String {
    fn write_fmt(&mut self, arguments: fmt::Arguments<'_>) {
        self.push_str(&fmt::format(arguments));
    }
}

/// Formats a time on the recording clock as `HH:MM:SS.mmm`.
#[must_use]
pub fn clock(time: Duration) -> String {
    let millis = time.as_millis();
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        millis / 3_600_000,
        millis / 60_000 % 60,
        millis / 1000 % 60,
        millis % 1000
    )
}

/// Formats a time on the recording clock as seconds with millisecond precision, as ffmpeg's
/// `-ss` takes it.
#[must_use]
pub fn seconds(time: Duration) -> String {
    format!("{}.{:03}", time.as_secs(), time.subsec_millis())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_recording_clock_times() {
        assert_eq!(clock(Duration::from_millis(3_723_045)), "01:02:03.045");
        assert_eq!(seconds(Duration::from_millis(12_400)), "12.400");
    }
}
