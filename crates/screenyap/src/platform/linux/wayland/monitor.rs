//! One monitor's surface, which shows the ink there and takes the pointer while a tool is in use.
//!
//! Positions are the compositor's logical coordinates, as in the `ScreenCast` portal, and the
//! buffers have the monitor's own pixels.

use color_eyre::eyre;
use smithay_client_toolkit::compositor::{CompositorState, FrameCallbackData, Region};
use smithay_client_toolkit::reexports::client::QueueHandle;
use smithay_client_toolkit::reexports::client::protocol::wl_output::WlOutput;
use smithay_client_toolkit::reexports::client::protocol::wl_shm::Format;
use smithay_client_toolkit::reexports::client::protocol::wl_surface::WlSurface;
use smithay_client_toolkit::reexports::protocols::wp::fractional_scale::v1::client::wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1;
use smithay_client_toolkit::reexports::protocols::wp::fractional_scale::v1::client::wp_fractional_scale_v1::WpFractionalScaleV1;
use smithay_client_toolkit::reexports::protocols::wp::viewporter::client::wp_viewport::WpViewport;
use smithay_client_toolkit::reexports::protocols::wp::viewporter::client::wp_viewporter::WpViewporter;
use smithay_client_toolkit::shell::WaylandSurface as _;
use smithay_client_toolkit::shell::wlr_layer::{
    Anchor, KeyboardInteractivity, Layer, LayerShell, LayerSurface,
};
use smithay_client_toolkit::shm::Shm;
use smithay_client_toolkit::shm::slot::{Buffer, SlotPool};
use tiny_skia::{Color, Pixmap, Transform};

use super::state::{ScaleOf, Silent, State};
use crate::geometry::{Point, Rect};
use crate::platform::linux::sketch::Sketch;

/// How dark the screen gets while an area is dragged out, as the opacity of black.
const DIM: u8 = 0x50;

/// What surfaces are made of.
pub(super) struct Shell {
    pub(super) queue: QueueHandle<State>,
    pub(super) compositor: CompositorState,
    pub(super) layers: LayerShell,
    pub(super) viewporter: WpViewporter,
    /// Without it a monitor's scale is a whole number.
    pub(super) fractional_scale: Option<WpFractionalScaleManagerV1>,
    pub(super) shm: Shm,
    /// The input region of a surface that leaves the pointer to the apps.
    pub(super) no_input: Region,
    /// One transparent pixel, which is stretched over a surface that shows nothing.
    pub(super) blank: Buffer,
}

/// A surface that covers one monitor, above every window and panel.
pub(super) struct Cover {
    surface: LayerSurface,
    /// Stretches a buffer over the monitor, whatever size the buffer has.
    viewport: WpViewport,
}

impl Cover {
    /// Asks for the surface, on the monitor the compositor chooses if there is no `output`.
    ///
    /// It leaves the pointer to the apps, and shows once the compositor has configured it.
    pub(super) fn new(shell: &Shell, output: Option<&WlOutput>) -> Self {
        let surface = shell.compositor.create_surface(&shell.queue);
        surface.set_input_region(Some(shell.no_input.wl_region()));
        let viewport = shell
            .viewporter
            .get_viewport(&surface, &shell.queue, Silent);
        let surface = shell.layers.create_layer_surface(
            &shell.queue,
            surface,
            Layer::Overlay,
            Some("screenyap"),
            output,
        );
        surface.set_anchor(Anchor::all());
        // Panels do not push the surface aside, so its coordinates are the monitor's.
        surface.set_exclusive_zone(-1);
        surface.set_keyboard_interactivity(KeyboardInteractivity::None);
        surface.commit();
        Self { surface, viewport }
    }

    pub(super) fn is(&self, surface: &WlSurface) -> bool {
        self.surface.wl_surface() == surface
    }

    /// Fits the surface to the size the compositor gave it.
    fn fit(&self, (width, height): (i32, i32)) {
        self.viewport.set_destination(width, height);
    }

    /// Fits the surface to its first size and shows it, transparent.
    pub(super) fn configure(&self, shell: &Shell, size: (i32, i32)) {
        self.fit(size);
        self.blank(shell);
    }

    /// Shows nothing at once, whatever the surface showed.
    fn blank(&self, shell: &Shell) {
        let surface = self.surface.wl_surface();
        surface.attach(Some(shell.blank.wl_buffer()), 0, 0);
        surface.damage_buffer(0, 0, 1, 1);
        surface.commit();
    }
}

