//! The X server's screen, read at the video's size.
//!
//! The X server shrinks the recorded area on the GPU before it is copied, so a frame of a large
//! screen costs the server, which also draws the desktop, and the copy no more than the video's
//! own pixels.
//! One thread per capture owns its X connection and pushes the frames into the pipeline.
//! It reads the screen between two repaints ([`super::repaints`]).

use std::fs::File;
use std::os::unix::fs::FileExt as _;
use std::sync::Arc;
use std::time::Instant;

use color_eyre::eyre::{self, OptionExt as _, WrapErr as _};
use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use tokio::sync::watch;
use x11rb::connection::Connection as _;
use x11rb::cookie::Cookie;
use x11rb::protocol::render::{
    ConnectionExt as _, CreatePictureAux, PictOp, PictType, Pictformat, Picture, Transform,
};
use x11rb::protocol::shm::{ConnectionExt as _, Seg};
use x11rb::protocol::xfixes::{ConnectionExt as _, GetCursorImageReply};
use x11rb::protocol::xproto::{
    ConnectionExt as _, CreateGCAux, Drawable, Gcontext, ImageFormat, Pixmap, SubwindowMode, Window,
};
use x11rb::rust_connection::RustConnection;

use super::repaints::Repaints;
use crate::geometry::Rect;
use crate::platform::timing::Timing;
use crate::platform::{FRAMES_PER_SECOND, MAX_LONG_EDGE};
use crate::video::VideoSize;

/// Bytes per pixel of the frames, which are `BGRx`.
const PIXEL: usize = 4;

/// The part of the X server's screen a capture records.
#[derive(Clone, Debug)]
pub(super) struct Screen {
    /// The area in X screen pixels.
    pub(super) area: Rect,
    /// Counts the changes that end the capture, taken before the screen was measured.
    pub(super) changes: watch::Receiver<u64>,
}

impl Screen {
    fn video(&self) -> VideoSize {
        VideoSize::fit(
            pixels(self.area.width),
            pixels(self.area.height),
            MAX_LONG_EDGE,
        )
    }

    /// The pipeline's source, which a [`Reader`] feeds.
    pub(super) fn source(&self) -> String {
        source(self.video())
    }
}

/// The source of `video`'s frames, named `src`.
///
/// It holds one waiting frame and replaces it with a newer one, so a pipeline that falls behind
/// never makes the reader wait or keep old frames.
pub(super) fn source(video: VideoSize) -> String {
    let VideoSize { width, height } = video;
    format!(
        "appsrc name=src is-live=true format=time max-buffers=1 max-bytes=0 \
         leaky-type=downstream caps=video/x-raw,format=BGRx,width={width},height={height},\
         framerate={FRAMES_PER_SECOND}/1,pixel-aspect-ratio=1/1"
    )
}

/// How many lines of the screen are looked at again to tell whether a picture was finished, which
/// finds any window higher than a thirtieth of the screen.
const LINES: u16 = 32;

/// How many pictures in a row are left out as unfinished before one is taken as it is, so the
/// video goes on whatever the screen does.
const MOST_REFUSED: u32 = 5;

/// The bytes of [`LINES`] lines of `area`, twice.
fn lines_size(area: Rect) -> u32 {
    pixels(area.width) * 4 * u32::from(LINES) * 2
}

/// Reads the screen, with the pointer in it, into frames of the video's size.
pub(super) struct Reader {
    connection: RustConnection,
    screen: Screen,
    video: VideoSize,
    root: Window,
    /// The recorded area as it was at one moment, at full size.
    ///
    /// Everything is made from this copy: on NVIDIA, a composite straight from the screen saw
    /// only every second picture the compositor showed, and a plain copy sees them all.
    whole: Pixmap,
    /// Copies the screen with the windows on it.
    copying: Gcontext,
    /// The composites that shrink `whole` into `output`, in order.
    steps: Vec<Step>,
    output: Pixmap,
    /// The shared memory the X server copies `output` into, in turns: it fills one while the
    /// picture in the other is copied out.
    copies: [Copy; 2],
    /// [`LINES`] lines of the picture, and below them the same ones of the screen a moment later.
    lines: Pixmap,
    lines_copy: Copy,
    /// Reuses the frames' memory once the pipeline is done with it: the system takes longer to
    /// hand out fresh memory of a frame's size than the copy into it takes.
    frames: gst::BufferPool,
}

