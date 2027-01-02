//! Recording one display with ScreenCaptureKit into a movie through `AVAssetWriter`.
//!
//! One serial queue owns the stream's samples, the writer and a frame timer.
//! Each complete screen image is written at its capture time on a millisecond grid, or a
//! millisecond after the previous frame when that is later, so frame times rise and no frame
//! shows something before it happened.
//! The timer writes the last image again when the screen has been idle for a frame, so the video
//! covers the whole take.
//! Each image is copied out of ScreenCaptureKit's surface at once, so stills never hold the
//! stream's few surfaces.
//! Every time is on the host clock, which drawings use, and time zero follows the rule in
//! [`Timing`]; a stream on another clock ends the capture.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::ptr::NonNull;
use std::sync::Arc;
use std::time::Duration;

use block2::RcBlock;
use color_eyre::eyre::{self, OptionExt as _};
use dispatch2::{DispatchQueue, DispatchRetained, DispatchTime};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{AllocAnyThread, DefinedClass as _, define_class, msg_send};
use objc2_av_foundation::{
    AVAssetWriter, AVAssetWriterInput, AVAssetWriterInputPixelBufferAdaptor, AVAssetWriterStatus,
    AVFileTypeQuickTimeMovie, AVMediaTypeAudio, AVMediaTypeVideo, AVVideoCodecKey,
    AVVideoCodecTypeH264, AVVideoHeightKey, AVVideoWidthKey,
};
use objc2_avf_audio::{AVFormatIDKey, AVNumberOfChannelsKey, AVSampleRateKey};
use objc2_core_audio_types::kAudioFormatMPEG4AAC;
use objc2_core_foundation::{
    CFDictionary, CFNumber, CFRetained, CFString, CFType, CGPoint, CGRect, CGSize, Type,
};
use objc2_core_graphics::CGWindowID;
use objc2_core_media::{
    CMBlockBuffer, CMClock, CMSampleBuffer, CMSampleTimingInfo, CMTime, kCMTimeInvalid,
};
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferGetBaseAddress, CVPixelBufferGetBytesPerRow,
    CVPixelBufferGetHeight, CVPixelBufferGetWidth, CVPixelBufferLockBaseAddress,
    CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress, kCVPixelFormatType_32BGRA,
};
use objc2_foundation::{
    NSArray, NSDictionary, NSError, NSNumber, NSObject, NSObjectProtocol, NSString, NSURL,
};
use objc2_screen_capture_kit::{
    SCContentFilter, SCDisplay, SCFrameStatus, SCShareableContent, SCStream, SCStreamConfiguration,
    SCStreamDelegate, SCStreamFrameInfoStatus, SCStreamOutput, SCStreamOutputType, SCWindow,
};
use parking_lot::Mutex;
use tokio::sync::{oneshot, watch};

use super::displays::{self, Display};
use super::{app, clock, pill};
use crate::clock::MonotonicTime;
use crate::geometry::{Point, Rect};
use crate::platform::placement::{Placement, place_on_monitors};
use crate::platform::timing::Timing;
use crate::platform::{
    Cancellation, CaptureRequest, CaptureSummary, FRAMES_PER_SECOND, MAX_LONG_EDGE,
};
use crate::video::{Frame, VideoMapping, VideoSize};

/// How long the screen and the microphone may take to deliver their first samples.
const START_TIMEOUT: Duration = Duration::from_secs(15);

/// Nanoseconds per second, the timescale of every time the writer gets.
const NANOS: i32 = 1_000_000_000;

/// Milliseconds per second, the timescale of the file's video, whose frames lie on a
/// millisecond grid.
const MILLISECONDS: i32 = 1_000;

/// How many frames ScreenCaptureKit keeps in flight; the current image and the encoder hold
/// only a few.
const QUEUE_DEPTH: isize = 8;

/// The microphone track's sample rate and channels.
const SAMPLE_RATE: f64 = 48_000.0;
const CHANNELS: u32 = 1;

/// Whether the capture still runs, or why it ended.
#[derive(Debug, Clone)]
enum Progress {
    Running,
    Ended(String),
}

/// A running capture of one display.
pub struct Capture {
    stream: Stream,
    queue: DispatchRetained<DispatchQueue>,
    recorder: Arc<Recorder>,
    display: Display,
    mapping: VideoMapping,
    frames: watch::Receiver<Option<Arc<Frame>>>,
    progress: watch::Receiver<Progress>,
}

/// A capture's microphone, silenced until this is dropped.
pub struct Muted(Arc<Recorder>);

impl Drop for Muted {
    fn drop(&mut self) {
        self.0.timing.unmute(clock::now().as_nanos());
    }
}

impl std::fmt::Debug for Capture {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Capture")
            .field("display", &self.display)
            .field("mapping", &self.mapping)
            .finish_non_exhaustive()
    }
}

