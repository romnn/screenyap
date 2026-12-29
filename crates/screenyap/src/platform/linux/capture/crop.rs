//! Where the recorded area lies in the screen stream's pixels, and which monitor that is.

use crate::geometry::Rect;
use crate::platform::MAX_LONG_EDGE;
use crate::platform::placement::Placement;
use crate::video::{VideoMapping, VideoSize};

/// A source's size in pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PixelSize {
    pub(super) width: u32,
    pub(super) height: u32,
}

/// The crop, in source pixels from each edge, and where the result lands in the video.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct CropPlan {
    pub(super) left: i32,
    pub(super) right: i32,
    pub(super) top: i32,
    pub(super) bottom: i32,
    pub(super) mapping: VideoMapping,
}

impl CropPlan {
    /// Plans cropping a monitor stream of `pixels` to `region`, both of which are in desktop
    /// coordinates, and scaling it to the video size.
    pub(super) fn new(monitor: Rect, region: Rect, pixels: PixelSize) -> Self {
        let scale_x = f64::from(pixels.width) / monitor.width;
        let scale_y = f64::from(pixels.height) / monitor.height;
        let to_pixels = |logical: f64, scale: f64, limit: u32| {
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "the value is clamped to the source's pixel range first"
            )]
            let pixel = (logical * scale).round().clamp(0.0, f64::from(limit)) as u32;
            pixel
        };
        let left = to_pixels(region.x - monitor.x, scale_x, pixels.width);
        let top = to_pixels(region.y - monitor.y, scale_y, pixels.height);
        let right_edge =
            to_pixels(region.x + region.width - monitor.x, scale_x, pixels.width).max(left + 2);
        let bottom_edge =
            to_pixels(region.y + region.height - monitor.y, scale_y, pixels.height).max(top + 2);
        let cropped_width = right_edge - left;
        let cropped_height = bottom_edge - top;
        let edge = |pixels: u32| i32::try_from(pixels).unwrap_or(i32::MAX);
        Self {
            left: edge(left),
            right: edge(pixels.width.saturating_sub(right_edge)),
            top: edge(top),
            bottom: edge(pixels.height.saturating_sub(bottom_edge)),
            mapping: VideoMapping {
                // The source is the cropped pixels taken back to desktop coordinates, so the
                // mapping matches the rounded crop exactly.
                source: Rect {
                    x: monitor.x + f64::from(left) / scale_x,
                    y: monitor.y + f64::from(top) / scale_y,
                    width: f64::from(cropped_width) / scale_x,
                    height: f64::from(cropped_height) / scale_y,
                },
                video: VideoSize::fit(cropped_width, cropped_height, MAX_LONG_EDGE),
            },
        }
    }
}

/// The place of `placement` on the same monitor in the compositor's `logical` coordinates.
pub(super) fn in_logical(placement: Placement, logical: Rect) -> Placement {
    let Placement { monitor, region } = placement;
    // A logical size is rounded to whole pixels, so the two can differ a little.
    let (scale_x, scale_y) = (
        monitor.width / logical.width,
        monitor.height / logical.height,
    );
    Placement {
        monitor: logical,
        region: Rect {
            x: logical.x + (region.x - monitor.x) / scale_x,
            y: logical.y + (region.y - monitor.y) / scale_y,
            width: region.width / scale_x,
            height: region.height / scale_y,
        },
    }
}

