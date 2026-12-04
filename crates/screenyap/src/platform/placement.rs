//! Where a recording lies on the desktop's monitors.

use color_eyre::eyre;

use crate::geometry::{Point, Rect};

/// Where a recording lies: its monitor and the part of it to record, both in desktop
/// coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Placement {
    pub monitor: Rect,
    pub region: Rect,
}

/// Places a recording on one of the desktop's `monitors`: the one holding the most of `region`,
/// or for the whole screen the one under the pointer; a recording covers one monitor.
pub fn place_on_monitors(
    monitors: &[Rect],
    pointer: Point,
    region: Option<Rect>,
) -> eyre::Result<Placement> {
    let overlap = |monitor: &Rect| {
        region
            .and_then(|region| region.intersect(monitor))
            .map_or(0.0, |shared| shared.width * shared.height)
    };
    let monitor = match region {
        Some(_) => monitors
            .iter()
            .max_by(|a, b| overlap(a).total_cmp(&overlap(b)))
            .filter(|monitor| overlap(monitor) > 0.0)
            .ok_or_else(|| eyre::eyre!("the area to record is on no monitor"))?,
        None => monitors
            .iter()
            .find(|monitor| monitor.contains(pointer))
            .or_else(|| monitors.first())
            .ok_or_else(|| eyre::eyre!("the desktop has no monitors"))?,
    };
    let region = region
        .and_then(|region| region.intersect(monitor))
        .unwrap_or(*monitor);
    // X11's `ximagesrc` reads a last column or row of 0 as the far edge of the screen.
    eyre::ensure!(
        region.width >= 2.0 && region.height >= 2.0,
        "the area to record is less than two pixels wide or high on its monitor"
    );
    Ok(Placement {
        monitor: *monitor,
        region,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEFT: Rect = Rect {
        x: 0.0,
        y: 0.0,
        width: 1920.0,
        height: 1080.0,
    };
    const RIGHT: Rect = Rect {
        x: 1920.0,
        y: 0.0,
        width: 2560.0,
        height: 1440.0,
    };

    #[test]
    fn a_screen_recording_takes_the_monitor_under_the_pointer() -> eyre::Result<()> {
        let placement = place_on_monitors(&[LEFT, RIGHT], Point { x: 2000.0, y: 10.0 }, None)?;
        assert_eq!((placement.monitor, placement.region), (RIGHT, RIGHT));
        Ok(())
    }

    #[test]
    fn an_area_across_monitors_is_cut_to_the_one_holding_most_of_it() -> eyre::Result<()> {
        // 120 pixels of the area are on the left monitor and 400 on the right one.
        let area = Rect {
            x: 1800.0,
            y: 100.0,
            width: 520.0,
            height: 300.0,
        };
        let placement = place_on_monitors(&[LEFT, RIGHT], Point { x: 0.0, y: 0.0 }, Some(area))?;
        assert_eq!(placement.monitor, RIGHT);
        assert_eq!(
            placement.region,
            Rect {
                x: 1920.0,
                y: 100.0,
                width: 400.0,
                height: 300.0
            }
        );
        Ok(())
    }

    #[test]
    fn a_window_clipped_to_a_pixel_cannot_be_recorded() {
        // A window almost entirely left of the screen keeps one column on it.
        let window = Rect {
            x: -799.0,
            y: 100.0,
            width: 800.0,
            height: 500.0,
        };
        assert!(place_on_monitors(&[LEFT, RIGHT], Point { x: 0.0, y: 0.0 }, Some(window)).is_err());
    }

    #[test]
    fn an_area_on_no_monitor_cannot_be_recorded() {
        let area = Rect {
            x: 5000.0,
            y: 0.0,
            width: 100.0,
            height: 100.0,
        };
        assert!(place_on_monitors(&[LEFT, RIGHT], Point { x: 0.0, y: 0.0 }, Some(area)).is_err());
    }
}