impl Capture {
    /// Starts recording the display holding most of `request.region`, cut to that display, or
    /// for the whole screen the display under `pointer`.
    ///
    /// # Errors
    ///
    /// Returns an error when the area is on no display, macOS refuses the capture, or the screen
    /// or the microphone delivers nothing in time.
    pub async fn start(request: CaptureRequest, pointer: Point) -> eyre::Result<Self> {
        let all = displays::all();
        let monitors: Vec<Rect> = all.iter().map(|display| display.bounds).collect();
        let Placement { monitor, region } = place_on_monitors(&monitors, pointer, request.region)?;
        let display = *all
            .iter()
            .find(|display| display.bounds == monitor)
            .ok_or_eyre("the display to record went away")?;
        let scale = displays::scale(display.id);
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a display region in pixels is positive and far inside u32"
        )]
        let video = VideoSize::fit(
            (region.width * scale).round() as u32,
            (region.height * scale).round() as u32,
            MAX_LONG_EDGE,
        );
        let mapping = VideoMapping {
            source: region,
            video,
        };

        let pill = app::on_main(move |main| pill::prepare(main, region)).await?;
        let shared = shareable_display(display, pill).await?;
        if pill.is_some() && shared.pill.is_none() {
            tracing::warn!(
                "macOS does not list the recording pill, so this recording goes without"
            );
            app::on_main(|_| pill::end()).await?;
        }
        let (frames_sender, frames) = watch::channel(None);
        let (progress_sender, progress) = watch::channel(Progress::Running);
        let recorder = Arc::new(Recorder {
            timing: Timing::new(),
            writing: Mutex::new(Some(Writing::new(&request.video, video)?)),
            frames: frames_sender,
            progress: progress_sender,
            heard: watch::Sender::new(false),
        });
        let queue = DispatchQueue::new("screenyap capture", None);
        let source = CGRect::new(
            CGPoint::new(region.x - display.bounds.x, region.y - display.bounds.y),
            CGSize::new(region.width, region.height),
        );
        let stream = match open_stream(&shared, source, video, &queue, &recorder) {
            Ok(stream) => stream,
            Err(err) => {
                discard(&queue, &recorder).await;
                return Err(err);
            }
        };
        if let Err(err) = start_stream(&stream).await {
            discard(&queue, &recorder).await;
            return Err(err);
        }
        schedule_tick(&queue, Arc::clone(&recorder));

        let started = wait_for_start(&recorder, &frames, &progress, &request.cancellation).await;
        // A capture that started after all is kept, and the daemon stops it as any other take.
        if let Err(failure) = started
            && discard(&queue, &recorder).await
        {
            if let Err(err) = stop_stream(&stream).await {
                tracing::debug!(?err, "failed to stop the capture that did not start");
            }
            return Err(failure);
        }
        Ok(Self {
            stream,
            queue,
            recorder,
            display,
            mapping,
            frames,
            progress,
        })
    }

    /// The display the capture records, which the overlay covers.
    #[must_use]
    pub fn display(&self) -> Display {
        self.display
    }

    /// How desktop coordinates map onto the video.
    #[must_use]
    pub fn mapping(&self) -> VideoMapping {
        self.mapping
    }

    /// The latest frame the writer took.
    #[must_use]
    pub fn frames(&self) -> watch::Receiver<Option<Arc<Frame>>> {
        self.frames.clone()
    }

    /// Cuts everything from now on out of the video and the audio until [`Capture::resume`], and
    /// returns where the cut starts in the video; `None` before time zero.
    pub fn pause(&self) -> Option<Duration> {
        // The cut is read off the clock and set while the capture queue writes nothing, so no
        // sample written before it can come after its start; nothing written under this lock
        // waits on the encoder.
        let _writing = self.recorder.writing.lock();
        let now = clock::now().as_nanos();
        let at = self.recorder.timing.position(now);
        self.recorder.timing.pause(now);
        at
    }

    /// Silences the microphone, moving nothing in time, until the returned [`Muted`] is dropped.
    pub fn mute(&self) -> Muted {
        self.recorder.timing.mute(clock::now().as_nanos());
        Muted(Arc::clone(&self.recorder))
    }

    /// Ends the cut [`Capture::pause`] began.
    pub fn resume(&self) {
        self.recorder.timing.resume(clock::now().as_nanos());
    }

    /// Where host-clock instant `at` lands in the video; `None` before time zero.
    #[must_use]
    pub fn media_time(&self, at: MonotonicTime) -> Option<Duration> {
        self.recorder.timing.position_at(at, 0)
    }

    /// Tells how long the video is so far, or `None` in a cut.
    pub(super) fn time(&self) -> impl Fn() -> Option<Duration> + Send + use<> {
        let recorder = Arc::clone(&self.recorder);
        move || recorder.timing.position(clock::now().as_nanos())
    }

    /// How many bytes of the video and its sound wait in memory for the disk, which `AVAssetWriter` does not say.
    #[expect(clippy::unused_self, reason = "it is known elsewhere")]
    #[must_use]
    pub fn waits_for_disk(&self) -> u64 {
        0
    }

    /// Returns once the capture ends on its own, as when macOS stops the stream or the writer
    /// fails.
    pub async fn ended(&self) {
        let mut progress = self.progress.clone();
        if progress
            .wait_for(|progress| matches!(progress, Progress::Ended(_)))
            .await
            .is_err()
        {
            std::future::pending::<()>().await;
        }
    }

    /// Stops the stream and finishes the file.
    ///
    /// # Errors
    ///
    /// Returns an error when the capture had ended on its own, or the writer fails to finish the
    /// file; what was recorded is in the file either way.
    pub async fn stop(self) -> eyre::Result<CaptureSummary> {
        let Self {
            stream,
            queue,
            recorder,
            progress,
            ..
        } = self;
        // Read before the stop, which may end the stream with an error of its own.
        let progress = progress.borrow().clone();
        let stopped = clock::now().as_nanos();
        if let Err(err) = stop_stream(&stream).await {
            tracing::warn!(?err, "failed to stop the screen capture");
        }
        let (done, finished) = oneshot::channel();
        queue.exec_async({
            let (recorder, queue) = (Arc::clone(&recorder), DispatchRetained::clone(&queue));
            move || recorder.finish(&queue, stopped, done)
        });
        let end = finished
            .await
            .map_err(|_| eyre::eyre!("the capture queue dropped the file"))??;
        if let Progress::Ended(reason) = progress {
            eyre::bail!("the capture ended: {reason}");
        }
        Ok(CaptureSummary {
            duration: end
                .and_then(|end| recorder.timing.file_position(end))
                .unwrap_or_default(),
        })
    }
}

/// Fills `sample` with silence; false when its sound cannot be reached.
#[expect(unsafe_code, reason = "reaching a sample's sound is an FFI call")]
fn silenced(sample: &CMSampleBuffer) -> bool {
    // SAFETY: the sample is valid, and nothing else reads its sound before the writer does; a
    // length of zero fills all of it.
    unsafe {
        sample
            .data_buffer()
            .is_some_and(|sound| CMBlockBuffer::fill_data_bytes(0, &sound, 0, 0) == 0)
    }
}

/// Waits until the capture has started: time zero is known and both tracks took a sample.
///
/// # Errors
///
/// Returns an error when the capture stopped, delivered nothing in time or is taken back.
async fn wait_for_start(
    recorder: &Recorder,
    frames: &watch::Receiver<Option<Arc<Frame>>>,
    progress: &watch::Receiver<Progress>,
    cancellation: &Cancellation,
) -> eyre::Result<()> {
    let (mut started, mut heard, mut first_frame) = (
        recorder.timing.started(),
        recorder.heard.subscribe(),
        frames.clone(),
    );
    let ready = async {
        started.wait_for(|started| *started).await?;
        heard.wait_for(|heard| *heard).await?;
        first_frame.wait_for(Option::is_some).await?;
        eyre::Ok(())
    };
    let mut ended = progress.clone();
    tokio::select! {
        started = ready => started,
        stopped = ended.wait_for(|progress| matches!(progress, Progress::Ended(_))) => {
            match stopped.as_deref() {
                Ok(Progress::Ended(reason)) => Err(eyre::eyre!("the capture stopped: {reason}")),
                _ => Err(eyre::eyre!("the capture stopped")),
            }
        }
        () = tokio::time::sleep(START_TIMEOUT) => Err(if recorder.timing.video_started() {
            eyre::eyre!("the microphone delivered no audio")
        } else {
            eyre::eyre!("the screen capture delivered no frame")
        }),
        () = cancellation.requested() => Err(eyre::eyre!("the start was taken back")),
    }
}