impl Drop for Cover {
    fn drop(&mut self) {
        // It may not outlive its surface, which goes with the layer surface.
        self.viewport.destroy();
    }
}

/// A buffer of the ink, with where it is behind what the ink should show.
struct Canvas {
    pool: SlotPool,
    buffer: Buffer,
    stale: Vec<Rect>,
}

/// What the overlay shows on the desktop.
pub(super) struct Picture<'a> {
    pub(super) sketch: &'a Sketch,
    /// Whether the screen is dimmed below the sketch.
    pub(super) dimmed: bool,
}

impl Picture<'_> {
    /// The parts of `area` that show something.
    fn shown(&self, area: Rect) -> Vec<Rect> {
        if self.dimmed {
            vec![area]
        } else {
            self.sketch
                .shown()
                .filter_map(|shown| shown.intersect(&area))
                .collect()
        }
    }

    /// Paints what shows in `area` onto the transparent `pixmap`, whose pixels `to_pixels` leads
    /// to.
    fn paint(&self, area: Rect, pixmap: &mut Pixmap, to_pixels: Transform) {
        if self.dimmed {
            pixmap.fill(Color::from_rgba8(0, 0, 0, DIM));
        }
        self.sketch.paint(area, pixmap, to_pixels);
    }
}

/// One monitor with the overlay's surface on it.
pub(super) struct Monitor {
    pub(super) output: WlOutput,
    /// The monitor's place on the desktop.
    pub(super) bounds: Rect,
    /// Buffer pixels per logical pixel.
    scale: f64,
    ink: Cover,
    fractional_scale: Option<WpFractionalScaleV1>,
    /// The ink's logical size, once the compositor has configured it.
    size: Option<(i32, i32)>,
    canvases: Vec<Canvas>,
    /// What has to be painted again.
    damage: Vec<Rect>,
    /// Whether the compositor has yet to show the last picture; the next one waits for that, since
    /// motion arrives faster than it is worth painting.
    showing: bool,
    /// A surface without a content or a purpose of its own, there while the ink takes the pointer.
    ///
    /// Compositors look for what is under the pointer again when a surface comes or goes, and
    /// not when one starts to take the pointer, so without it a press right after the chord, with
    /// the pointer at rest, would go to the app.
    /// Sway looks before a new surface has its content, so the surface that comes cannot be the
    /// one that takes the pointer.
    nudge: Option<Cover>,
}

impl Monitor {
    pub(super) fn new(shell: &Shell, output: WlOutput, bounds: Rect, scale: f64) -> Self {
        let ink = Cover::new(shell, Some(&output));
        let surface = ink.surface.wl_surface();
        let fractional_scale = shell.fractional_scale.as_ref().map(|manager| {
            manager.get_fractional_scale(surface, &shell.queue, ScaleOf(surface.clone()))
        });
        Self {
            output,
            bounds,
            scale,
            ink,
            fractional_scale,
            size: None,
            canvases: Vec::new(),
            damage: Vec::new(),
            showing: false,
            nudge: None,
        }
    }

    pub(super) fn is_ink(&self, surface: &WlSurface) -> bool {
        self.ink.is(surface)
    }

    /// Takes the pointer from now on, or leaves it to the apps.
    pub(super) fn take_pointer(&mut self, shell: &Shell, takes: bool) {
        if takes == self.nudge.is_some() {
            return;
        }
        let surface = self.ink.surface.wl_surface();
        let nowhere = (!takes).then(|| shell.no_input.wl_region());
        surface.set_input_region(nowhere);
        surface.commit();
        self.nudge = takes.then(|| Cover::new(shell, Some(&self.output)));
    }

    /// Fits one of the monitor's surfaces, if `surface` is one, to the size the compositor gave it;
    /// says whether what the ink showed has to be painted again.
    pub(super) fn configure(
        &mut self,
        shell: &Shell,
        surface: &WlSurface,
        size: (i32, i32),
    ) -> bool {
        if let Some(nudge) = &self.nudge
            && nudge.is(surface)
        {
            nudge.configure(shell, size);
        }
        // Sway configures every layer surface whenever one appears.
        if !self.is_ink(surface) || self.size == Some(size) {
            return false;
        }
        self.size = Some(size);
        self.ink.fit(size);
        self.clear(shell);
        true
    }