/// Finds the overlay monitor showing the portal's `logical` monitor.
///
/// The X screen is the compositor's logical layout scaled by one factor, which is one under X11
/// and the monitor scale under XWayland with native scaling, so the match is the monitor whose
/// position and size are `logical` times the same factor.
pub(in crate::platform::linux) fn matching_monitor(
    logical: Rect,
    monitors: &[Rect],
) -> Option<Rect> {
    const TOLERANCE: f64 = 2.0;
    monitors.iter().copied().find(|monitor| {
        let scale = monitor.width / logical.width;
        (monitor.height - logical.height * scale).abs() <= TOLERANCE
            && (monitor.x - logical.x * scale).abs() <= TOLERANCE
            && (monitor.y - logical.y * scale).abs() <= TOLERANCE
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_shared_monitor_on_a_scaled_x_screen() {
        // XWayland with native scaling: a 5K monitor at 1.5 is 3413×1920 logical and 5120×2880
        // on the X screen, and a second monitor at scale one sits to its right.
        let monitors = [
            Rect {
                x: 0.0,
                y: 0.0,
                width: 5120.0,
                height: 2880.0,
            },
            Rect {
                x: 5120.0,
                y: 0.0,
                width: 2880.0,
                height: 1620.0,
            },
        ];
        let logical = |x: f64, width: f64, height: f64| Rect {
            x,
            y: 0.0,
            width,
            height,
        };
        assert_eq!(
            matching_monitor(logical(0.0, 3413.0, 1920.0), &monitors),
            Some(monitors[0])
        );
        assert_eq!(
            matching_monitor(logical(3413.0, 1920.0, 1080.0), &monitors),
            Some(monitors[1])
        );

        // A monitor the X screen does not show has no match.
        assert_eq!(
            matching_monitor(logical(0.0, 1280.0, 1024.0), &monitors),
            None
        );
    }

    #[test]
    fn crops_a_window_on_a_fractionally_scaled_monitor() {
        // A 5K monitor at 1.5× is 3413×1920 logical; the window sits at (100, 200).
        let monitor = Rect {
            x: 0.0,
            y: 0.0,
            width: 3413.0,
            height: 1920.0,
        };
        let window = Rect {
            x: 100.0,
            y: 200.0,
            width: 1600.0,
            height: 1000.0,
        };
        let plan = CropPlan::new(
            monitor,
            window,
            PixelSize {
                width: 5120,
                height: 2880,
            },
        );

        // The crop covers the window's pixels: 150 px from the left, 2400 px wide.
        assert_eq!((plan.left, plan.top), (150, 300));
        assert_eq!(plan.right, 5120 - 150 - 2400);
        assert_eq!(plan.bottom, 2880 - 300 - 1500);

        // 2400×1500 fits within 2560, so it is recorded at its pixel size.
        assert_eq!(
            plan.mapping.video,
            VideoSize {
                width: 2400,
                height: 1500
            }
        );
        let center = plan.mapping.to_video(window.center());
        assert!((center.x - 1200.0).abs() < 1.0 && (center.y - 750.0).abs() < 1.0);
    }

    #[test]
    fn a_full_screen_capture_crops_nothing_and_scales_down() {
        let monitor = Rect {
            x: 0.0,
            y: 0.0,
            width: 3413.0,
            height: 1920.0,
        };
        let plan = CropPlan::new(
            monitor,
            monitor,
            PixelSize {
                width: 5120,
                height: 2880,
            },
        );
        assert_eq!((plan.left, plan.right, plan.top, plan.bottom), (0, 0, 0, 0));
        assert_eq!(
            plan.mapping.video,
            VideoSize {
                width: 2560,
                height: 1440
            }
        );
    }

    /// A place in the X screen's pixels, on a second monitor at 1.5, in logical coordinates.
    #[test]
    fn a_place_keeps_its_part_of_the_monitor_in_logical_coordinates() {
        let rect = |x, y, width, height| Rect {
            x,
            y,
            width,
            height,
        };
        let on_x = Placement {
            monitor: rect(3840.0, 300.0, 2880.0, 1620.0),
            region: rect(3990.0, 600.0, 1500.0, 900.0),
        };
        let monitor = rect(2560.0, 200.0, 1920.0, 1080.0);
        let logical = in_logical(on_x, monitor);
        assert_eq!(logical.monitor, monitor);
        assert_eq!(logical.region, rect(2660.0, 400.0, 1000.0, 600.0));
    }
}