/// Discards the file of a capture that has not started, and says whether it did.
///
/// The queue that writes the samples decides, so no sample comes between the decision and the
/// end of the file.
async fn discard(queue: &DispatchQueue, recorder: &Arc<Recorder>) -> bool {
    let (done, discarded) = oneshot::channel();
    queue.exec_async({
        let recorder = Arc::clone(recorder);
        move || {
            if done.send(recorder.discard()).is_err() {
                tracing::debug!("nobody waited for the capture to be discarded");
            }
        }
    });
    discarded.await.unwrap_or_else(|_| {
        tracing::debug!("the capture queue dropped the request to discard the capture");
        true
    })
}

/// Runs the recorder's tick on `queue` every frame interval until the file is done.
fn schedule_tick(queue: &DispatchRetained<DispatchQueue>, recorder: Arc<Recorder>) {
    let Ok(when) = DispatchTime::try_from(Duration::from_secs(1) / FRAMES_PER_SECOND) else {
        return;
    };
    let again = DispatchRetained::clone(queue);
    let scheduled = queue.after(when, move || {
        if recorder.tick() {
            schedule_tick(&again, recorder);
        }
    });
    if scheduled.is_err() {
        tracing::warn!("failed to schedule the next video frame");
    }
}

/// What the capture queue owns: the timeline, the writer, and where frames and failures go.
struct Recorder {
    timing: Timing,
    /// `None` once the file is finished or discarded.
    writing: Mutex<Option<Writing>>,
    frames: watch::Sender<Option<Arc<Frame>>>,
    progress: watch::Sender<Progress>,
    /// Becomes true once the audio track took a sample.
    heard: watch::Sender<bool>,
}

/// The writer, its inputs and the video's frames, used only on the capture queue.
///
/// Every time here is on the host clock, in nanoseconds, and the writer gets the times moved
/// back by the cuts before them ([`Timing::unpaused`]), so the file leaves the cuts out.
struct Writing {
    writer: Retained<AVAssetWriter>,
    video: Retained<AVAssetWriterInput>,
    adaptor: Retained<AVAssetWriterInputPixelBufferAdaptor>,
    audio: Retained<AVAssetWriterInput>,
    /// The microphone samples the writer has not taken yet, in order: a writer whose encoder is
    /// busy takes none until the video has caught up.
    sound: VecDeque<CFRetained<CMSampleBuffer>>,
    /// Time zero, once the first audio after an image set it.
    start: Option<u64>,
    /// The newest image not written yet, with its capture time: before time zero, or while the
    /// writer is busy.
    waiting: Option<(Image, u64)>,
    /// The last image the writer took, which repeats while the screen is idle, and the time it
    /// was written at.
    last: Option<(Image, u64)>,
    /// The file, removed when the capture is discarded.
    path: PathBuf,
}

// SAFETY: the writer, its inputs and the images' surfaces are only used on the capture queue,
// one task at a time, which the recorder's lock also guarantees.
#[expect(
    unsafe_code,
    reason = "AVFoundation and Core Video objects carry no Send marker"
)]
unsafe impl Send for Writing {}

/// A screen image: its surface for the encoder, and a copy of its pixels for stills.
struct Image {
    buffer: CFRetained<CVPixelBuffer>,
    pixels: Arc<[u8]>,
    width: u32,
    height: u32,
    stride: usize,
}

/// One video frame interval, in nanoseconds.
fn frame_interval() -> u64 {
    1_000_000_000 / u64::from(FRAMES_PER_SECOND)
}

/// One millisecond, in nanoseconds: the video's time grid, so frames written apart stay apart
/// in the file and in still names.
const MILLISECOND: u64 = 1_000_000;