/// Memory shared with the X server.
struct Copy {
    segment: Seg,
    memory: File,
}

/// A picture of the screen the X server was asked to keep in `whole`, and the pointer in it.
struct Asked<'a> {
    /// The pipeline's running time when it was asked for; `None` before the pipeline plays.
    at: Option<gst::ClockTime>,
    pointer: Cookie<'a, RustConnection, GetCursorImageReply>,
}

/// A picture the X server has copied into shared memory.
struct Taken<'a> {
    at: Option<gst::ClockTime>,
    /// The pipeline's running time once the X server had copied it.
    read: Option<gst::ClockTime>,
    copy: &'a Copy,
    pointer: GetCursorImageReply,
    /// Whether the screen still looked the same a moment later, as a finished one does.
    finished: bool,
}

/// One composite of `source`, through its transform, onto a target of `width` by `height`.
struct Step {
    source: Picture,
    target: Picture,
    width: u16,
    height: u16,
}

impl Reader {
    /// Connects to the X server and prepares reading `screen`.
    pub(super) fn open(screen: Screen) -> eyre::Result<Self> {
        let (connection, number) =
            x11rb::connect(None).wrap_err("failed to connect to the X server")?;
        let root = connection
            .setup()
            .roots
            .get(number)
            .ok_or_eyre("the X server has no screen")?
            .clone();
        // Each extension answers only a client that has said which version it speaks.
        connection.render_query_version(0, 11)?.reply()?;
        connection.xfixes_query_version(5, 0)?.reply()?;
        connection.shm_query_version()?.reply()?;
        let formats = Formats::of(&connection, root.root_visual)?;

        let video = screen.video();
        let (width, height) = (short(video.width), short(video.height));
        let area = screen.area;
        let output = connection.generate_id()?;
        connection.create_pixmap(24, output, root.root, width, height)?;
        let to_output = picture(&connection, output, formats.bgrx)?;
        let whole = connection.generate_id()?;
        connection.create_pixmap(
            root.root_depth,
            whole,
            root.root,
            short(pixels(area.width)),
            short(pixels(area.height)),
        )?;
        let from_whole = picture(&connection, whole, formats.root)?;
        let copying = connection.generate_id()?;
        connection.create_gc(
            copying,
            root.root,
            &CreateGCAux::new()
                .subwindow_mode(SubwindowMode::INCLUDE_INFERIORS)
                .graphics_exposures(0),
        )?;

        let steps = shrinking(
            &connection,
            root.root,
            area,
            from_whole,
            video,
            &formats,
            to_output,
        )?;
        let lines = connection.generate_id()?;
        connection.create_pixmap(
            root.root_depth,
            lines,
            root.root,
            short(pixels(area.width)),
            LINES * 2,
        )?;
        let lines_copy = Copy::share(&connection, lines_size(area))?;

        let bytes = video.width * video.height * 4;
        let frames = gst::BufferPool::new();
        let mut config = frames.config();
        config.set_params(None, bytes, 0, 0);
        frames
            .set_config(config)
            .wrap_err("failed to set up the frames' memory")?;
        frames
            .set_active(true)
            .wrap_err("failed to set up the frames' memory")?;
        let copies = [
            Copy::share(&connection, bytes)?,
            Copy::share(&connection, bytes)?,
        ];
        Ok(Self {
            connection,
            screen,
            video,
            root: root.root,
            whole,
            copying,
            steps,
            output,
            copies,
            lines,
            lines_copy,
            frames,
        })
    }

