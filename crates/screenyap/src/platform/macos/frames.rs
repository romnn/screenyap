//! Frames read back from a finished recording's video, through `AVFoundation`.

use std::path::Path;
use std::time::Duration;

use color_eyre::eyre::{self, OptionExt as _};
use objc2::rc::autoreleasepool;
use objc2_av_foundation::{AVAssetImageGenerator, AVURLAsset};
use objc2_core_foundation::{CFRetained, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGColorSpace, CGContext, CGImage, CGImageAlphaInfo, CGImageByteOrderInfo,
};
use objc2_core_media::{CMTime, kCMTimeZero};
use objc2_foundation::{NSString, NSURL};

use super::clock;
use crate::video::Frame;

/// What `each` makes of the frame of `video` on screen at each of `times`, which are in order,
/// given the time it was wanted for; a time past the end of the video gets no frame.
///
/// Only what `each` returns is kept, so a reader that wants a small part of each frame, or saves
/// each one as it comes, never holds several whole ones.
///
/// # Errors
///
/// Returns an error when the video's path is not UTF-8 or a decoded frame cannot be drawn.
pub fn read_frames<T>(
    video: &Path,
    times: &[Duration],
    each: impl FnMut(Duration, Frame) -> T,
) -> eyre::Result<Vec<T>> {
    // The reading runs on a blocking thread with no pool of its own, so the Objective-C objects
    // it makes are released here rather than piling up take after take.
    autoreleasepool(|_| read(video, times, each))
}

#[expect(
    unsafe_code,
    reason = "AVFoundation's image generator is reached through calls objc2 marks unsafe"
)]
fn read<T>(
    video: &Path,
    times: &[Duration],
    mut each: impl FnMut(Duration, Frame) -> T,
) -> eyre::Result<Vec<T>> {
    let path = video.to_str().ok_or_eyre("the video's path is not UTF-8")?;
    let url = NSURL::fileURLWithPath(&NSString::from_str(path));
    // SAFETY: the URL is a file URL and no options are passed.
    let asset = unsafe { AVURLAsset::URLAssetWithURL_options(&url, None) };
    // SAFETY: the asset is a live AVAsset, and the setters take plain values.
    let generator = unsafe {
        let generator = AVAssetImageGenerator::assetImageGeneratorWithAsset(&asset);
        generator.setRequestedTimeToleranceBefore(kCMTimeZero);
        generator.setRequestedTimeToleranceAfter(kCMTimeZero);
        generator
    };
    let mut frames = Vec::with_capacity(times.len());
    for &time in times {
        let nanos = i64::try_from(time.as_nanos())?;
        // SAFETY: a CMTime is plain data, and one second is 10⁹ nanoseconds.
        let requested = unsafe { CMTime::new(nanos, 1_000_000_000) };
        // SAFETY: kCMTimeZero is an immutable constant.
        let mut actual = unsafe { kCMTimeZero };
        // The synchronous call is the point: this runs on a blocking thread of its own.
        // SAFETY: `actual` is a valid place for the time of the frame returned.
        #[expect(
            deprecated,
            reason = "the asynchronous variant would only be waited on here"
        )]
        let image =
            unsafe { generator.copyCGImageAtTime_actualTime_error(requested, &raw mut actual) };
        let Ok(image) = image else {
            // A time past the end of the video, or a frame that failed to decode, has no tile.
            continue;
        };
        let at = clock::nanos(actual)
            .and_then(|nanos| u64::try_from(nanos).ok())
            .map_or(time, Duration::from_nanos);
        frames.push(each(time, bitmap(&image, at)?));
    }
    Ok(frames)
}

/// `image` drawn into a frame of blue, green, red and unused bytes.
#[expect(
    unsafe_code,
    reason = "creating a bitmap context over our buffer is an FFI call"
)]
fn bitmap(image: &CGImage, at: Duration) -> eyre::Result<Frame> {
    let width = CGImage::width(Some(image));
    let height = CGImage::height(Some(image));
    let stride = width * 4;
    let mut pixels = vec![0_u8; stride * height];
    let space = CGColorSpace::new_device_rgb().ok_or_eyre("no RGB color space")?;
    // Little-endian 32-bit pixels with the alpha byte unused and first are BGRx in memory.
    let info = CGImageAlphaInfo::NoneSkipFirst.0 | CGImageByteOrderInfo::Order32Little.0;
    {
        // SAFETY: `pixels` holds `stride * height` bytes and outlives the context, which this
        // block drops before them.
        let context: CFRetained<CGContext> = unsafe {
            CGBitmapContextCreate(
                pixels.as_mut_ptr().cast(),
                width,
                height,
                8,
                stride,
                Some(&space),
                info,
            )
        }
        .ok_or_eyre("failed to create a bitmap for a video frame")?;
        #[expect(
            clippy::cast_precision_loss,
            reason = "a frame's sides are far below f64's exact integer range"
        )]
        let rect = CGRect::new(CGPoint::ZERO, CGSize::new(width as f64, height as f64));
        CGContext::draw_image(Some(&context), rect, Some(image));
    }
    Ok(Frame {
        at,
        width: u32::try_from(width)?,
        height: u32::try_from(height)?,
        stride,
        pixels: Box::new(pixels),
    })
}