impl Recorder {
    /// Takes a complete screen image, and writes it when time zero is known.
    fn video(&self, stream: &SCStream, sample: &CMSampleBuffer) {
        if !is_complete(sample) {
            return;
        }
        // SAFETY: ScreenCaptureKit hands a valid sample buffer for the duration of the call.
        #[expect(
            unsafe_code,
            reason = "reading a sample buffer is an FFI call objc2 marks unsafe"
        )]
        let buffer = unsafe { sample.image_buffer() };
        let (Some(image), Some(captured)) =
            (buffer.and_then(Image::copy), self.host_time(stream, sample))
        else {
            return;
        };
        let frame = {
            let mut guard = self.writing.lock();
            let Some(writing) = guard.as_mut() else {
                return;
            };
            if writing.start.is_none() {
                // Before time zero this only records that the screen started.
                self.timing.admit_video(captured);
            }
            // An image from inside a cut is never written, nor pushes out one from before it; a
            // newer image replaces one the writer has not taken yet.
            if self.timing.unpaused(captured).is_some() {
                writing.waiting = Some((image, captured));
            }
            let frame = self.write_waiting(writing);
            self.write_sound(writing);
            frame
        };
        self.publish(frame);
    }

    /// Writes a microphone sample, and starts the file at the first one after the screen
    /// started.
    #[expect(
        unsafe_code,
        reason = "starting a session is an FFI call objc2 marks unsafe"
    )]
    fn audio(&self, stream: &SCStream, sample: &CMSampleBuffer) {
        let Some(at) = self.host_time(stream, sample) else {
            return;
        };
        let frame = {
            let mut guard = self.writing.lock();
            let Some(writing) = guard.as_mut() else {
                return;
            };
            let seen = writing.waiting.is_some() || writing.last.is_some();
            if !seen || !self.timing.admit_audio(at) {
                return;
            }
            if writing.start.is_none() {
                let Some(time) = cm_time(at) else {
                    return;
                };
                // SAFETY: the writer is writing, and the time is valid.
                unsafe { writing.writer.startSessionAtSourceTime(time) };
                writing.start = Some(at);
            }
            // A sample inside a cut, or reaching into one, is left out, a few milliseconds of sound
            // at most; a later one moves back by the cuts before it.
            let end = at.saturating_add(sample_length(sample));
            let Some(unpaused) = self.timing.unpaused(at) else {
                return;
            };
            if self.timing.kept(at, end) != [(at, end)] {
                return;
            }
            let moved = if unpaused == at {
                None
            } else {
                let Some(moved) = retimed(sample, unpaused) else {
                    return;
                };
                Some(moved)
            };
            let sample = moved.unwrap_or_else(|| sample.retain());
            // A sample that reaches into the muted stretch is silent as a whole, which loses a few
            // milliseconds of sound at each end of it.
            if self.timing.muted(at, end).is_some() && !silenced(&sample) {
                return;
            }
            writing.sound.push_back(sample);
            // The image seen before time zero is the video's first frame.
            let frame = self.write_waiting(writing);
            self.write_sound(writing);
            frame
        };
        self.publish(frame);
    }

    /// Writes the sound that waits, as far as the writer takes it, which is until the sound is ahead
    /// of the video; it is therefore called after a frame was written.
    fn write_sound(&self, writing: &mut Writing) {
        if writing.write_sound() {
            self.heard.send_replace(true);
        }
        if !writing.sound.is_empty() {
            self.check_writer(writing);
        }
    }

    /// Writes the waiting image, if the writer can take it, at its capture time on the
    /// millisecond grid, or a millisecond after the last frame when that is later; an image
    /// from inside a cut is dropped.
    fn write_waiting(&self, writing: &mut Writing) -> Option<Frame> {
        let start = writing.start?;
        let captured = writing.waiting.as_ref().map(|(_, captured)| *captured)?;
        let Some(unpaused) = self.timing.unpaused(captured) else {
            writing.waiting = None;
            return None;
        };
        let at = start + unpaused.saturating_sub(start).div_ceil(MILLISECOND) * MILLISECOND;
        let at = match &writing.last {
            Some((_, last)) => at.max(last + MILLISECOND),
            None => at,
        };
        let (image, _) = writing.waiting.take()?;
        let Some(frame) = self.append(writing, &image, at) else {
            // The writer is busy: the image waits for the next tick unless a newer one comes.
            writing.waiting = Some((image, captured));
            return None;
        };
        writing.last = Some((image, at));
        Some(frame)
    }

    /// Writes what is due at the timer: a waiting image, or the last image again when the screen has
    /// been idle for a frame, and the sound that waits; `false` once the file is done, which ends
    /// the timer.
    fn tick(&self) -> bool {
        let frame = {
            let mut guard = self.writing.lock();
            let Some(writing) = guard.as_mut() else {
                return false;
            };
            let frame = self.write_waiting(writing);
            let frame = if frame.is_none()
                && writing.waiting.is_none()
                && let Some(now) = self.timing.unpaused(clock::now().as_nanos())
            {
                self.repeat(writing, now)
            } else {
                frame
            };
            self.write_sound(writing);
            frame
        };
        self.publish(frame);
        true
    }

    /// Writes the last image again at `now`, a time on the cut timeline, on the millisecond
    /// grid, once a frame interval has passed since the last frame.
    fn repeat(&self, writing: &mut Writing, now: u64) -> Option<Frame> {
        let start = writing.start?;
        let last_at = writing.last.as_ref().map(|(_, at)| *at)?;
        if now < last_at + frame_interval() {
            return None;
        }
        let at = start + (now - start) / MILLISECOND * MILLISECOND;
        let (image, _) = writing.last.take()?;
        let frame = self.append(writing, &image, at);
        let written_at = if frame.is_some() { at } else { last_at };
        writing.last = Some((image, written_at));
        frame
    }

    /// Appends `image` at `at`; the frame for stills when the writer took it.
    #[expect(
        unsafe_code,
        reason = "appending a pixel buffer is an FFI call objc2 marks unsafe"
    )]
    fn append(&self, writing: &Writing, image: &Image, at: u64) -> Option<Frame> {
        let time = cm_time(at)?;
        // SAFETY: the time is valid and later than every earlier frame's, and the adaptor's
        // input belongs to a writer that is writing.
        let appended = unsafe {
            writing.video.isReadyForMoreMediaData()
                && writing
                    .adaptor
                    .appendPixelBuffer_withPresentationTime(&image.buffer, time)
        };
        if !appended {
            self.check_writer(writing);
            return None;
        }
        self.timing.admit_video(at);
        Some(Frame {
            at: self.timing.file_position(at)?,
            width: image.width,
            height: image.height,
            stride: image.stride,
            pixels: Box::new(Arc::clone(&image.pixels)),
        })
    }

    /// Hands a written frame to the stills.
    fn publish(&self, frame: Option<Frame>) {
        if let Some(frame) = frame {
            self.frames.send_replace(Some(Arc::new(frame)));
        }
    }

    /// A sample's time on the host clock, in nanoseconds; `None` for a sample without a valid
    /// time, and an ended capture when the stream does not run on the host clock.
    #[expect(
        unsafe_code,
        reason = "reading a sample's time and the stream's clock are FFI calls objc2 marks unsafe"
    )]
    fn host_time(&self, stream: &SCStream, sample: &CMSampleBuffer) -> Option<u64> {
        // SAFETY: reading the stream's clock and the host clock has no preconditions.
        let on_host = unsafe {
            stream.synchronizationClock().is_none_or(|clock| {
                let host = CMClock::host_time_clock();
                let (clock, host): (&CFType, &CFType) = (&clock, &host);
                clock == host
            })
        };
        if !on_host {
            self.fail("the screen capture does not run on the host clock, which drawings use");
            return None;
        }
        // SAFETY: the sample is valid for the call.
        clock::instant(unsafe { sample.presentation_time_stamp() }).map(MonotonicTime::as_nanos)
    }

    /// Ends the capture when the writer has failed.
    #[expect(
        unsafe_code,
        reason = "reading the writer's state is an FFI call objc2 marks unsafe"
    )]
    fn check_writer(&self, writing: &Writing) {
        // SAFETY: reading the writer's status and error has no preconditions.
        if unsafe { writing.writer.status() } == AVAssetWriterStatus::Failed {
            self.fail(&describe(unsafe { writing.writer.error() }.as_deref()));
        }
    }

    /// Ends the capture with `reason`, unless it has ended already.
    fn fail(&self, reason: &str) {
        self.progress.send_if_modified(|progress| {
            let running = !matches!(progress, Progress::Ended(_));
            if running {
                tracing::warn!(reason, "the screen capture ended");
                *progress = Progress::Ended(reason.to_owned());
            }
            running
        });
    }

    /// Finishes the file at `stopped`, a host-clock instant, and answers `done` once the writer
    /// has written it.
    ///
    /// The last image holds until a frame interval past its time, or until the stop when that
    /// is later, which is where the file ends.
    /// The sound still waiting is written first, on `queue`, however long the writer takes.
    ///
    /// `done` gets the time the writer's session ends at, which the summary reports; `None` for a
    /// file without a frame.
    #[expect(
        unsafe_code,
        reason = "marking an input finished is an FFI call objc2 marks unsafe"
    )]
    fn finish(
        &self,
        queue: &DispatchRetained<DispatchQueue>,
        stopped: u64,
        done: oneshot::Sender<eyre::Result<Option<u64>>>,
    ) {
        // The file ends at the stop, or at the start of the cut the stop is in.
        let kept = self.timing.kept_until(stopped);
        let writing = {
            let mut guard = self.writing.lock();
            if let Some(writing) = guard.as_mut() {
                let frame = self.write_waiting(writing);
                self.publish(frame);
                // A last repeat a frame before the end makes the video reach it.
                let frame = self.repeat(writing, kept.saturating_sub(frame_interval()));
                self.publish(frame);
            }
            guard.take()
        };
        let Some(writing) = writing else {
            if done
                .send(Err(eyre::eyre!("the file was already finished")))
                .is_err()
            {
                tracing::debug!("nobody waited for the file");
            }
            return;
        };
        if writing.is_running() {
            // The writer holds sound back until the video catches up, and no more video comes.
            // SAFETY: the writer is writing, and nothing is appended to the input any more, since
            // the recorder let go of it.
            unsafe { writing.video.markAsFinished() };
        }
        writing.complete(queue, kept, done);
    }

    /// Discards the file, which the writer removes, unless the capture has started, which it has
    /// once the writer took audio and video; says whether nothing is recorded.
    #[expect(
        unsafe_code,
        reason = "cancelling a writer is an FFI call objc2 marks unsafe"
    )]
    fn discard(&self) -> bool {
        if *self.heard.borrow() && self.frames.borrow().is_some() {
            return false;
        }
        let Some(writing) = self.writing.lock().take() else {
            return true;
        };
        // SAFETY: cancelling is allowed in any state, and nothing appends afterwards.
        unsafe { writing.writer.cancelWriting() };
        // A writer that already failed leaves its partial file behind when cancelled.
        match std::fs::remove_file(&writing.path) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => tracing::warn!(?err, "failed to remove the video of a failed capture"),
        }
        true
    }
}