    /// Feeds `source` from a thread of its own until the pipeline stops taking frames or the
    /// screen changes.
    pub(super) fn start(self, source: gst_app::AppSrc, timing: Arc<Timing>) -> eyre::Result<()> {
        std::thread::Builder::new()
            .name("x11-capture".to_owned())
            .spawn(move || {
                if let Err(err) = self.feed(&source, &timing) {
                    gst::element_error!(source, gst::ResourceError::Read, ("{err:#}"));
                }
                // Already ended when the capture stopped.
                if let Err(err) = source.end_of_stream() {
                    tracing::debug!(?err, "the screen source had already ended");
                }
            })
            .wrap_err("failed to start the thread that reads the screen")?;
        Ok(())
    }

    fn feed(&self, source: &gst_app::AppSrc, timing: &Timing) -> eyre::Result<()> {
        let output = source
            .static_pad("src")
            .ok_or_eyre("the screen source has no output")?;
        let mut repaints = Repaints::follow(&self.connection, self.root)?;
        let mut refused = 0;
        let mut last: Option<Taken<'_>> = None;
        for copy in self.copies.iter().cycle() {
            let asked_at = Instant::now();
            let asked = self.ask(source.current_running_time())?;
            // Meanwhile the last picture is copied out.
            let frame = match last.take() {
                Some(Taken {
                    at: Some(at),
                    read: Some(read),
                    copy,
                    pointer,
                    finished,
                    // The X server copied the screen somewhere between the two, so a cut that began
                    // in between may already be in the picture.
                }) if timing.kept(at.nseconds(), read.nseconds())
                    == [(at.nseconds(), read.nseconds())] =>
                {
                    refused = if finished || refused == MOST_REFUSED {
                        0
                    } else {
                        refused + 1
                    };
                    if refused == 0 {
                        Some(self.frame(copy, &pointer, at)?)
                    } else {
                        None
                    }
                }
                _ => None,
            };
            // Checked last, so no picture is recorded once the change is known, and also inside a
            // cut, which records none.
            if self.screen.changes.has_changed().unwrap_or(true) {
                tracing::warn!("the X screen changed under the recording; ending it");
                return Ok(());
            }
            if let Some(frame) = frame
                && source.push_buffer(frame).is_err()
            {
                return Ok(());
            }
            repaints.wait_to_look_again()?;
            last = Some(self.take(asked, copy, source)?);
            // The stop has ended the stream, or the pipeline has shut down.
            if output.pad_flags().contains(gst::PadFlags::EOS)
                || source.current_state() == gst::State::Null
            {
                return Ok(());
            }
            repaints.wait_to_read(asked_at)?;
        }
        Ok(())
    }