    /// Moves to `bounds` on the desktop, with `scale` buffer pixels per logical pixel unless the
    /// compositor tells fractions; says whether what showed has to be painted again.
    pub(super) fn place(&mut self, shell: &Shell, bounds: Rect, scale: f64) -> bool {
        let scale = if self.fractional_scale.is_some() {
            self.scale
        } else {
            scale
        };
        if self.bounds == bounds && self.scale.total_cmp(&scale).is_eq() {
            return false;
        }
        self.bounds = bounds;
        self.set_scale(shell, scale);
        true
    }

    /// Paints with `scale` buffer pixels per logical pixel from now on; what the ink showed has to
    /// be painted again.
    pub(super) fn set_scale(&mut self, shell: &Shell, scale: f64) {
        self.scale = scale;
        self.clear(shell);
    }

    /// Shows nothing at once, and forgets what was painted.
    pub(super) fn clear(&mut self, shell: &Shell) {
        self.canvases.clear();
        self.damage.clear();
        self.showing = false;
        self.blank(shell);
    }

    pub(super) fn damage(&mut self, area: Rect) {
        self.damage.extend(area.intersect(&self.bounds));
    }

    /// Has everything that shows painted again.
    pub(super) fn damage_shown(&mut self, picture: &Picture<'_>) {
        self.damage.extend(picture.shown(self.bounds));
    }

    /// Shows nothing at once, until something is damaged again.
    pub(super) fn blank(&self, shell: &Shell) {
        if self.size.is_some() {
            self.ink.blank(shell);
        }
    }

    /// Whether the compositor has yet to show the last picture of where the pointer has `moved`.
    pub(super) fn has_yet_to_show(&self, moved: &[Point]) -> bool {
        self.showing && moved.last().is_some_and(|&at| self.bounds.contains(at))
    }

    /// Lets the next picture show, once the compositor has shown the last one or when it may not wait
    /// for that.
    pub(super) fn shown(&mut self) {
        self.showing = false;
    }

    /// Paints what is damaged, unless the compositor has yet to show the last picture.
    pub(super) fn repaint(&mut self, shell: &Shell, picture: &Picture<'_>) -> eyre::Result<()> {
        let Some((width, height)) = self.size else {
            return Ok(());
        };
        if self.damage.is_empty() || self.showing {
            return Ok(());
        }
        let size = PixelBounds {
            x: 0,
            y: 0,
            width: to_pixels(f64::from(width) * self.scale),
            height: to_pixels(f64::from(height) * self.scale),
        };
        let damage = std::mem::take(&mut self.damage);
        for canvas in &mut self.canvases {
            canvas.stale.extend_from_slice(&damage);
        }
        // The compositor may still read the buffers it was given last.
        let (mut free, busy): (Vec<_>, Vec<_>) = std::mem::take(&mut self.canvases)
            .into_iter()
            .partition(|canvas| !canvas.buffer.slot().has_active_buffers());
        let mut canvas = match free.pop() {
            Some(canvas) => canvas,
            None => Canvas::new(shell, &size, picture.shown(self.bounds))?,
        };
        let origin = Point {
            x: self.bounds.x,
            y: self.bounds.y,
        };
        for stale in std::mem::take(&mut canvas.stale) {
            canvas.paint(&size, stale, origin, self.scale, picture);
        }
        let surface = self.ink.surface.wl_surface();
        for damaged in damage {
            if let Some(area) = PixelBounds::covering(damaged, origin, self.scale, &size) {
                surface.damage_buffer(area.x, area.y, area.width, area.height);
            }
        }
        canvas.buffer.attach_to(surface)?;
        // Another free buffer goes, since it would only fall further behind.
        self.canvases = busy;
        self.canvases.push(canvas);
        surface.frame(&shell.queue, FrameCallbackData(surface.clone()));
        surface.commit();
        self.showing = true;
        Ok(())
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        if let Some(fractional_scale) = &self.fractional_scale {
            fractional_scale.destroy();
        }
    }
}

impl Canvas {
    /// A transparent buffer, in which `shown` is still to be painted.
    fn new(shell: &Shell, size: &PixelBounds, shown: Vec<Rect>) -> eyre::Result<Self> {
        let stride = size.width * 4;
        let length = usize::try_from(i64::from(stride) * i64::from(size.height))?;
        let mut pool = SlotPool::new(length, &shell.shm)?;
        let (buffer, _) = pool.create_buffer(size.width, size.height, stride, Format::Argb8888)?;
        Ok(Self {
            pool,
            buffer,
            stale: shown,
        })
    }