/// How long `sample` plays, in nanoseconds; zero when it does not say.
#[expect(
    unsafe_code,
    reason = "reading a sample's duration is an FFI call objc2 marks unsafe"
)]
fn sample_length(sample: &CMSampleBuffer) -> u64 {
    // SAFETY: the sample is valid for the call.
    let duration = unsafe { sample.duration() };
    clock::nanos(duration)
        .and_then(|nanos| u64::try_from(nanos).ok())
        .unwrap_or(0)
}

/// A copy of `sample` that starts at host-clock time `at`.
#[expect(
    unsafe_code,
    reason = "reading and copying a sample's timing are FFI calls objc2 marks unsafe"
)]
fn retimed(sample: &CMSampleBuffer, at: u64) -> Option<CFRetained<CMSampleBuffer>> {
    // SAFETY: the invalid time is a constant.
    let invalid = unsafe { kCMTimeInvalid };
    let mut timing = CMSampleTimingInfo {
        duration: invalid,
        presentationTimeStamp: invalid,
        decodeTimeStamp: invalid,
    };
    // SAFETY: the sample is valid, and `timing` is a valid place for its first entry.
    if unsafe { sample.sample_timing_info(0, NonNull::from(&mut timing)) } != 0 {
        return None;
    }
    timing.presentationTimeStamp = cm_time(at)?;
    timing.decodeTimeStamp = invalid;
    let mut copy = std::ptr::null_mut();
    // SAFETY: one timing entry applies to every sample, as it does in the original, and `copy`
    // is a valid place for the new sample.
    let status = unsafe {
        CMSampleBuffer::create_copy_with_new_timing(
            None,
            sample,
            1,
            &raw const timing,
            NonNull::from(&mut copy),
        )
    };
    if status != 0 {
        return None;
    }
    let copy = NonNull::new(copy)?;
    // SAFETY: on success the caller owns the new sample, once.
    Some(unsafe { CFRetained::from_raw(copy) })
}

/// A host-clock time in nanoseconds as a `CMTime`.
fn cm_time(at: u64) -> Option<CMTime> {
    // SAFETY: making a CMTime from a value and a timescale has no preconditions.
    #[expect(
        unsafe_code,
        reason = "making a CMTime is an FFI call objc2 marks unsafe"
    )]
    let time = unsafe { CMTime::new(i64::try_from(at).ok()?, NANOS) };
    Some(time)
}

/// Whether a screen sample carries a complete new frame, rather than an idle, blank or
/// suspended update.
#[expect(
    unsafe_code,
    reason = "reading sample attachments and the status key are FFI that Rust declares unsafe"
)]
fn is_complete(sample: &CMSampleBuffer) -> bool {
    // SAFETY: the sample is valid for the call, and its attachments are dictionaries.
    let Some(attachments) = (unsafe { sample.sample_attachments_array(false) }) else {
        return false;
    };
    // SAFETY: ScreenCaptureKit's attachments array holds string-keyed dictionaries.
    let attachments = unsafe { attachments.cast_unchecked::<CFDictionary<CFString, CFNumber>>() };
    let Some(info) = attachments.get(0) else {
        return false;
    };
    // SAFETY: ScreenCaptureKit sets this constant when it loads, and `NSString` is toll-free
    // bridged to `CFString`.
    let key =
        unsafe { &*std::ptr::from_ref::<NSString>(SCStreamFrameInfoStatus).cast::<CFString>() };
    info.get(key)
        .and_then(|status| status.as_isize())
        .is_some_and(|status| status == SCFrameStatus::Complete.0)
}