    /// Asks the X server to keep a picture of the screen.
    ///
    /// The picture's time is when it is asked for, not when its copy is done: overlay events are
    /// placed on the same clock.
    fn ask(&self, at: Option<gst::ClockTime>) -> eyre::Result<Asked<'_>> {
        let area = self.screen.area;
        self.connection.copy_area(
            self.root,
            self.whole,
            self.copying,
            i16::try_from(pixels(area.x))?,
            i16::try_from(pixels(area.y))?,
            0,
            0,
            short(pixels(area.width)),
            short(pixels(area.height)),
        )?;
        let pointer = self.connection.xfixes_get_cursor_image()?;
        self.copy_lines(self.whole, (0, 0), 0)?;
        self.connection.flush()?;
        Ok(Asked { at, pointer })
    }

    /// Copies [`LINES`] lines spread over the area at `from` in `source` into the lines' pixmap,
    /// from its line `to` on.
    fn copy_lines(&self, source: Drawable, from: (u32, u32), to: u16) -> eyre::Result<()> {
        let (left, top) = from;
        let (width, height) = (
            pixels(self.screen.area.width),
            pixels(self.screen.area.height),
        );
        for line in 0..LINES {
            self.connection.copy_area(
                source,
                self.lines,
                self.copying,
                i16::try_from(left)?,
                i16::try_from(top + u32::from(line) * height / u32::from(LINES))?,
                0,
                i16::try_from(to + line)?,
                short(width),
                1,
            )?;
        }
        Ok(())
    }

    /// Has the X server look at the screen again and copy the picture it kept to `copy`, and
    /// waits for it.
    fn take<'a>(
        &self,
        asked: Asked<'_>,
        copy: &'a Copy,
        source: &gst_app::AppSrc,
    ) -> eyre::Result<Taken<'a>> {
        let area = self.screen.area;
        self.copy_lines(self.root, (pixels(area.x), pixels(area.y)), LINES)?;
        let looked = self.connection.shm_get_image(
            self.lines,
            0,
            0,
            short(pixels(area.width)),
            LINES * 2,
            u32::MAX,
            ImageFormat::Z_PIXMAP.into(),
            self.lines_copy.segment,
            0,
        )?;
        for step in &self.steps {
            self.connection.render_composite(
                PictOp::SRC,
                step.source,
                x11rb::NONE,
                step.target,
                0,
                0,
                0,
                0,
                0,
                0,
                step.width,
                step.height,
            )?;
        }
        let copied = self.connection.shm_get_image(
            self.output,
            0,
            0,
            short(self.video.width),
            short(self.video.height),
            u32::MAX,
            ImageFormat::Z_PIXMAP.into(),
            copy.segment,
            0,
        )?;
        let Asked { at, pointer } = asked;
        let pointer = pointer.reply().wrap_err("failed to read the pointer")?;
        looked
            .reply()
            .wrap_err("failed to look at the screen again")?;
        copied.reply().wrap_err("failed to copy the screen")?;
        let read = source.current_running_time();
        let mut lines = vec![0; usize::try_from(lines_size(area))?];
        self.lines_copy
            .memory
            .read_exact_at(&mut lines, 0)
            .wrap_err("failed to read the shared memory")?;
        let (then, now) = lines.split_at(lines.len() / 2);
        Ok(Taken {
            at,
            read,
            copy,
            pointer,
            finished: then == now,
        })
    }

    /// The picture in `copy` with `pointer` on it, at running time `at`, in memory of its own.
    fn frame(
        &self,
        copy: &Copy,
        pointer: &GetCursorImageReply,
        at: gst::ClockTime,
    ) -> eyre::Result<gst::Buffer> {
        let mut frame = self
            .frames
            .acquire_buffer(None)
            .map_err(|err| eyre::eyre!("no memory for a frame: {err}"))?;
        let buffer = frame.make_mut();
        buffer.set_pts(at);
        let mut pixels = buffer.map_writable()?;
        copy.memory
            .read_exact_at(&mut pixels, 0)
            .wrap_err("failed to read the shared memory")?;
        draw_pointer(&mut pixels, self.video, self.screen.area, pointer);
        drop(pixels);
        Ok(frame)
    }
}

impl Copy {
    fn share(connection: &RustConnection, bytes: u32) -> eyre::Result<Self> {
        let segment = connection.generate_id()?;
        let memory = connection
            .shm_create_segment(segment, bytes, false)?
            .reply()
            .wrap_err("the X server shares no memory, which recording its screen needs")?
            .shm_fd;
        Ok(Self {
            segment,
            memory: File::from(memory),
        })
    }
}

/// The picture formats the reader uses.
struct Formats {
    root: Pictformat,
    /// 24 bits in blue, green, red, unused order.
    bgrx: Pictformat,
}

impl Formats {
    fn of(connection: &RustConnection, root_visual: u32) -> eyre::Result<Self> {
        let reply = connection.render_query_pict_formats()?.reply()?;
        let root = reply
            .screens
            .iter()
            .flat_map(|screen| &screen.depths)
            .flat_map(|depth| &depth.visuals)
            .find(|visual| visual.visual == root_visual)
            .ok_or_eyre("the X server cannot render its screen's pixels")?
            .format;
        let bgrx = reply
            .formats
            .iter()
            .find(|format| {
                let direct = format.direct;
                format.type_ == PictType::DIRECT
                    && format.depth == 24
                    && (direct.red_shift, direct.green_shift, direct.blue_shift) == (16, 8, 0)
                    && (direct.red_mask, direct.green_mask, direct.blue_mask) == (255, 255, 255)
            })
            .ok_or_eyre("the X server has no 24-bit picture format")?
            .id;
        Ok(Self { root, bgrx })
    }
}

