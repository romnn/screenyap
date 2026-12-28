// writer <mp4|mov|segments|plain> <file> <seconds>: writes a video as screenyap does, in real time.
import AVFoundation

let (kind, path, seconds) = (CommandLine.arguments[1], CommandLine.arguments[2], Double(CommandLine.arguments[3])!)
let url = URL(fileURLWithPath: path)
try? FileManager.default.removeItem(at: url)

final class Segments: NSObject, AVAssetWriterDelegate {
    let file: FileHandle
    var count = 0
    init(_ url: URL) { FileManager.default.createFile(atPath: url.path, contents: nil); file = try! FileHandle(forWritingTo: url) }
    func assetWriter(_ writer: AVAssetWriter, didOutputSegmentData data: Data, segmentType: AVAssetSegmentType, segmentReport: AVAssetSegmentReport?) {
        file.write(data); count += 1
    }
}

let host = CMClockGetHostTimeClock()
func now() -> CMTime { CMClockGetTime(host) }
let segments = kind == "segments" ? Segments(url) : nil
let writer = kind == "segments" ? AVAssetWriter(contentType: .mpeg4Movie) : try AVAssetWriter(url: url, fileType: kind == "mov" ? .mov : .mp4)
let size = (1024, 768)
var video = [AVVideoCodecKey: AVVideoCodecType.h264, AVVideoWidthKey: size.0, AVVideoHeightKey: size.1] as [String: Any]
if kind == "segments" { video[AVVideoCompressionPropertiesKey] = [AVVideoMaxKeyFrameIntervalDurationKey: 1] }
let videoInput = AVAssetWriterInput(mediaType: .video, outputSettings: video)
let audioInput = AVAssetWriterInput(mediaType: .audio, outputSettings: [AVFormatIDKey: kAudioFormatMPEG4AAC, AVSampleRateKey: 48000.0, AVNumberOfChannelsKey: 1])
videoInput.expectsMediaDataInRealTime = true; audioInput.expectsMediaDataInRealTime = true
videoInput.mediaTimeScale = 1000
if kind != "segments" { writer.movieTimeScale = 1000 }
if kind == "mp4" || kind == "mov" { writer.movieFragmentInterval = CMTime(value: 1, timescale: 1) }
writer.add(videoInput); writer.add(audioInput)
let adaptor = AVAssetWriterInputPixelBufferAdaptor(assetWriterInput: videoInput, sourcePixelBufferAttributes: nil)
let begun = now(), zero = kind == "segments" ? CMTime.zero : begun
if let segments {
    writer.outputFileTypeProfile = .mpeg4AppleHLS
    writer.preferredOutputSegmentInterval = CMTime(value: 1, timescale: 1)
    writer.initialSegmentStartTime = zero
    writer.delegate = segments
}
func fail(_ what: String) -> Never {
    let error = writer.error as NSError?, cause = error?.userInfo[NSUnderlyingErrorKey] as? NSError
    print("FAIL \(kind) \(what) after \(String(format: "%.2f", CMTimeGetSeconds(now() - begun))) s: \(error?.code ?? 0) \(cause?.code ?? 0)"); exit(1)
}
guard writer.startWriting() else { fail("start") }
writer.startSession(atSourceTime: zero)

var format: CMAudioFormatDescription?
var stream = AudioStreamBasicDescription(mSampleRate: 48000, mFormatID: kAudioFormatLinearPCM, mFormatFlags: kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked, mBytesPerPacket: 4, mFramesPerPacket: 1, mBytesPerFrame: 4, mChannelsPerFrame: 1, mBitsPerChannel: 32, mReserved: 0)
CMAudioFormatDescriptionCreate(allocator: nil, asbd: &stream, layoutSize: 0, layout: nil, magicCookieSize: 0, magicCookie: nil, extensions: nil, formatDescriptionOut: &format)
func sound(_ index: Int) -> CMSampleBuffer {
    var block: CMBlockBuffer?, sample: CMSampleBuffer?
    CMBlockBufferCreateWithMemoryBlock(allocator: nil, memoryBlock: nil, blockLength: 1920, blockAllocator: nil, customBlockSource: nil, offsetToData: 0, dataLength: 1920, flags: kCMBlockBufferAssureMemoryNowFlag, blockBufferOut: &block)
    var wave = (0..<480).map { Float(sin(Double(index * 480 + $0) * 0.05)) * 0.2 }
    CMBlockBufferReplaceDataBytes(with: &wave, blockBuffer: block!, offsetIntoDestination: 0, dataLength: 1920)
    CMAudioSampleBufferCreateReadyWithPacketDescriptions(allocator: nil, dataBuffer: block!, formatDescription: format!, sampleCount: 480, presentationTimeStamp: zero + CMTime(value: CMTimeValue(index * 480), timescale: 48000), packetDescriptions: nil, sampleBufferOut: &sample)
    return sample!
}
func picture(_ index: Int) -> CVPixelBuffer {
    var buffer: CVPixelBuffer?
    CVPixelBufferCreate(nil, size.0, size.1, kCVPixelFormatType_32BGRA, [kCVPixelBufferIOSurfacePropertiesKey: [:]] as CFDictionary, &buffer)
    CVPixelBufferLockBaseAddress(buffer!, [])
    let base = CVPixelBufferGetBaseAddress(buffer!)!, stride = CVPixelBufferGetBytesPerRow(buffer!)
    memset(base, 90, stride * size.1)
    for row in 0..<200 { memset(base + (100 + row) * stride + (index % 200) * 16, Int32((index * 7 + row) % 256), 400) }
    CVPixelBufferUnlockBaseAddress(buffer!, [])
    return buffer!
}
var (frames, sounds, last) = (0, 0, -1.0)
while true {
    let elapsed = CMTimeGetSeconds(now() - begun)
    if elapsed >= seconds { break }
    if writer.status == .failed { fail("while recording") }
    let at = (elapsed * 1000).rounded(.down) / 1000
    if at > last, videoInput.isReadyForMoreMediaData {
        if !adaptor.append(picture(frames), withPresentationTime: zero + CMTime(value: CMTimeValue(at * 1000), timescale: 1000)) { fail("at a picture") }
        frames += 1; last = at
    }
    while Double(sounds) * 0.01 < elapsed, audioInput.isReadyForMoreMediaData {
        if !audioInput.append(sound(sounds)) { fail("at a sound") }
        sounds += 1
    }
    usleep(useconds_t(12000 + Int.random(in: 0...9000)))
}
videoInput.markAsFinished(); audioInput.markAsFinished()
if kind != "segments" { writer.endSession(atSourceTime: zero + CMTime(value: CMTimeValue(seconds * 1000), timescale: 1000)) }
let done = DispatchSemaphore(value: 0)
writer.finishWriting { done.signal() }
done.wait()
if writer.status != .completed { fail("while finishing") }
print("ok \(kind) \(frames) pictures")