    /// Paints `area` of the desktop again from nothing.
    fn paint(
        &mut self,
        size: &PixelBounds,
        area: Rect,
        origin: Point,
        scale: f64,
        picture: &Picture<'_>,
    ) {
        let Some(area) = PixelBounds::covering(area, origin, scale, size) else {
            return;
        };
        let Some(mut pixmap) = Pixmap::new(area.width.unsigned_abs(), area.height.unsigned_abs())
        else {
            return;
        };
        let painted = Rect {
            x: origin.x + f64::from(area.x) / scale,
            y: origin.y + f64::from(area.y) / scale,
            width: f64::from(area.width) / scale,
            height: f64::from(area.height) / scale,
        };
        #[expect(
            clippy::cast_possible_truncation,
            reason = "screen coordinates are far inside f32's exact integer range"
        )]
        let to_pixels = Transform::from_row(
            scale as f32,
            0.0,
            0.0,
            scale as f32,
            (-painted.x * scale) as f32,
            (-painted.y * scale) as f32,
        );
        picture.paint(painted, &mut pixmap, to_pixels);
        let Some(pixels) = self.buffer.canvas(&mut self.pool) else {
            return;
        };
        let row_bytes = |pixels: i32| usize::try_from(pixels).unwrap_or(0) * 4;
        let rows = pixels
            .chunks_exact_mut(row_bytes(size.width))
            .skip(usize::try_from(area.y).unwrap_or(0));
        let left = row_bytes(area.x);
        let width = row_bytes(area.width);
        for (row, painted) in rows.zip(pixmap.data().chunks_exact(width)) {
            let Some(row) = row.get_mut(left..left + width) else {
                return;
            };
            // tiny-skia has premultiplied RGBA; the buffer takes premultiplied BGRA.
            let (to, _) = row.as_chunks_mut::<4>();
            let (from, _) = painted.as_chunks::<4>();
            for (to, [red, green, blue, alpha]) in to.iter_mut().zip(from) {
                *to = [*blue, *green, *red, *alpha];
            }
        }
    }
}

/// An area of a buffer, in its pixels.
#[derive(Debug, PartialEq, Eq)]
struct PixelBounds {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
}

impl PixelBounds {
    /// The whole pixels covering `area` in a buffer of `size` whose top left corner is at `origin`,
    /// or `None` when it has none of them.
    fn covering(area: Rect, origin: Point, scale: f64, size: &Self) -> Option<Self> {
        let left = to_pixels(((area.x - origin.x) * scale).floor()).max(0);
        let top = to_pixels(((area.y - origin.y) * scale).floor()).max(0);
        let right = to_pixels(((area.x + area.width - origin.x) * scale).ceil()).min(size.width);
        let bottom = to_pixels(((area.y + area.height - origin.y) * scale).ceil()).min(size.height);
        (left < right && top < bottom).then_some(Self {
            x: left,
            y: top,
            width: right - left,
            height: bottom - top,
        })
    }
}

/// The nearest whole pixel.
fn to_pixels(length: f64) -> i32 {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "screen coordinates are far inside i32's range"
    )]
    let pixels = length.round() as i32;
    pixels
}

#[cfg(test)]
mod tests {
    use super::*;

    /// At a fractional scale an area covers every pixel it touches, and none outside the monitor.
    #[test]
    fn an_area_covers_the_pixels_it_touches() {
        let size = PixelBounds {
            x: 0,
            y: 0,
            width: 2560,
            height: 1440,
        };
        let origin = Point { x: 1920.0, y: 0.0 };
        let covering = |x, y, width, height| {
            let area = Rect {
                x,
                y,
                width,
                height,
            };
            PixelBounds::covering(area, origin, 1.5, &size)
        };
        let bounds = |x, y, width, height| {
            Some(PixelBounds {
                x,
                y,
                width,
                height,
            })
        };
        assert_eq!(covering(1921.0, 1.0, 1.0, 2.0), bounds(1, 1, 2, 4));
        assert_eq!(covering(1900.0, -5.0, 30.0, 10.0), bounds(0, 0, 15, 8));
        assert_eq!(covering(1000.0, 0.0, 900.0, 100.0), None);
    }
}