fn picture(
    connection: &RustConnection,
    pixmap: Pixmap,
    format: Pictformat,
) -> eyre::Result<Picture> {
    let picture = connection.generate_id()?;
    connection.render_create_picture(picture, pixmap, format, &CreatePictureAux::new())?;
    Ok(picture)
}

/// The composites that shrink `whole`, a picture of `area`, onto `output`, a picture of `video`'s
/// size.
fn shrinking(
    connection: &RustConnection,
    root: Window,
    area: Rect,
    whole: Picture,
    video: VideoSize,
    formats: &Formats,
    output: Picture,
) -> eyre::Result<Vec<Step>> {
    // Bilinear filtering reads two pixels in each direction, so shrinking by more than half
    // at once skips pixels and thin strokes of text with them; halving first averages them.
    let mut steps = Vec::new();
    let (source, size) = if area.width >= f64::from(video.width) * 2.0 {
        let (step_width, step_height) = (
            short(pixels((area.width / 2.0).ceil())),
            short(pixels((area.height / 2.0).ceil())),
        );
        let half = (f64::from(step_width), f64::from(step_height));
        let halved = connection.generate_id()?;
        connection.create_pixmap(24, halved, root, step_width, step_height)?;
        let halved = picture(connection, halved, formats.bgrx)?;
        shrink(
            connection,
            whole,
            (area.width / half.0, area.height / half.1),
        )?;
        steps.push(Step {
            source: whole,
            target: halved,
            width: step_width,
            height: step_height,
        });
        (halved, half)
    } else {
        (whole, (area.width, area.height))
    };
    let (source_width, source_height) = size;
    shrink(
        connection,
        source,
        (
            source_width / f64::from(video.width),
            source_height / f64::from(video.height),
        ),
    )?;
    steps.push(Step {
        source,
        target: output,
        width: short(video.width),
        height: short(video.height),
    });
    Ok(steps)
}

/// Makes composites from `picture` step `scale` of its pixels for each one drawn.
fn shrink(connection: &RustConnection, picture: Picture, scale: (f64, f64)) -> eyre::Result<()> {
    let (scale_x, scale_y) = scale;
    connection.render_set_picture_transform(
        picture,
        Transform {
            matrix11: fixed(scale_x),
            matrix22: fixed(scale_y),
            matrix33: fixed(1.0),
            ..Transform::default()
        },
    )?;
    connection.render_set_picture_filter(picture, b"bilinear", &[])?;
    Ok(())
}

/// Draws the pointer over the `BGRx` `pixels` of a frame of `area`.
///
/// The pointer's image is premultiplied `ARGB`; each of the frame's pixels averages the part of
/// it that it covers.
fn draw_pointer(pixels: &mut [u8], video: VideoSize, area: Rect, pointer: &GetCursorImageReply) {
    /// Samples along each edge of a pixel.
    const SAMPLES: u32 = 4;

    let step_x = area.width / f64::from(video.width);
    let step_y = area.height / f64::from(video.height);
    // Where the pointer's image starts, in the recorded area.
    let left = f64::from(pointer.x) - f64::from(pointer.xhot) - area.x;
    let top = f64::from(pointer.y) - f64::from(pointer.yhot) - area.y;
    let columns = covered(left, f64::from(pointer.width), step_x, video.width);
    let rows = covered(top, f64::from(pointer.height), step_y, video.height);
    let color_at = |x: f64, y: f64| {
        let inside =
            x >= 0.0 && y >= 0.0 && x < f64::from(pointer.width) && y < f64::from(pointer.height);
        let index = pixels_index(x, y, pointer.width);
        let color = inside.then(|| pointer.cursor_image.get(index)).flatten();
        color.copied().unwrap_or(0).to_le_bytes()
    };
    for row in rows {
        for column in columns.clone() {
            let mut sum = [0_u32; 4];
            for sample in 0..SAMPLES * SAMPLES {
                let within = |index: u32| (f64::from(index) + 0.5) / f64::from(SAMPLES);
                let x = (f64::from(column) + within(sample % SAMPLES)) * step_x - left;
                let y = (f64::from(row) + within(sample / SAMPLES)) * step_y - top;
                for (total, channel) in sum.iter_mut().zip(color_at(x, y)) {
                    *total += u32::from(channel);
                }
            }
            let [blue, green, red, alpha] = sum.map(|total| total / (SAMPLES * SAMPLES));
            let at = pixels_index(f64::from(column), f64::from(row), short(video.width)) * PIXEL;
            let Some(pixel) = pixels.get_mut(at..at + 3) else {
                continue;
            };
            for (under, over) in pixel.iter_mut().zip([blue, green, red]) {
                let blended = over + u32::from(*under) * (255 - alpha) / 255;
                *under = u8::try_from(blended).unwrap_or(u8::MAX);
            }
        }
    }
}