impl Image {
    /// Copies the pixels out of `buffer`; `None` when Core Video refuses to lock it.
    #[expect(
        unsafe_code,
        reason = "locking and reading a pixel buffer are FFI calls that Rust declares unsafe"
    )]
    fn copy(buffer: CFRetained<CVPixelBuffer>) -> Option<Self> {
        // SAFETY: `buffer` is a valid pixel buffer, unlocked below with the same flags.
        if unsafe { CVPixelBufferLockBaseAddress(&buffer, CVPixelBufferLockFlags::ReadOnly) } != 0 {
            return None;
        }
        let (stride, height) = (
            CVPixelBufferGetBytesPerRow(&buffer),
            CVPixelBufferGetHeight(&buffer),
        );
        let base = CVPixelBufferGetBaseAddress(&buffer)
            .cast::<u8>()
            .cast_const();
        let pixels = (!base.is_null()).then(|| {
            // SAFETY: the locked buffer holds `stride * height` bytes at `base` until unlocked.
            Arc::from(unsafe { std::slice::from_raw_parts(base, stride * height) })
        });
        // SAFETY: the buffer was locked above with these flags.
        unsafe { CVPixelBufferUnlockBaseAddress(&buffer, CVPixelBufferLockFlags::ReadOnly) };
        Some(Self {
            width: u32::try_from(CVPixelBufferGetWidth(&buffer)).ok()?,
            height: u32::try_from(height).ok()?,
            stride,
            pixels: pixels?,
            buffer,
        })
    }
}

/// A stream and the object that receives its samples, which the stream does not keep alive.
struct Stream {
    stream: Retained<SCStream>,
    #[expect(
        dead_code,
        reason = "kept only so the stream's delegate and outputs stay alive"
    )]
    output: Retained<StreamOutput>,
}

// SAFETY: across threads the stream is only started and stopped, which ScreenCaptureKit allows
// from any thread, and the output is only kept alive; its methods run on the capture queue.
#[expect(unsafe_code, reason = "ScreenCaptureKit objects carry no Send marker")]
unsafe impl Send for Stream {}
// SAFETY: as above.
#[expect(unsafe_code, reason = "ScreenCaptureKit objects carry no Sync marker")]
unsafe impl Sync for Stream {}

/// What ScreenCaptureKit listed, handed from its completion handler to the capture.
struct Shared {
    display: Retained<SCDisplay>,
    /// The recording pill's window, if macOS lists it.
    pill: Option<Retained<SCWindow>>,
}

// SAFETY: a listed display or window is an immutable description, read only for its ID and to
// build a content filter.
#[expect(unsafe_code, reason = "ScreenCaptureKit objects carry no Send marker")]
unsafe impl Send for Shared {}

impl Writing {
    /// Hands the writer the sound that waits, as far as it takes it; says whether it took any.
    #[expect(
        unsafe_code,
        reason = "appending a sample is an FFI call objc2 marks unsafe"
    )]
    fn write_sound(&mut self) -> bool {
        let waited = self.sound.len();
        while let Some(sample) = self.sound.front() {
            // SAFETY: the input belongs to a writer whose session has started, and the sample is
            // valid.
            let taken = unsafe {
                self.audio.isReadyForMoreMediaData() && self.audio.appendSampleBuffer(sample)
            };
            if !taken {
                break;
            }
            self.sound.pop_front();
        }
        self.sound.len() < waited
    }

    /// Whether the writer still takes samples, which it stops doing for good once it has failed.
    #[expect(
        unsafe_code,
        reason = "reading the writer's state is an FFI call objc2 marks unsafe"
    )]
    fn is_running(&self) -> bool {
        // SAFETY: reading the writer's status has no preconditions.
        unsafe { self.writer.status() == AVAssetWriterStatus::Writing }
    }

    /// Writes the sound that waits, looking again on `queue` every frame interval until the
    /// writer has taken all of it or failed, and then ends the file at `kept`, or at its last frame
    /// when that is later, and answers `done`.
    #[expect(
        unsafe_code,
        reason = "ending a session and finishing a writer are FFI calls objc2 marks unsafe"
    )]
    fn complete(
        mut self,
        queue: &DispatchRetained<DispatchQueue>,
        kept: u64,
        done: oneshot::Sender<eyre::Result<Option<u64>>>,
    ) {
        self.write_sound();
        if !self.is_running() {
            // A writer that has failed throws when it is asked to finish; the file holds what it
            // wrote until then.
            // SAFETY: reading the writer's error has no preconditions.
            let reason = describe(unsafe { self.writer.error() }.as_deref());
            if done
                .send(Err(eyre::eyre!("failed to finish the video: {reason}")))
                .is_err()
            {
                tracing::debug!("nobody waited for the file");
            }
            return;
        }
        if !self.sound.is_empty()
            && let Ok(soon) = DispatchTime::try_from(Duration::from_secs(1) / FRAMES_PER_SECOND)
        {
            let again = DispatchRetained::clone(queue);
            if queue
                .after(soon, move || self.complete(&again, kept, done))
                .is_err()
            {
                tracing::warn!("failed to schedule the end of the video");
            }
            return;
        }
        // The file ends where the timeline does, with the audio taken before it, even when the
        // last frame came earlier; a frame stamped up to a millisecond later, on the frames'
        // grid, moves it on to that frame.
        let end_at = self.last.as_ref().map(|(_, at)| kept.max(*at));
        if let Some(end) = end_at.and_then(cm_time) {
            // SAFETY: the session started, and `end` is past every sample's time.
            unsafe { self.writer.endSessionAtSourceTime(end) };
        }
        let writer = self.writer;
        let finished = Retained::clone(&writer);
        let done = Mutex::new(Some(done));
        let handler = RcBlock::new(move || {
            // SAFETY: reading the writer's status and error has no preconditions.
            let result = if unsafe { finished.status() } == AVAssetWriterStatus::Completed {
                Ok(end_at)
            } else {
                Err(eyre::eyre!(
                    "failed to finish the video: {}",
                    describe(unsafe { finished.error() }.as_deref())
                ))
            };
            if let Some(done) = done.lock().take()
                && done.send(result).is_err()
            {
                tracing::debug!("nobody waited for the file");
            }
        });
        // SAFETY: the writer copies the handler; it marks the inputs finished itself.
        unsafe { writer.finishWritingWithCompletionHandler(&handler) };
    }

    /// Creates the file and the writer: H.264 video of `video`'s size and AAC microphone audio.
    #[expect(
        unsafe_code,
        reason = "AVFoundation's constructors and its constant names are FFI that Rust declares \
                  unsafe"
    )]
    fn new(path: &std::path::Path, video: VideoSize) -> eyre::Result<Self> {
        // SAFETY: AVFoundation sets these constants when it loads and never changes them.
        let names = unsafe {
            (
                AVFileTypeQuickTimeMovie,
                AVMediaTypeVideo,
                AVMediaTypeAudio,
                AVVideoCodecKey,
                AVVideoCodecTypeH264,
                AVVideoWidthKey,
                AVVideoHeightKey,
                AVFormatIDKey,
                AVSampleRateKey,
                AVNumberOfChannelsKey,
            )
        };
        let (
            Some(quicktime),
            Some(video_type),
            Some(audio_type),
            Some(codec_key),
            Some(h264),
            Some(width_key),
            Some(height_key),
            Some(format_key),
            Some(rate_key),
            Some(channels_key),
        ) = names
        else {
            eyre::bail!("AVFoundation is missing a constant screenyap needs");
        };
        let url = NSURL::from_file_path(path).ok_or_eyre("the video's path is not a file URL")?;
        // Writing an MPEG-4 file in fragments, the writer soon fails (ADR 58).
        // SAFETY: the URL names a file, and the type is one AVFoundation defines.
        let writer = unsafe {
            AVAssetWriter::initWithURL_fileType_error(AVAssetWriter::alloc(), &url, quicktime)
        }
        .map_err(|err| eyre::eyre!("failed to create the video: {}", describe(Some(&err))))?;

        let width = NSNumber::numberWithUnsignedInt(video.width);
        let height = NSNumber::numberWithUnsignedInt(video.height);
        let video_settings = NSDictionary::<NSString, AnyObject>::from_slices(
            &[codec_key, width_key, height_key],
            &[h264.as_ref(), width.as_ref(), height.as_ref()],
        );
        let format = NSNumber::numberWithUnsignedInt(kAudioFormatMPEG4AAC);
        let rate = NSNumber::numberWithDouble(SAMPLE_RATE);
        let channels = NSNumber::numberWithUnsignedInt(CHANNELS);
        let audio_settings = NSDictionary::<NSString, AnyObject>::from_slices(
            &[format_key, rate_key, channels_key],
            &[format.as_ref(), rate.as_ref(), channels.as_ref()],
        );
        // SAFETY: the settings use AVFoundation's keys with values of the documented types.
        let (video_input, audio_input) = unsafe {
            (
                AVAssetWriterInput::initWithMediaType_outputSettings(
                    AVAssetWriterInput::alloc(),
                    video_type,
                    Some(&video_settings),
                ),
                AVAssetWriterInput::initWithMediaType_outputSettings(
                    AVAssetWriterInput::alloc(),
                    audio_type,
                    Some(&audio_settings),
                ),
            )
        };
        // SAFETY: the inputs are new, and the writer has not started.
        unsafe {
            writer.setMovieTimeScale(MILLISECONDS);
            // A fragment every second, so a file cut off at any point plays up to its last one.
            writer.setMovieFragmentInterval(CMTime::new(1, 1));
            video_input.setMediaTimeScale(MILLISECONDS);
            video_input.setExpectsMediaDataInRealTime(true);
            audio_input.setExpectsMediaDataInRealTime(true);
            eyre::ensure!(
                writer.canAddInput(&video_input) && writer.canAddInput(&audio_input),
                "the video file refuses a video or an audio track"
            );
            writer.addInput(&video_input);
            writer.addInput(&audio_input);
        }
        // SAFETY: the input is attached to a writer that has not started, and no source
        // attributes are given, so the adaptor takes the stream's buffers as they are.
        let adaptor = unsafe {
            AVAssetWriterInputPixelBufferAdaptor::initWithAssetWriterInput_sourcePixelBufferAttributes(
                AVAssetWriterInputPixelBufferAdaptor::alloc(),
                &video_input,
                None,
            )
        };
        // SAFETY: the writer has its inputs and has not started.
        if !unsafe { writer.startWriting() } {
            eyre::bail!(
                "failed to start writing the video: {}",
                describe(unsafe { writer.error() }.as_deref())
            );
        }
        Ok(Self {
            writer,
            video: video_input,
            adaptor,
            audio: audio_input,
            sound: VecDeque::new(),
            start: None,
            waiting: None,
            last: None,
            path: path.to_owned(),
        })
    }
}

