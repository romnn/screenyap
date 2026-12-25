//! One output's surfaces: the ink, which shows what the overlay draws there and never takes input,
//! and the catch, a transparent surface above it that takes the pointer while it exists.
//!
//! Positions are the compositor's logical coordinates, as in the `ScreenCast` portal, and the ink's
//! buffers have the output's own pixels.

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
use tiny_skia::{Pixmap, Transform};

use super::state::{ScaleOf, Silent, State};
use crate::geometry::{Point, Rect};

/// What surfaces are made of.
pub(super) struct Shell {
    pub(super) queue: QueueHandle<State>,
    pub(super) compositor: CompositorState,
    pub(super) layers: LayerShell,
    pub(super) viewporter: WpViewporter,
    /// Without it an output's scale is a whole number.
    pub(super) fractional_scale: Option<WpFractionalScaleManagerV1>,
    pub(super) shm: Shm,
    /// The input region of a surface that never takes input.
    pub(super) no_input: Region,
    /// One transparent pixel, which is stretched over a surface that shows nothing.
    pub(super) blank: Buffer,
}

/// A surface that covers one output, above every window and panel.
struct Cover {
    surface: LayerSurface,
    /// Stretches a buffer over the output, whatever size the buffer has.
    viewport: WpViewport,
}

impl Cover {
    /// Asks for the surface; it shows once the compositor has configured it.
    fn new(shell: &Shell, output: &WlOutput, takes_input: bool) -> Self {
        let surface = shell.compositor.create_surface(&shell.queue);
        if !takes_input {
            surface.set_input_region(Some(shell.no_input.wl_region()));
        }
        let viewport = shell
            .viewporter
            .get_viewport(&surface, &shell.queue, Silent);
        let surface = shell.layers.create_layer_surface(
            &shell.queue,
            surface,
            Layer::Overlay,
            Some("screenyap"),
            Some(output),
        );
        surface.set_anchor(Anchor::all());
        // Panels do not push the surface aside, so its coordinates are the output's.
        surface.set_exclusive_zone(-1);
        surface.set_keyboard_interactivity(KeyboardInteractivity::None);
        surface.commit();
        Self { surface, viewport }
    }

    /// Fits the surface to the size the compositor gave it and shows it, transparent.
    fn configure(&self, shell: &Shell, (width, height): (i32, i32)) {
        self.viewport.set_destination(width, height);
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

/// One output with the overlay's surfaces on it.
pub(super) struct Output {
    pub(super) output: WlOutput,
    /// The output's place on the desktop.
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
    catch: Option<Cover>,
}

impl Output {
    pub(super) fn new(shell: &Shell, output: WlOutput, bounds: Rect, scale: f64) -> Self {
        let ink = Cover::new(shell, &output, false);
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
            catch: None,
        }
    }

    pub(super) fn is_ink(&self, surface: &WlSurface) -> bool {
        self.ink.surface.wl_surface() == surface
    }

    pub(super) fn is_catch(&self, surface: &WlSurface) -> bool {
        self.catch
            .as_ref()
            .is_some_and(|catch| catch.surface.wl_surface() == surface)
    }

    /// Takes the pointer or gives it back to the apps.
    ///
    /// The compositor looks for what is under the pointer when a surface comes or goes, so the
    /// first press after the chord draws even with the pointer at rest.
    pub(super) fn set_catch(&mut self, shell: &Shell, takes_pointer: bool) {
        match (&self.catch, takes_pointer) {
            (None, true) => self.catch = Some(Cover::new(shell, &self.output, true)),
            (Some(_), false) => self.catch = None,
            _ => {}
        }
    }

    /// Shows the surface the compositor has given `size` to; what the ink showed has to be painted
    /// again.
    pub(super) fn configure(&mut self, shell: &Shell, surface: &WlSurface, size: (i32, i32)) {
        if self.is_ink(surface) {
            self.ink.configure(shell, size);
            self.size = Some(size);
            self.canvases.clear();
        } else if let Some(catch) = &self.catch
            && self.is_catch(surface)
        {
            catch.configure(shell, size);
        }
    }

    /// Paints with `scale` buffer pixels per logical pixel from now on; what the ink showed has to
    /// be painted again.
    pub(super) fn set_scale(&mut self, scale: f64) {
        self.scale = scale;
        self.canvases.clear();
    }

    pub(super) fn damage(&mut self, area: Rect) {
        self.damage.extend(area.intersect(&self.bounds));
    }

    /// Has everything that was painted removed.
    pub(super) fn clear(&mut self) {
        if !self.canvases.is_empty() {
            self.damage = vec![self.bounds];
        }
    }

    /// Shows nothing at once, until something is damaged again.
    pub(super) fn blank(&self, shell: &Shell) {
        if self.size.is_some() {
            self.ink.blank(shell);
        }
    }

    /// Lets the next picture show, once the compositor has shown the last one or when it may not wait
    /// for that.
    pub(super) fn shown(&mut self) {
        self.showing = false;
    }

    /// Paints what is damaged with `paint`, which paints an area onto a transparent bitmap, unless
    /// the compositor has yet to show the last picture.
    pub(super) fn repaint(
        &mut self,
        shell: &Shell,
        paint: impl Fn(Rect, &mut Pixmap, Transform),
    ) -> eyre::Result<()> {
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
        let free = self
            .canvases
            .iter_mut()
            .position(|canvas| canvas.buffer.canvas(&mut canvas.pool).is_some());
        let free = match free {
            Some(free) => free,
            None => {
                self.canvases.push(Canvas::new(shell, &size, self.bounds)?);
                self.canvases.len() - 1
            }
        };
        let Some(canvas) = self.canvases.get_mut(free) else {
            return Ok(());
        };
        let origin = Point {
            x: self.bounds.x,
            y: self.bounds.y,
        };
        for stale in std::mem::take(&mut canvas.stale) {
            canvas.paint(&size, stale, origin, self.scale, &paint);
        }
        let surface = self.ink.surface.wl_surface();
        for damaged in damage {
            if let Some(area) = PixelBounds::covering(damaged, origin, self.scale, &size) {
                surface.damage_buffer(area.x, area.y, area.width, area.height);
            }
        }
        canvas.buffer.attach_to(surface)?;
        surface.frame(&shell.queue, FrameCallbackData(surface.clone()));
        surface.commit();
        self.showing = true;
        Ok(())
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        if let Some(fractional_scale) = &self.fractional_scale {
            fractional_scale.destroy();
        }
    }
}

impl Canvas {
    fn new(shell: &Shell, size: &PixelBounds, bounds: Rect) -> eyre::Result<Self> {
        let stride = size.width * 4;
        let length = usize::try_from(i64::from(stride) * i64::from(size.height))?;
        let mut pool = SlotPool::new(length, &shell.shm)?;
        let (buffer, _) = pool.create_buffer(size.width, size.height, stride, Format::Argb8888)?;
        Ok(Self {
            pool,
            buffer,
            stale: vec![bounds],
        })
    }

    /// Paints `area` of the desktop again from nothing.
    fn paint(
        &mut self,
        size: &PixelBounds,
        area: Rect,
        origin: Point,
        scale: f64,
        paint: impl Fn(Rect, &mut Pixmap, Transform),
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
        paint(painted, &mut pixmap, to_pixels);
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