/// The frame's pixels along one axis that an image `length` long at `start` covers.
fn covered(start: f64, length: f64, step: f64, limit: u32) -> std::ops::Range<u32> {
    let first = pixels((start / step).floor()).min(limit);
    let last = pixels(((start + length) / step).ceil()).min(limit);
    first..last
}

fn pixels_index(x: f64, y: f64, width: u16) -> usize {
    let index = pixels(y.floor()) * u32::from(width) + pixels(x.floor());
    usize::try_from(index).unwrap_or(usize::MAX)
}

/// A coordinate as a whole pixel, at the screen's edge when it is outside.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "X screen coordinates are whole pixels from 0 to 65535, which the clamp keeps"
)]
fn pixels(coordinate: f64) -> u32 {
    coordinate.round().clamp(0.0, f64::from(u16::MAX)) as u32
}

/// A size as the X protocol carries it.
fn short(pixels: u32) -> u16 {
    u16::try_from(pixels).unwrap_or(u16::MAX)
}

/// A number as `XRender` carries it, with 16 bits after the point.
#[expect(
    clippy::cast_possible_truncation,
    reason = "scales are far inside 16 bits before the point"
)]
fn fixed(number: f64) -> i32 {
    (number * 65_536.0).round() as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The pointer lands with its hot spot where it points, shrunk with the screen and blended by
    /// its own transparency, and one half outside the area is cut off.
    #[test]
    fn the_pointer_is_drawn_where_it_points() {
        let area = Rect {
            x: 100.0,
            y: 0.0,
            width: 16.0,
            height: 16.0,
        };
        let video = VideoSize {
            width: 8,
            height: 8,
        };
        // A 4 by 4 pointer, half transparent red, that points with its middle.
        let pointer = |x, y| GetCursorImageReply {
            sequence: 0,
            length: 0,
            x,
            y,
            width: 4,
            height: 4,
            xhot: 2,
            yhot: 2,
            cursor_serial: 0,
            cursor_image: vec![0x8080_0000; 16],
        };
        let drawn = |x, y| {
            let mut pixels = vec![255; 8 * 8 * PIXEL];
            draw_pointer(&mut pixels, video, area, &pointer(x, y));
            let (pixels, _) = pixels.as_chunks::<PIXEL>();
            let changed: Vec<_> = (0..64)
                .filter(|&index| pixels[index] != [255; PIXEL])
                .map(|index| (index % 8, index / 8))
                .collect();
            (changed, pixels[3 * 8 + 3])
        };
        let (inside, color) = drawn(108, 8);
        assert_eq!(inside, [(3, 3), (4, 3), (3, 4), (4, 4)]);
        assert_eq!(color, [127, 127, 255, 255]);
        let (at_the_corner, _) = drawn(100, 0);
        assert_eq!(at_the_corner, [(0, 0)]);
    }
}

#[cfg(test)]
mod integration_tests {
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use x11rb::COPY_DEPTH_FROM_PARENT;
    use x11rb::protocol::xproto::{
        ChangeGCAux, CreateGCAux, CreateWindowAux, Rectangle, WindowClass,
    };
    use x11rb::wrapper::ConnectionExt as _;