/// What ScreenCaptureKit lists for `display` and the recording pill's window.
async fn shareable_display(display: Display, pill: Option<CGWindowID>) -> eyre::Result<Shared> {
    request_display(display, pill)
        .await
        .map_err(|_| eyre::eyre!("the displays were never listed by ScreenCaptureKit"))?
}

/// Asks ScreenCaptureKit for the display `display` and the window `pill`; the handler, which may
/// not cross threads, lives only for the call.
#[expect(
    unsafe_code,
    reason = "listing shareable content is an FFI call objc2 marks unsafe"
)]
fn request_display(
    display: Display,
    pill: Option<CGWindowID>,
) -> oneshot::Receiver<eyre::Result<Shared>> {
    let (answer, reply) = oneshot::channel();
    let answer = Mutex::new(Some(answer));
    let handler = RcBlock::new(
        move |content: *mut SCShareableContent, error: *mut NSError| {
            // SAFETY: the handler gets a valid content object or error, or null, which it retains
            // to keep past the call.
            let (content, error) = unsafe { (Retained::retain(content), Retained::retain(error)) };
            let found = match content {
                // SAFETY: reading the ID of a display or a window has no preconditions.
                Some(content) => unsafe { content.displays() }
                    .iter()
                    .find(|candidate| unsafe { candidate.displayID() } == display.id)
                    .map(|display| Shared {
                        display,
                        pill: unsafe { content.windows() }
                            .iter()
                            .find(|candidate| Some(unsafe { candidate.windowID() }) == pill),
                    })
                    .ok_or_else(|| eyre::eyre!("the display to record is not shareable")),
                None => Err(eyre::eyre!(
                    "macOS refused to share the screen: {}; allow screenyap under System Settings > \
                 Privacy & Security > Screen & System Audio Recording",
                    describe(error.as_deref())
                )),
            };
            if let Some(answer) = answer.lock().take()
                && answer.send(found).is_err()
            {
                tracing::debug!("nobody waited for the shareable displays");
            }
        },
    );
    // SAFETY: ScreenCaptureKit copies the handler and calls it once.
    unsafe { SCShareableContent::getShareableContentWithCompletionHandler(&handler) };
    reply
}

