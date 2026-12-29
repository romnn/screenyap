//! What tells GNOME's monitors apart, which Mutter says and the extension does not.

use std::collections::HashMap;

use zbus::OwnedVariant;

use crate::geometry::Point;

/// What Mutter says when a monitor does not tell its maker, model or serial number.
const UNKNOWN: &str = "unknown";

/// A monitor's connector, maker, model and serial number.
type Monitor = (String, String, String, String);
/// Its name, width, height, refresh rate, preferred scale, possible scales and properties.
type Mode = (String, i32, i32, f64, f64, Vec<f64>, Properties);
/// A part of the desktop: its corner, scale, transform, whether it is the primary one, the monitors
/// that show it, and its properties.
type LogicalMonitor = (i32, i32, f64, u32, bool, Vec<Monitor>, Properties);
type Properties = HashMap<String, OwnedVariant>;

#[zbus::proxy(
    interface = "org.gnome.Mutter.DisplayConfig",
    default_service = "org.gnome.Mutter.DisplayConfig",
    default_path = "/org/gnome/Mutter/DisplayConfig"
)]
trait DisplayConfig {
    fn get_current_state(
        &self,
    ) -> zbus::Result<(
        u32,
        Vec<(Monitor, Vec<Mode>, Properties)>,
        Vec<LogicalMonitor>,
        Properties,
    )>;
}

/// A monitor's corner on the desktop, and what tells it from the others.
#[derive(Debug, PartialEq)]
pub(super) struct Identified {
    pub(super) corner: Point,
    pub(super) id: String,
}

pub(super) async fn monitors(connection: &zbus::Connection) -> zbus::Result<Vec<Identified>> {
    let displays = DisplayConfigProxy::new(connection).await?;
    let (_, _, logical, _) = displays.get_current_state().await?;
    Ok(identify(&logical))
}

/// Tells the monitors apart as GNOME's portal does, by maker, model and serial number, which also
/// hold on another connector; the connector tells those apart that say nothing or the same.
fn identify(logical: &[LogicalMonitor]) -> Vec<Identified> {
    let itself = |(_, vendor, product, serial): &Monitor| format!("{vendor} {product} {serial}");
    let nameless = [UNKNOWN; 3].join(" ");
    let all: Vec<String> = logical
        .iter()
        .flat_map(|(_, _, _, _, _, monitors, _)| monitors.iter().map(itself))
        .collect();
    logical
        .iter()
        .filter_map(|(x, y, _, _, _, monitors, _)| {
            // Nothing says which of the monitors that mirror each other was shared.
            let [monitor] = monitors.as_slice() else {
                return None;
            };
            let (connector, ..) = monitor;
            let id = itself(monitor);
            let unique = id != nameless && all.iter().filter(|other| **other == id).count() == 1;
            Some(Identified {
                corner: Point {
                    x: f64::from(*x),
                    y: f64::from(*y),
                },
                id: if unique { id } else { connector.clone() },
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(x: i32, monitors: &[(&str, &str)]) -> LogicalMonitor {
        let monitors = monitors.iter().map(|(connector, itself)| {
            let mut parts = itself.split(' ').map(str::to_owned);
            let mut part = || parts.next().unwrap_or_default();
            ((*connector).to_owned(), part(), part(), part())
        });
        (x, 0, 1.0, 0, false, monitors.collect(), Properties::new())
    }

    fn ids(logical: &[LogicalMonitor]) -> Vec<(f64, String)> {
        identify(logical)
            .into_iter()
            .map(|Identified { corner, id }| (corner.x, id))
            .collect()
    }

    #[test]
    fn a_monitor_is_the_same_on_another_connector() {
        let before = ids(&[
            at(0, &[("eDP-1", "A Panel 1")]),
            at(1920, &[("DP-1", "B Desk 7")]),
        ]);
        let after = ids(&[
            at(0, &[("DP-5", "B Desk 7")]),
            at(2560, &[("eDP-1", "A Panel 1")]),
        ]);
        assert_eq!(
            before,
            [
                (0.0, "A Panel 1".to_owned()),
                (1920.0, "B Desk 7".to_owned())
            ]
        );
        assert_eq!(
            after,
            [
                (0.0, "B Desk 7".to_owned()),
                (2560.0, "A Panel 1".to_owned())
            ]
        );
    }

    #[test]
    fn monitors_that_say_the_same_or_nothing_are_told_apart_by_their_connectors() {
        let same = [
            at(0, &[("DP-1", "B Desk 0")]),
            at(1920, &[("DP-2", "B Desk 0")]),
        ];
        assert_eq!(
            ids(&same),
            [(0.0, "DP-1".to_owned()), (1920.0, "DP-2".to_owned())]
        );
        let nothing = [at(0, &[("HDMI-1", "unknown unknown unknown")])];
        assert_eq!(ids(&nothing), [(0.0, "HDMI-1".to_owned())]);
        let mirrored = [at(0, &[("eDP-1", "A Panel 1"), ("DP-1", "B Desk 7")])];
        assert_eq!(ids(&mirrored), []);
    }
}