    use super::super::pipeline::{self, Encoder};
    use super::*;
    use crate::platform::timing::Timing;
    use crate::video::Frame;

    /// The counter's bits, each a square this many screen pixels wide.
    const BITS: u16 = 12;
    const SQUARE: u16 = 32;

    /// How many times the counter changes in a second.
    const TICKS: u64 = 60;

    /// The monotonic clock, which the pipeline runs on, in nanoseconds.
    fn now() -> u64 {
        gst::SystemClock::obtain().time().nseconds()
    }

    /// Shows a counter of sixtieths of a second on the monotonic clock in the screen's corner
    /// until `done`.
    fn show_counter(done: &AtomicBool) -> eyre::Result<()> {
        let (connection, number) = x11rb::connect(None)?;
        let root = &connection.setup().roots[number];
        let window = connection.generate_id()?;
        let size = (BITS * SQUARE, SQUARE);
        connection.create_window(
            COPY_DEPTH_FROM_PARENT,
            window,
            root.root,
            0,
            0,
            size.0,
            size.1,
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &CreateWindowAux::new().override_redirect(1),
        )?;
        connection.map_window(window)?;
        let (picture, context) = (connection.generate_id()?, connection.generate_id()?);
        connection.create_pixmap(root.root_depth, picture, window, size.0, size.1)?;
        connection.create_gc(context, window, &CreateGCAux::new())?;
        while !done.load(Ordering::Acquire) {
            let tick = now() * TICKS / 1_000_000_000;
            for bit in 0..BITS {
                let color = if tick >> bit & 1 == 1 {
                    root.white_pixel
                } else {
                    root.black_pixel
                };
                connection.change_gc(context, &ChangeGCAux::new().foreground(color))?;
                let square = Rectangle {
                    x: i16::try_from(bit * SQUARE)?,
                    y: 0,
                    width: SQUARE,
                    height: SQUARE,
                };
                connection.poly_fill_rectangle(picture, context, &[square])?;
            }
            // Shown in one request, so no frame catches half a counter.
            connection.copy_area(picture, window, context, 0, 0, 0, 0, size.0, size.1)?;
            connection.sync()?;
            let next = now() * TICKS % 1_000_000_000 / TICKS;
            std::thread::sleep(Duration::from_nanos(1_000_000_000 / TICKS - next));
        }
        Ok(())
    }

    /// The counter in `frame`, `shrunk` times smaller than on the screen.
    fn counter(frame: &Frame, shrunk: f64) -> Option<u64> {
        let middle = |square: u16| pixels((f64::from(square) + 0.5) * f64::from(SQUARE) / shrunk);
        (0..BITS).try_fold(0, |value, bit| {
            let color = frame.pixel(middle(bit), middle(0))?;
            Some(value | u64::from(color.green > 127) << bit)
        })
    }

    /// Records `area` of the screen for `length` as a take does, with a tone as the microphone.
    fn record(area: Rect, video: &Path, length: Duration) -> eyre::Result<(Arc<Timing>, u64)> {
        let (_unchanged, changes) = watch::channel(0);
        let screen = Screen { area, changes };
        let pipeline = gst::parse::launch(&pipeline::description(
            &screen.source(),
            "audiotestsrc name=mic is-live=true",
            video,
            Encoder::X264,
        ))?
        .downcast::<gst::Pipeline>()
        .map_err(|_| eyre::eyre!("not a pipeline"))?;
        pipeline.use_clock(Some(&gst::SystemClock::obtain()));
        let timing = Arc::new(Timing::new());
        let _mapping = pipeline::size_from_negotiated_caps(&pipeline, area, area)?;
        pipeline::start_tracks_together(&pipeline, &timing)?;
        let frames = pipeline
            .by_name("frames")
            .ok_or_eyre("the pipeline has no frames")?;
        frames.set_property("wait-on-eos", false);
        let reader = Reader::open(screen)?;
        pipeline.set_state(gst::State::Playing)?;
        reader.start(pipeline::app_source(&pipeline)?, Arc::clone(&timing))?;
        std::thread::sleep(length);
        let base = pipeline.base_time().ok_or_eyre("the pipeline never ran")?;
        pipeline::end_streams(&pipeline)?;
        let bus = pipeline.bus().ok_or_eyre("the pipeline has no bus")?;
        let ended = bus.timed_pop_filtered(
            gst::ClockTime::from_seconds(30),
            &[gst::MessageType::Eos, gst::MessageType::Error],
        );
        pipeline.set_state(gst::State::Null)?;
        assert!(
            ended
                .as_ref()
                .is_some_and(|message| matches!(message.view(), gst::MessageView::Eos(_))),
            "the capture did not finish: {ended:?}"
        );
        Ok((timing, base.nseconds()))
    }

