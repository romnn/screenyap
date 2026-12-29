//! What tells GNOME's monitors apart, which Mutter says and the extension does not.

use std::collections::HashMap;

use zbus::OwnedVariant;

use crate::geometry::Point;

/// The hardware of a monitor that tells neither its maker nor its model and serial number.
const UNKNOWN: &str = "unknown:unknown:unknown";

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
    let hardware = |(_, maker, model, serial): &Monitor| format!("{maker}:{model}:{serial}");
    let all: Vec<String> = logical
        .iter()
        .flat_map(|(_, _, _, _, _, monitors, _)| monitors.iter().map(hardware))
        .collect();
    logical
        .iter()
        .filter_map(|(x, y, _, _, _, monitors, _)| {
            // Nothing says which of the monitors that mirror each other was shared.
            let [monitor] = monitors.as_slice() else {
                return None;
            };
            let (connector, ..) = monitor;
            let id = hardware(monitor);
            let alike = all.iter().filter(|other| **other == id).count();
            Some(Identified {
                corner: Point {
                    x: f64::from(*x),
                    y: f64::from(*y),
                },
                id: if id == UNKNOWN || alike > 1 {
                    connector.clone()
                } else {
                    id
                },
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const PANEL: [&str; 3] = ["A", "Panel", "1"];
    const DESK: [&str; 3] = ["B", "Desk 27", "7"];

    /// A part of the desktop at `x`, with the monitors that show it.
    fn at(x: i32, monitors: &[(&str, [&str; 3])]) -> LogicalMonitor {
        let monitors = monitors.iter().map(|(connector, hardware)| {
            let [maker, model, serial] = hardware.map(str::to_owned);
            ((*connector).to_owned(), maker, model, serial)
        });
        (x, 0, 1.0, 0, false, monitors.collect(), Properties::new())
    }

    fn ids(logical: &[LogicalMonitor]) -> Vec<String> {
        identify(logical)
            .into_iter()
            .map(|monitor| monitor.id)
            .collect()
    }

    #[test]
    fn a_monitor_is_the_same_on_another_connector() {
        let before = [at(0, &[("eDP-1", PANEL)]), at(1920, &[("DP-1", DESK)])];
        assert_eq!(ids(&before), ["A:Panel:1", "B:Desk 27:7"]);
        let after = [at(0, &[("DP-5", DESK)]), at(2560, &[("eDP-1", PANEL)])];
        assert_eq!(ids(&after), ["B:Desk 27:7", "A:Panel:1"]);
        let corners = identify(&after).into_iter().map(|monitor| monitor.corner.x);
        assert_eq!(corners.collect::<Vec<_>>(), [0.0, 2560.0]);
    }

    #[test]
    fn monitors_that_say_the_same_or_nothing_are_told_apart_by_their_connectors() {
        let same = [at(0, &[("DP-1", DESK)]), at(1920, &[("DP-2", DESK)])];
        assert_eq!(ids(&same), ["DP-1", "DP-2"]);
        assert_eq!(ids(&[at(0, &[("HDMI-1", ["unknown"; 3])])]), ["HDMI-1"]);
        let mirrored = [at(0, &[("eDP-1", PANEL), ("DP-1", DESK)])];
        assert_eq!(ids(&mirrored), Vec::<String>::new());
    }
}