/// Creates the stream of `source`, in points of the display, scaled to `video`, with the screen
/// and the microphone delivered to `recorder` on `queue`.
#[expect(
    unsafe_code,
    reason = "configuring and creating a stream are FFI calls objc2 marks unsafe"
)]
fn open_stream(
    shared: &Shared,
    source: CGRect,
    video: VideoSize,
    queue: &DispatchQueue,
    recorder: &Arc<Recorder>,
) -> eyre::Result<Stream> {
    let output = StreamOutput::new(Arc::clone(recorder));
    // SAFETY: every setter gets a value of its documented type on a new configuration, and the
    // stream gets a filter, a configuration and a delegate that outlive it.
    let stream = unsafe {
        let filter = SCContentFilter::initWithDisplay_excludingWindows(
            SCContentFilter::alloc(),
            &shared.display,
            &NSArray::from_retained_slice(shared.pill.as_slice()),
        );
        let config = SCStreamConfiguration::new();
        config.setSourceRect(source);
        config.setWidth(usize::try_from(video.width)?);
        config.setHeight(usize::try_from(video.height)?);
        config.setScalesToFit(true);
        config.setPixelFormat(kCVPixelFormatType_32BGRA);
        config.setMinimumFrameInterval(CMTime::new(1, i32::try_from(FRAMES_PER_SECOND)?));
        config.setQueueDepth(QUEUE_DEPTH);
        config.setShowsCursor(true);
        config.setCapturesAudio(false);
        config.setCaptureMicrophone(true);
        SCStream::initWithFilter_configuration_delegate(
            SCStream::alloc(),
            &filter,
            &config,
            Some(ProtocolObject::from_ref(&*output)),
        )
    };
    for kind in [SCStreamOutputType::Screen, SCStreamOutputType::Microphone] {
        // SAFETY: the output outlives the stream, and the queue is serial.
        unsafe {
            stream.addStreamOutput_type_sampleHandlerQueue_error(
                ProtocolObject::from_ref(&*output),
                kind,
                Some(queue),
            )
        }
        .map_err(|err| eyre::eyre!("failed to receive the capture: {}", describe(Some(&err))))?;
    }
    Ok(Stream { stream, output })
}

/// Starts `stream` and waits until ScreenCaptureKit confirms it.
#[expect(
    unsafe_code,
    reason = "starting a stream is an FFI call objc2 marks unsafe"
)]
async fn start_stream(stream: &Stream) -> eyre::Result<()> {
    // SAFETY: ScreenCaptureKit copies the handler and calls it once.
    request(|handler| unsafe {
        stream
            .stream
            .startCaptureWithCompletionHandler(Some(handler));
    })
    .await
    .map_err(|_| eyre::eyre!("the capture was never started by ScreenCaptureKit"))?
    .map_err(|reason| {
        eyre::eyre!(
            "macOS refused to record the screen: {reason}; allow screenyap under System \
                 Settings > Privacy & Security > Screen & System Audio Recording and Microphone"
        )
    })
}

/// Stops `stream` and waits until ScreenCaptureKit confirms it.
#[expect(
    unsafe_code,
    reason = "stopping a stream is an FFI call objc2 marks unsafe"
)]
async fn stop_stream(stream: &Stream) -> eyre::Result<()> {
    // SAFETY: ScreenCaptureKit copies the handler and calls it once.
    request(|handler| unsafe {
        stream
            .stream
            .stopCaptureWithCompletionHandler(Some(handler));
    })
    .await
    .map_err(|_| eyre::eyre!("the capture was never stopped by ScreenCaptureKit"))?
    .map_err(|reason| eyre::eyre!("{reason}"))
}

/// Makes `call` with a completion handler, and returns where the handler reports whether it got
/// an error; the handler, which may not cross threads, lives only for the call.
fn request(
    call: impl FnOnce(&block2::DynBlock<dyn Fn(*mut NSError)>),
) -> oneshot::Receiver<Result<(), String>> {
    let (answer, reply) = oneshot::channel();
    let answer = Mutex::new(Some(answer));
    let handler = RcBlock::new(move |error: *mut NSError| {
        // SAFETY: the handler gets a valid error or null.
        #[expect(unsafe_code, reason = "the handler's error is a raw pointer")]
        let error = unsafe { error.as_ref() };
        let result = match error {
            Some(error) => Err(describe(Some(error))),
            None => Ok(()),
        };
        if let Some(answer) = answer.lock().take()
            && answer.send(result).is_err()
        {
            tracing::debug!("nobody waited for ScreenCaptureKit");
        }
    });
    call(&handler);
    reply
}

/// What an error says, or that there was none.
///
/// Its text is often only "The operation could not be completed", so the codes of the error and of
/// what caused it follow.
fn describe(error: Option<&NSError>) -> String {
    let Some(error) = error else {
        return "no reason given".to_owned();
    };
    let code = |error: &NSError| format!("{} {}", error.domain(), error.code());
    let mut codes = vec![code(error)];
    codes.extend(error.underlyingErrors().iter().map(|cause| code(&cause)));
    format!("{} ({})", error.localizedDescription(), codes.join(", "))
}

define_class!(
    // SAFETY: `NSObject` has no subclassing requirements, and `StreamOutput` does not implement
    // `Drop`.
    #[unsafe(super = NSObject)]
    #[name = "ScreenyapStreamOutput"]
    #[ivars = Arc<Recorder>]
    struct StreamOutput;

    // SAFETY: `NSObjectProtocol` has no safety requirements.
    unsafe impl NSObjectProtocol for StreamOutput {}

    // SAFETY: the method's signature matches the protocol's.
    unsafe impl SCStreamOutput for StreamOutput {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        fn did_output(&self, stream: &SCStream, sample: &CMSampleBuffer, kind: SCStreamOutputType) {
            match kind {
                SCStreamOutputType::Screen => self.ivars().video(stream, sample),
                SCStreamOutputType::Microphone => self.ivars().audio(stream, sample),
                _ => {}
            }
        }
    }

    // SAFETY: the method's signature matches the protocol's.
    unsafe impl SCStreamDelegate for StreamOutput {
        #[unsafe(method(stream:didStopWithError:))]
        fn did_stop(&self, _stream: &SCStream, error: &NSError) {
            self.ivars().fail(&describe(Some(error)));
        }
    }
);

impl StreamOutput {
    fn new(recorder: Arc<Recorder>) -> Retained<Self> {
        let this = Self::alloc().set_ivars(recorder);
        // SAFETY: `NSObject`'s `init` is the designated initializer.
        #[expect(
            unsafe_code,
            reason = "calling a superclass initializer is a raw message send"
        )]
        unsafe {
            msg_send![super(this), init]
        }
    }
}