    /// A recording of the whole X screen moves as the screen does: it never
    /// stands still for long, and its frames show what the screen showed at their time.
    #[test]
    fn a_recording_moves_with_the_screen() -> eyre::Result<()> {
        gst::init()?;
        let (connection, number) = x11rb::connect(None)?;
        let root = &connection.setup().roots[number];
        let area = Rect {
            x: 0.0,
            y: 0.0,
            width: f64::from(root.width_in_pixels),
            height: f64::from(root.height_in_pixels),
        };
        let done = Arc::new(AtomicBool::new(false));
        let shown = std::thread::spawn({
            let done = Arc::clone(&done);
            move || show_counter(&done)
        });
        let folder = tempfile::tempdir()?;
        let video = folder.path().join("moving.mp4");
        let recorded = record(area, &video, Duration::from_secs(6));
        done.store(true, Ordering::Release);
        shown
            .join()
            .map_err(|_| eyre::eyre!("the counter's thread panicked"))??;
        let (timing, base) = recorded?;

        // Four seconds from the middle, away from the start and the stop.
        let wanted: Vec<_> = (60..300)
            .map(|index| Duration::from_secs(1) * index / FRAMES_PER_SECOND)
            .collect();
        let shrunk = area.width
            / f64::from(
                VideoSize::fit(pixels(area.width), pixels(area.height), MAX_LONG_EDGE).width,
            );
        let seen = crate::platform::read_frames(&video, &wanted, |wanted, frame| {
            (wanted, counter(&frame, shrunk))
        })?;
        assert_eq!(seen.len(), wanted.len(), "the video is too short");
        let origin = base + timing.origin().ok_or_eyre("the capture never started")?;
        // The counter wraps, so a distance between two of its values is taken around it.
        let wrap = 1_i64 << BITS;
        let distance = |from: i64, to: i64| (to - from + wrap / 2).rem_euclid(wrap) - wrap / 2;
        let (mut on_time, mut wrong, mut moved, mut still, mut longest) = (0, 0, 0, 0, 0);
        let mut newest = None;
        for (at, counter) in &seen {
            let counter = i64::try_from(counter.ok_or_eyre("the frame is too small")?)?;
            let due = (origin + u64::try_from(at.as_nanos())?) * TICKS / 1_000_000_000;
            let behind = distance(counter, i64::try_from(due % (1 << BITS))?);
            on_time += u32::from((-1..=4).contains(&behind));
            // More than a second off is no late picture, nor an early one from a slow X server, but
            // one without the counter, as when the desktop was half painted.
            if !(-60..=60).contains(&behind) {
                wrong += 1;
                continue;
            }
            // Only a newer picture than any before it is progress.
            if newest.is_none_or(|newest| distance(newest, counter) > 0) {
                newest = Some(counter);
                moved += 1;
                still = 0;
            } else {
                still += 1;
                longest = longest.max(still);
            }
        }
        let report = format!(
            "of {} frames, {moved} show a newer picture and {on_time} are on time; {wrong} \
             are wrong, and the longest standstill is {longest} frames",
            seen.len()
        );
        eprintln!("{report}");
        // How many pictures a second there are depends on the machine: one without a GPU shows few.
        // Whichever they are, they are current, and none stays for half a second.
        assert!(wrong == 0 && on_time >= 120 && longest < 30, "{report}");
        Ok(())
    }
}
