import AVFoundation
import AudioToolbox
import CoreGraphics
import CoreImage
import CoreMedia
import Foundation
import QuartzCore
import VideoToolbox

enum VideoFitMode: String, CaseIterable, Identifiable {
    case fill = "fill"
    case fit = "fit"
    case stretch = "stretch"

    var id: String { rawValue }

    var label: String {
        switch self {
        case .fill: return "铺满"
        case .fit: return "原比例"
        case .stretch: return "拉伸"
        }
    }

    var symbol: String {
        switch self {
        case .fill: return "arrow.up.left.and.arrow.down.right.square"
        case .fit: return "rectangle.inset.filled"
        case .stretch: return "arrow.left.and.right.square"
        }
    }

    var videoGravity: AVLayerVideoGravity {
        switch self {
        case .fill: return .resizeAspectFill
        case .fit: return .resizeAspect
        case .stretch: return .resize
        }
    }
}

struct StreamTelemetry: Sendable {
    var connected: Bool = false
    var codec: String = ""
    var width: Int = 0
    var height: Int = 0
    var fps: Int = 0
    var kbps: Int = 0
    var statusText: String = "连接中"
    var isError: Bool = false
    var progress: Int = 0
    var stageText: String = ""
    var phaseStartedAt: Double = 0
}

/// Zero-copy Apple Silicon hardware video pipeline + optional low-latency RTSP audio output:
/// Local go2rtc RTSP/TCP -> RFC 7798 (HEVC) / RFC 6184 (H264) -> CMBlockBuffer -> AVSampleBufferDisplayLayer.
/// Audio track (Opus / PCMA / PCMU / AAC / L16) decodes on demand only when unmuted (zero CoreAudio overhead when muted).
final class RTSPStreamPlayer: @unchecked Sendable {
    enum CodecKind {
        case unknown
        case h265
        case h264
    }

    enum AudioCodecKind: Equatable {
        case none
        case pcma(sampleRate: Double, channels: UInt32)
        case pcmu(sampleRate: Double, channels: UInt32)
        case opus(sampleRate: Double, channels: UInt32)
        case aac(sampleRate: Double, channels: UInt32, sizeLength: Int, indexLength: Int)
        case l16(sampleRate: Double, channels: UInt32, littleEndian: Bool)
    }

    let displayLayer: AVSampleBufferDisplayLayer
    private let queue: DispatchQueue
    private let audioOutput: RTSPAudioOutput
    private let stateLock = NSLock()
    private let retryWakeSem = DispatchSemaphore(value: 0)

    private var streamURL: String = ""
    private var sockFD: Int32 = -1
    private var isStopped: Bool = true
    private var audioMuted: Bool = true
    private var generation: UInt64 = 0

    // SDP & Codec state
    private var codec: CodecKind = .unknown
    private var videoPayloadType: UInt8 = 96
    private var videoChannel: UInt8 = 0
    private var audioCodec: AudioCodecKind = .none
    private var audioPayloadType: UInt8 = 0
    private var audioChannel: UInt8 = 2
    private var hasAudioChannel: Bool = false
    private var vpsData: Data?
    private var spsData: Data?
    private var ppsData: Data?
    private var formatDesc: CMVideoFormatDescription?
    private var waitingForKeyframe: Bool = true

    // RTP reassembly buffers (zero-allocation pre-reserved byte arrays)
    private var fuBuffer: [UInt8] = []
    private var fuActive = false
    private var lastRTPSeq: UInt16 = 0
    private var hasLastRTPSeq = false
    private var currentTimestamp: UInt32 = 0
    private var hasTimestamp = false
    private var auBuffer: [UInt8] = []
    private var auHasKeyframe = false
    private var lastEmittedTelemetry: StreamTelemetry?

    // Telemetry counters
    private var frameCountWindow: Int = 0
    private var byteCountWindow: Int = 0
    private var lastStatsTime: CFAbsoluteTime = CFAbsoluteTimeGetCurrent()
    private var lastFrameTime: CFAbsoluteTime = 0
    private var hasEverDisplayedFrame: Bool = false
    private var silentSwitchActive: Bool = false
    private var needsFlushBeforeNextFrame: Bool = false
    private var currentWidth: Int = 0
    private var currentHeight: Int = 0

    // Hardware CMTimebase PTS pacing for >=4x fast-forward SD playback (absorbs 200ms+ SD seek bursts)
    private var pacedPlayback: Bool = false
    private var pacedTimebase: CMTimebase?
    private var pacedHasRTPTS: Bool = false
    private var pacedLastRTPTS: UInt32 = 0
    private var pacedAccum90k: Int64 = 0
    private var pacedFrameCount: Int = 0
    private let pacedTargetBuffer90k: Int64 = 19_800 // 220ms jitter cushion at 90kHz

    // Optional zero-CPU passthrough MP4 recording via AVAssetWriter
    private struct GOPSample {
        let sample: CMSampleBuffer
        let rtpTS: UInt32
        let isKey: Bool
        let bytes: Int
    }
    private var assetWriter: AVAssetWriter?
    private var writerInput: AVAssetWriterInput?
    private var writerStarted = false
    private var recordingURL: URL?
    private var isRecording = false
    private var recLastRTPTS: UInt32 = 0
    private var recAccum90k: Int64 = 0
    private var recHasRTPTS = false
    private var gopSamples: [GOPSample] = []
    private var gopBytes: Int = 0
    private var gopComplete: Bool = false
    private let maxGOPBytes: Int = 8 * 1024 * 1024
    private let maxGOPFrames: Int = 150

    // Latest decoded-ready IDR keyframe sample for instant hardware VideoToolbox snapshots & iOS Widgets
    private var latestKeyframeSample: CMSampleBuffer?
    private var latestKeyframeFmt: CMVideoFormatDescription?
    private static let snapshotCIContext = CIContext(options: [.useSoftwareRenderer: false])

    var onTelemetry: (@Sendable (StreamTelemetry) -> Void)?

    init(label: String) {
        self.displayLayer = AVSampleBufferDisplayLayer()
        self.displayLayer.backgroundColor = CGColor(red: 0, green: 0, blue: 0, alpha: 1)
        self.displayLayer.videoGravity = .resizeAspectFill
        // Use .utility QoS so continuous RTP socket/NAL processing runs on Apple Silicon Efficiency Cores
        // instead of pinning high-wattage Performance Cores across 4 live streams.
        self.queue = DispatchQueue(label: "com.camdeck.rtsp.\(label)", qos: .utility)
        self.audioOutput = RTSPAudioOutput(label: label)
        self.fuBuffer.reserveCapacity(131072)
        self.auBuffer.reserveCapacity(262144)
    }

    var isMuted: Bool {
        stateLock.lock()
        let v = audioMuted
        stateLock.unlock()
        return v
    }

    var hasActiveAudioTrack: Bool {
        stateLock.lock()
        let v = hasAudioChannel
        stateLock.unlock()
        return v
    }

    func setMuted(_ muted: Bool) {
        stateLock.lock()
        let changed = (audioMuted != muted)
        audioMuted = muted
        stateLock.unlock()
        if muted && changed {
            audioOutput.stop()
        }
    }

    func setFitMode(_ mode: VideoFitMode) {
        DispatchQueue.main.async { [weak self] in
            CATransaction.begin()
            CATransaction.setDisableActions(true)
            self?.displayLayer.videoGravity = mode.videoGravity
            CATransaction.commit()
        }
    }

    func start(url: String, keepLastFrame: Bool = false, pacedPlayback: Bool = false) {
        stateLock.lock()
        generation &+= 1
        let myGen = generation
        let changedURL = (!streamURL.isEmpty && streamURL != url)
        streamURL = url
        isStopped = false
        if sockFD >= 0 {
            Darwin.shutdown(sockFD, SHUT_RDWR)
        }
        stateLock.unlock()
        retryWakeSem.signal()

        queue.async { [weak self] in
            guard let self else { return }
            let pacingChanged = (self.pacedPlayback != pacedPlayback)
            self.pacedPlayback = pacedPlayback
            if !pacedPlayback {
                self.clearPacedTimebase()
            }
            if keepLastFrame && self.hasEverDisplayedFrame {
                // Keep the previous decoded frame cleanly visible during quality/audio/speed switches
                // and flush the layer queue right before the new format's first IDR arrives.
                self.silentSwitchActive = true
                self.needsFlushBeforeNextFrame = true
            } else {
                self.silentSwitchActive = false
                self.needsFlushBeforeNextFrame = pacingChanged
                if changedURL && !keepLastFrame {
                    self.displayLayer.flushAndRemoveImage()
                    self.hasEverDisplayedFrame = false
                }
            }
            self.runLoop(url: url, gen: myGen)
        }
    }

    func stop(keepLastFrame: Bool = false) {
        stopRecording { _ in }
        stateLock.lock()
        generation &+= 1
        isStopped = true
        if sockFD >= 0 {
            Darwin.shutdown(sockFD, SHUT_RDWR)
        }
        stateLock.unlock()
        retryWakeSem.signal()
        audioOutput.stop()

        if !keepLastFrame {
            // Serialize layer flush onto self.queue so it never races with enqueue().
            queue.async { [weak self] in
                self?.hasEverDisplayedFrame = false
                self?.silentSwitchActive = false
                self?.needsFlushBeforeNextFrame = false
                self?.pacedPlayback = false
                self?.clearPacedTimebase()
                self?.displayLayer.flushAndRemoveImage()
            }
        }
    }

    private func clearPacedTimebase() {
        pacedHasRTPTS = false
        pacedLastRTPTS = 0
        pacedAccum90k = 0
        pacedFrameCount = 0
        if pacedTimebase != nil || displayLayer.controlTimebase != nil {
            displayLayer.controlTimebase = nil
            pacedTimebase = nil
        }
    }

    private func ensurePacedTimebase() -> CMTimebase? {
        if let tb = pacedTimebase {
            if displayLayer.controlTimebase !== tb {
                displayLayer.controlTimebase = tb
            }
            return tb
        }
        var tb: CMTimebase?
        let status = CMTimebaseCreateWithSourceClock(
            allocator: kCFAllocatorDefault,
            sourceClock: CMClockGetHostTimeClock(),
            timebaseOut: &tb
        )
        guard status == noErr, let tb else { return nil }
        pacedTimebase = tb
        displayLayer.controlTimebase = tb
        return tb
    }

    private func nextPacedPresentationTime(rtpTS: UInt32) -> CMTime {
        if !pacedHasRTPTS {
            pacedHasRTPTS = true
            pacedLastRTPTS = rtpTS
            pacedAccum90k = 0
            pacedFrameCount = 1
            if let tb = ensurePacedTimebase() {
                CMTimebaseSetTime(tb, time: .zero)
                CMTimebaseSetRate(tb, rate: 1.0)
            }
            return .zero
        }
        let rawDelta = Int64(UInt32(truncatingIfNeeded: rtpTS &- pacedLastRTPTS))
        pacedLastRTPTS = rtpTS
        let step: Int64
        if rawDelta <= 0 {
            step = 1_800 // 20ms minimum monotonic advance
        } else if rawDelta > 360_000 {
            step = 360_000 // 4000ms cap so 16x I-frame-only gaps (~2.8-3.1s) never fall behind
        } else {
            step = rawDelta
        }
        if pacedFrameCount == 1 {
            // Frame 0 displayed immediately at t=0; build a 220ms jitter cushion starting at frame 1.
            pacedAccum90k += pacedTargetBuffer90k + step
        } else {
            pacedAccum90k += step
        }
        pacedFrameCount += 1

        if let tb = ensurePacedTimebase() {
            let now90k = Int64(CMTimeConvertScale(CMTimebaseGetTime(tb), timescale: 90000, method: .default).value)
            let lead90k = pacedAccum90k - now90k
            if lead90k < -9_000 || lead90k > 72_000 {
                let targetNow = max(Int64(0), pacedAccum90k - pacedTargetBuffer90k)
                CMTimebaseSetTime(tb, time: CMTime(value: targetNow, timescale: 90000))
                CMTimebaseSetRate(tb, rate: 1.0)
            } else if lead90k < 10_800 {
                CMTimebaseSetRate(tb, rate: 0.95)
            } else if lead90k > 32_400 {
                CMTimebaseSetRate(tb, rate: 1.06)
            } else {
                CMTimebaseSetRate(tb, rate: 1.0)
            }
        }
        return CMTime(value: pacedAccum90k, timescale: 90000)
    }

    private func makeRetimedSample(from sample: CMSampleBuffer, pts90k: Int64, isKey: Bool) -> CMSampleBuffer? {
        var timing = CMSampleTimingInfo(
            duration: .invalid,
            presentationTimeStamp: CMTime(value: pts90k, timescale: 90000),
            decodeTimeStamp: .invalid
        )
        var copy: CMSampleBuffer?
        let status = CMSampleBufferCreateCopyWithNewTiming(
            allocator: kCFAllocatorDefault,
            sampleBuffer: sample,
            sampleTimingEntryCount: 1,
            sampleTimingArray: &timing,
            sampleBufferOut: &copy
        )
        guard status == noErr, let copy else { return nil }
        if let attachments = CMSampleBufferGetSampleAttachmentsArray(copy, createIfNecessary: true) {
            let dict = unsafeBitCast(CFArrayGetValueAtIndex(attachments, 0), to: CFMutableDictionary.self)
            CFDictionaryRemoveValue(dict, Unmanaged.passUnretained(kCMSampleAttachmentKey_DisplayImmediately).toOpaque())
            if isKey {
                CFDictionaryRemoveValue(dict, Unmanaged.passUnretained(kCMSampleAttachmentKey_NotSync).toOpaque())
            } else {
                CFDictionarySetValue(
                    dict,
                    Unmanaged.passUnretained(kCMSampleAttachmentKey_NotSync).toOpaque(),
                    Unmanaged.passUnretained(kCFBooleanTrue).toOpaque()
                )
            }
        }
        return copy
    }

    private func advanceRecPTSLocked(rtpTS: UInt32) -> Int64 {
        if !recHasRTPTS {
            recHasRTPTS = true
            recLastRTPTS = rtpTS
            recAccum90k = 0
            return 0
        }
        let rawDelta = Int64(UInt32(truncatingIfNeeded: rtpTS &- recLastRTPTS))
        recLastRTPTS = rtpTS
        // Clamp abnormal timestamp jumps (e.g. seek/reconnect) while preserving natural 90kHz frame cadence.
        let step: Int64
        if rawDelta <= 0 {
            step = 1800 // 20ms minimal monotonic advance
        } else if rawDelta > 180_000 {
            step = 3600 // 40ms fallback across large jump
        } else {
            step = rawDelta
        }
        recAccum90k += step
        return recAccum90k
    }

    func startRecording(to url: URL) -> Bool {
        stateLock.lock()
        defer { stateLock.unlock() }
        guard let fmt = (latestKeyframeFmt ?? formatDesc), !isRecording else { return false }
        try? FileManager.default.removeItem(at: url)
        do {
            let writer = try AVAssetWriter(outputURL: url, fileType: .mp4)
            writer.shouldOptimizeForNetworkUse = true
            let input = AVAssetWriterInput(mediaType: .video, outputSettings: nil, sourceFormatHint: fmt)
            input.expectsMediaDataInRealTime = true
            guard writer.canAdd(input) else { return false }
            writer.add(input)
            guard writer.startWriting() else { return false }

            self.assetWriter = writer
            self.writerInput = input
            self.recordingURL = url
            self.isRecording = true
            self.writerStarted = false
            self.recHasRTPTS = false
            self.recLastRTPTS = 0
            self.recAccum90k = 0

            // Replay the complete current compressed GOP (IDR + all subsequent P-frames in order)
            // using 90kHz RTP timestamps so recordings start cleanly with zero macroblock smearing!
            // If the GOP buffer was invalidated (cap exceeded) or backpressure interrupts mid-seed,
            // fall back cleanly to waiting for the next IDR so we never splice broken P-frame chains.
            if gopComplete && !gopSamples.isEmpty && gopSamples[0].isKey {
                writer.startSession(atSourceTime: .zero)
                var seedOK = true
                for item in gopSamples {
                    let pts90k = advanceRecPTSLocked(rtpTS: item.rtpTS)
                    guard input.isReadyForMoreMediaData,
                          let retimed = makeRetimedSample(from: item.sample, pts90k: pts90k, isKey: item.isKey),
                          input.append(retimed) else {
                        seedOK = false
                        break
                    }
                }
                if seedOK {
                    self.writerStarted = true
                } else {
                    writer.cancelWriting()
                    try? FileManager.default.removeItem(at: url)
                    let freshWriter = try AVAssetWriter(outputURL: url, fileType: .mp4)
                    freshWriter.shouldOptimizeForNetworkUse = true
                    let freshInput = AVAssetWriterInput(mediaType: .video, outputSettings: nil, sourceFormatHint: fmt)
                    freshInput.expectsMediaDataInRealTime = true
                    guard freshWriter.canAdd(freshInput) else {
                        self.assetWriter = nil
                        self.writerInput = nil
                        self.recordingURL = nil
                        self.isRecording = false
                        return false
                    }
                    freshWriter.add(freshInput)
                    guard freshWriter.startWriting() else {
                        self.assetWriter = nil
                        self.writerInput = nil
                        self.recordingURL = nil
                        self.isRecording = false
                        return false
                    }
                    self.assetWriter = freshWriter
                    self.writerInput = freshInput
                    self.writerStarted = false
                    self.recHasRTPTS = false
                    self.recLastRTPTS = 0
                    self.recAccum90k = 0
                }
            }
            return true
        } catch {
            return false
        }
    }

    func stopRecording(completion: @escaping @Sendable (URL?) -> Void) {
        stateLock.lock()
        let writer = assetWriter
        let input = writerInput
        let url = recordingURL
        let started = writerStarted
        assetWriter = nil
        writerInput = nil
        recordingURL = nil
        writerStarted = false
        isRecording = false
        stateLock.unlock()

        guard let writer else {
            completion(nil)
            return
        }
        input?.markAsFinished()
        if started {
            writer.finishWriting {
                completion(writer.status == .completed ? url : nil)
            }
        } else {
            writer.cancelWriting()
            if let url { try? FileManager.default.removeItem(at: url) }
            completion(nil)
        }
    }

    /// Hardware-decodes the latest cached H.265/H.264 IDR keyframe via Apple VideoToolbox into a CGImage.
    /// Works identically on iOS and macOS with zero ffmpeg dependency.
    func captureLatestFrameCGImage() -> CGImage? {
        stateLock.lock()
        let sample = latestKeyframeSample
        let fmt = latestKeyframeFmt
        stateLock.unlock()

        guard let sample, let fmt else { return nil }

        let dstAttrs: [CFString: Any] = [
            kCVPixelBufferPixelFormatTypeKey: kCVPixelFormatType_32BGRA
        ]
        var session: VTDecompressionSession?
        let createStatus = VTDecompressionSessionCreate(
            allocator: kCFAllocatorDefault,
            formatDescription: fmt,
            decoderSpecification: nil,
            imageBufferAttributes: dstAttrs as CFDictionary,
            outputCallback: nil,
            decompressionSessionOut: &session
        )
        guard createStatus == noErr, let session else { return nil }
        defer {
            VTDecompressionSessionInvalidate(session)
        }

        var decodedBuffer: CVImageBuffer?
        let decodeStatus = VTDecompressionSessionDecodeFrame(
            session,
            sampleBuffer: sample,
            flags: [],
            infoFlagsOut: nil
        ) { status, _, imageBuffer, _, _ in
            if status == noErr, let imageBuffer {
                decodedBuffer = imageBuffer
            }
        }
        VTDecompressionSessionWaitForAsynchronousFrames(session)
        guard decodeStatus == noErr, let pixelBuf = decodedBuffer else { return nil }

        let ciImage = CIImage(cvPixelBuffer: pixelBuf)
        return Self.snapshotCIContext.createCGImage(ciImage, from: ciImage.extent)
    }

    private func isCurrent(_ gen: UInt64) -> Bool {
        stateLock.lock()
        let ok = (!isStopped && generation == gen)
        stateLock.unlock()
        return ok
    }

    private func emitTelemetry(_ t: StreamTelemetry) {
        if let prev = lastEmittedTelemetry,
           prev.connected == t.connected &&
           prev.statusText == t.statusText &&
           prev.isError == t.isError &&
           prev.progress == t.progress &&
           prev.stageText == t.stageText &&
           abs(prev.fps - t.fps) <= 2 &&
           abs(prev.kbps - t.kbps) < 250 {
            return
        }
        lastEmittedTelemetry = t
        onTelemetry?(t)
    }

    private func emitLoadingStage(progress: Int, statusText: String, stageText: String, isError: Bool = false) {
        if silentSwitchActive && !isError {
            // Seamless quality/audio upgrade: keep connected=true so the fullscreen image
            // stays visible with zero black loading overlay while the new stream hands off.
            if progress <= 20 {
                emitTelemetry(StreamTelemetry(
                    connected: true,
                    codec: codec == .h265 ? "HEVC" : (codec == .h264 ? "H264" : ""),
                    width: currentWidth,
                    height: currentHeight,
                    fps: 0,
                    kbps: 0,
                    statusText: "切换中…",
                    isError: false,
                    progress: 100,
                    stageText: "",
                    phaseStartedAt: CFAbsoluteTimeGetCurrent()
                ))
            }
            return
        }
        emitTelemetry(StreamTelemetry(
            connected: false,
            statusText: statusText,
            isError: isError,
            progress: progress,
            stageText: stageText,
            phaseStartedAt: CFAbsoluteTimeGetCurrent()
        ))
    }

    private var streamStartTime: CFAbsoluteTime = 0
    private var lastKeepaliveTime: CFAbsoluteTime = 0
    private var rtspCSeq: Int = 3
    private var currentSessionId: String = ""
    private var retryResetFlag: Bool = false

    private func interruptibleSleep(_ seconds: Double, gen: UInt64) {
        // Drain any stale wakeups before waiting, then check generation immediately.
        while retryWakeSem.wait(timeout: .now()) == .success {}
        guard isCurrent(gen) else { return }
        _ = retryWakeSem.wait(timeout: .now() + seconds)
    }

    private func runLoop(url: String, gen: UInt64) {
        var retryAttempt = 0
        let isSD = url.contains("/sd_")
        while isCurrent(gen) {
            let status = retryAttempt == 0 ? "连接中" : "重连中"
            let stage = retryAttempt == 0 ? (isSD ? "加载回看…" : "连接中…") : "正在重连 (\(retryAttempt))…"
            emitLoadingStage(progress: 18, statusText: status, stageText: stage, isError: false)
            resetDecoderState()
            retryResetFlag = false

            do {
                try streamOnce(url: url, gen: gen)
            } catch {
                if !isCurrent(gen) { break }
                silentSwitchActive = false
                if retryResetFlag {
                    retryAttempt = 0
                }
                retryAttempt += 1
                let delay = retryAttempt == 1 ? 0.6 : min(5.0, 1.0 + Double(retryAttempt - 1) * 1.0)
                emitLoadingStage(progress: 0, statusText: "重连中", stageText: "连接断开，重试中…", isError: true)
                interruptibleSleep(delay, gen: gen)
                continue
            }

            if !isCurrent(gen) { break }
            if retryResetFlag { retryAttempt = 0 }
            retryAttempt += 1
            interruptibleSleep(retryAttempt == 1 ? 0.6 : min(4.0, 1.0 + Double(retryAttempt)), gen: gen)
        }
    }

    private func resetDecoderState() {
        codec = .unknown
        videoPayloadType = 96
        videoChannel = 0
        audioCodec = .none
        audioPayloadType = 0
        audioChannel = 2
        audioOutput.stop()
        vpsData = nil
        spsData = nil
        ppsData = nil
        stateLock.lock()
        hasAudioChannel = false
        formatDesc = nil
        latestKeyframeSample = nil
        latestKeyframeFmt = nil
        gopSamples.removeAll(keepingCapacity: true)
        gopBytes = 0
        gopComplete = false
        stateLock.unlock()
        waitingForKeyframe = true
        fuBuffer.removeAll(keepingCapacity: true)
        fuActive = false
        hasLastRTPSeq = false
        lastRTPSeq = 0
        hasTimestamp = false
        auBuffer.removeAll(keepingCapacity: true)
        auHasKeyframe = false
        frameCountWindow = 0
        byteCountWindow = 0
        lastStatsTime = CFAbsoluteTimeGetCurrent()
        lastFrameTime = 0
        currentWidth = 0
        currentHeight = 0
        lastEmittedTelemetry = nil
        pacedHasRTPTS = false
        pacedLastRTPTS = 0
        pacedAccum90k = 0
        pacedFrameCount = 0
        if !pacedPlayback {
            clearPacedTimebase()
        }
    }

    private func streamOnce(url: String, gen: UInt64) throws {
        guard let parsed = URL(string: url),
              let host = parsed.host else {
            throw NSError(domain: "RTSP", code: -1, userInfo: [NSLocalizedDescriptionKey: "Invalid URL"])
        }
        let port = UInt16(parsed.port ?? 8554)

        let fd = try connectTCP(host: host, port: port)
        stateLock.lock()
        if isStopped || generation != gen {
            stateLock.unlock()
            Darwin.close(fd)
            return
        }
        self.sockFD = fd
        stateLock.unlock()

        defer {
            stateLock.lock()
            if self.sockFD == fd { self.sockFD = -1 }
            stateLock.unlock()
            Darwin.shutdown(fd, SHUT_RDWR)
            Darwin.close(fd)
        }

        var readBuf = Data()
        readBuf.reserveCapacity(131072)

        // 1. DESCRIBE
        let isSD = url.contains("/sd_")
        emitLoadingStage(progress: 34, statusText: "连接中", stageText: isSD ? "加载回看…" : "连接中…")
        let descReq = "DESCRIBE \(url) RTSP/1.0\r\nCSeq: 1\r\nAccept: application/sdp\r\nUser-Agent: CamDeck/3.1\r\n\r\n"
        try sendAll(fd: fd, data: Data(descReq.utf8))
        let (descHead, sdpBody) = try readRTSPResponse(fd: fd, buffer: &readBuf)
        guard descHead.contains(" 200 ") else {
            throw NSError(domain: "RTSP", code: -2, userInfo: [NSLocalizedDescriptionKey: "DESCRIBE failed"])
        }

        let (trackControl, audioTrackControl) = parseSDP(String(decoding: sdpBody, as: UTF8.self))
        guard codec != .unknown else {
            throw NSError(domain: "RTSP", code: -3, userInfo: [NSLocalizedDescriptionKey: "No H265/H264 video track"])
        }

        // 2. SETUP video track — honor server-assigned interleaved channel (RFC 2326 §12.39)
        emitLoadingStage(progress: 58, statusText: "加载中", stageText: isSD ? "加载回看…" : "加载画面…")
        let setupURL = resolveTrackURL(base: url, control: trackControl)
        let setupReq = "SETUP \(setupURL) RTSP/1.0\r\nCSeq: 2\r\nTransport: RTP/AVP/TCP;unicast;interleaved=0-1\r\n\r\n"
        try sendAll(fd: fd, data: Data(setupReq.utf8))
        let (setupHead, _) = try readRTSPResponse(fd: fd, buffer: &readBuf)
        guard setupHead.contains(" 200 ") else {
            throw NSError(domain: "RTSP", code: -4, userInfo: [NSLocalizedDescriptionKey: "SETUP failed"])
        }
        videoChannel = Self.parseInterleavedChannel(from: setupHead, fallback: 0)
        var sessionId = extractHeader("Session", from: setupHead)?.split(separator: ";").first.map(String.init) ?? ""
        var nextCSeq = 3

        // 2b. Optional SETUP audio track ONLY when unmuted — avoids wasted audio RTP over loopback while muted.
        stateLock.lock()
        hasAudioChannel = false
        let wantAudioSetup = !audioMuted
        stateLock.unlock()
        if wantAudioSetup, audioCodec != .none, let aCtrl = audioTrackControl, !aCtrl.isEmpty {
            let aSetupURL = resolveTrackURL(base: url, control: aCtrl)
            let proposedAudioCh: UInt8 = (videoChannel == 0) ? 2 : 0
            var aSetupReq = "SETUP \(aSetupURL) RTSP/1.0\r\nCSeq: \(nextCSeq)\r\nTransport: RTP/AVP/TCP;unicast;interleaved=\(proposedAudioCh)-\(proposedAudioCh + 1)\r\n"
            if !sessionId.isEmpty { aSetupReq += "Session: \(sessionId)\r\n" }
            aSetupReq += "\r\n"
            nextCSeq += 1
            try sendAll(fd: fd, data: Data(aSetupReq.utf8))
            let (aSetupHead, _) = try readRTSPResponse(fd: fd, buffer: &readBuf)
            if aSetupHead.contains(" 200 ") {
                let assignedAudioCh = Self.parseInterleavedChannel(from: aSetupHead, fallback: proposedAudioCh)
                if assignedAudioCh != videoChannel {
                    audioChannel = assignedAudioCh
                    stateLock.lock()
                    hasAudioChannel = true
                    stateLock.unlock()
                }
                if sessionId.isEmpty {
                    sessionId = extractHeader("Session", from: aSetupHead)?.split(separator: ";").first.map(String.init) ?? ""
                }
            }
        }

        // 3. PLAY
        emitLoadingStage(progress: 76, statusText: "加载中", stageText: isSD ? "加载回看…" : "加载画面…")
        var playReq = "PLAY \(url) RTSP/1.0\r\nCSeq: \(nextCSeq)\r\n"
        if !sessionId.isEmpty { playReq += "Session: \(sessionId)\r\n" }
        playReq += "Range: npt=0.000-\r\n\r\n"
        try sendAll(fd: fd, data: Data(playReq.utf8))
        let (playHead, _) = try readRTSPResponse(fd: fd, buffer: &readBuf)
        guard playHead.contains(" 200 ") else {
            throw NSError(domain: "RTSP", code: -5, userInfo: [NSLocalizedDescriptionKey: "PLAY failed"])
        }

        emitLoadingStage(progress: 86, statusText: "加载中", stageText: isSD ? "加载回看…" : "加载画面…")

        // Switch from 25s handshake timeout to tighter 10s live stream watchdog timeout
        var liveTV = timeval(tv_sec: 10, tv_usec: 0)
        setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &liveTV, socklen_t(MemoryLayout<timeval>.size))

        currentSessionId = sessionId
        rtspCSeq = nextCSeq
        streamStartTime = CFAbsoluteTimeGetCurrent()
        lastKeepaliveTime = streamStartTime

        // 4. Interleaved RTP Read Loop (contiguous [UInt8] + per-batch autoreleasepool -> 0 MB leak!)
        var ring = [UInt8](readBuf)
        ring.reserveCapacity(131072)
        readBuf.removeAll(keepingCapacity: false)
        var tmp = [UInt8](repeating: 0, count: 65536)
        var offset = 0
        var notifiedDecodingFirstFrame = false

        let firstFrameLimit: Double = isSD ? 15.0 : 12.0

        while isCurrent(gen) {
            if lastFrameTime == 0 && (CFAbsoluteTimeGetCurrent() - streamStartTime >= firstFrameLimit) {
                throw NSError(domain: "RTSP", code: -7, userInfo: [NSLocalizedDescriptionKey: "No video keyframe received"])
            }
            autoreleasepool {
                let now = CFAbsoluteTimeGetCurrent()
                if !retryResetFlag && lastFrameTime > 0 && (now - streamStartTime >= 10.0) {
                    retryResetFlag = true
                }

                // Periodic RTSP OPTIONS keepalive every 20s so go2rtc never idles out the session
                if now - lastKeepaliveTime >= 20.0 {
                    lastKeepaliveTime = now
                    rtspCSeq += 1
                    var optReq = "OPTIONS \(url) RTSP/1.0\r\nCSeq: \(rtspCSeq)\r\n"
                    if !currentSessionId.isEmpty { optReq += "Session: \(currentSessionId)\r\n" }
                    optReq += "\r\n"
                    _ = try? sendAll(fd: fd, data: Data(optReq.utf8))
                }

                // Compact buffer in-place when offset grows
                if offset >= 32768 {
                    let rem = ring.count - offset
                    if rem > 0 {
                        ring.withUnsafeMutableBufferPointer { ptr in
                            guard let base = ptr.baseAddress else { return }
                            memmove(base, base.advanced(by: offset), rem)
                        }
                        ring.removeLast(offset)
                    } else {
                        ring.removeAll(keepingCapacity: true)
                    }
                    offset = 0
                }

                // Parse all complete frames in buffer
                while offset < ring.count {
                    let b0 = ring[offset]
                    if b0 == 0x24 { // '$' interleaved RTP/RTCP frame
                        guard ring.count - offset >= 4 else { break }
                        let ch = ring[offset + 1]
                        let pktLen = (Int(ring[offset + 2]) << 8) | Int(ring[offset + 3])
                        guard ring.count - offset >= 4 + pktLen else { break }
                        if ch == videoChannel && pktLen >= 12 {
                            if !notifiedDecodingFirstFrame && lastFrameTime == 0 {
                                notifiedDecodingFirstFrame = true
                                emitLoadingStage(progress: 92, statusText: "加载中", stageText: isSD ? "加载回看…" : "加载画面…")
                            }
                            let start = offset + 4
                            processRTPPacket(ring, start: start, length: pktLen)
                        } else if hasAudioChannel && ch == audioChannel && pktLen >= 12 {
                            let start = offset + 4
                            processAudioRTPPacket(ring, start: start, length: pktLen)
                        }
                        offset += 4 + pktLen
                    } else {
                        // Interleaved RTSP keepalive/response line — skip to \r\n\r\n or next '$'
                        var foundEnd: Int? = nil
                        var i = offset
                        while i + 3 < ring.count {
                            if ring[i] == 0x0D && ring[i + 1] == 0x0A && ring[i + 2] == 0x0D && ring[i + 3] == 0x0A {
                                foundEnd = i + 4
                                break
                            }
                            if ring[i] == 0x24 {
                                foundEnd = i
                                break
                            }
                            i += 1
                        }
                        if let nextOff = foundEnd {
                            offset = nextOff
                        } else {
                            break
                        }
                    }
                }
            }

            let n = Darwin.recv(fd, &tmp, tmp.count, 0)
            if n <= 0 {
                throw NSError(domain: "RTSP", code: -6, userInfo: [NSLocalizedDescriptionKey: "Socket closed/timeout"])
            }
            ring.append(contentsOf: tmp[0..<n])
        }
    }

    private func resolveTrackURL(base: String, control: String) -> String {
        if control.hasPrefix("rtsp://") {
            return control
        }
        if base.hasSuffix("/") {
            return base + control
        }
        return base + "/" + control
    }

    private func parseSDP(_ sdp: String) -> (videoControl: String, audioControl: String?) {
        enum Section { case session, video, audio, other }
        struct AudioSection {
            var codec: AudioCodecKind = .none
            var payloadType: UInt8 = 0
            var control: String? = nil
            var isSendOnly: Bool = false
            var aacSizeLen: Int = 13
            var aacIndexLen: Int = 3
        }

        var section: Section = .session
        var matchedVideoCodec = false
        var matchedAudio = false
        var videoControl = "trackID=0"
        var audioControl: String? = nil
        var curAudio = AudioSection()

        func commitAudioIfValid() {
            guard !matchedAudio, !curAudio.isSendOnly, curAudio.codec != .none else { return }
            if case let .aac(sr, ch, _, _) = curAudio.codec {
                audioCodec = .aac(sampleRate: sr, channels: ch, sizeLength: curAudio.aacSizeLen, indexLength: curAudio.aacIndexLen)
            } else {
                audioCodec = curAudio.codec
            }
            audioPayloadType = curAudio.payloadType
            audioControl = curAudio.control
            matchedAudio = true
        }

        let lines = sdp.components(separatedBy: CharacterSet.newlines)
        for raw in lines {
            let line = raw.trimmingCharacters(in: .whitespacesAndNewlines)
            if line.hasPrefix("m=") {
                if section == .audio {
                    commitAudioIfValid()
                }
                if line.hasPrefix("m=video") {
                    section = .video
                } else if line.hasPrefix("m=audio") {
                    section = .audio
                    curAudio = AudioSection()
                    // Static RTP payload types (RFC 3551): 8 = PCMA/8000, 0 = PCMU/8000
                    let parts = line.split(separator: " ")
                    if parts.count >= 4, let pt = UInt8(parts[3]) {
                        if pt == 8 {
                            curAudio.codec = .pcma(sampleRate: 8000, channels: 1)
                            curAudio.payloadType = 8
                        } else if pt == 0 {
                            curAudio.codec = .pcmu(sampleRate: 8000, channels: 1)
                            curAudio.payloadType = 0
                        }
                    }
                } else {
                    section = .other
                }
            } else if section == .video {
                if line.hasPrefix("a=rtpmap:") {
                    // a=rtpmap:96 H265/90000 — ignore auxiliary rtx/red/ulpfec payload types
                    let body = line.dropFirst("a=rtpmap:".count)
                    let parts = body.split(separator: " ")
                    if !matchedVideoCodec, parts.count >= 2, let pt = UInt8(parts[0]) {
                        let enc = parts[1].uppercased()
                        if enc.hasPrefix("H265") || enc.hasPrefix("HEVC") {
                            codec = .h265
                            videoPayloadType = pt
                            matchedVideoCodec = true
                        } else if enc.hasPrefix("H264") || enc.hasPrefix("AVC") {
                            codec = .h264
                            videoPayloadType = pt
                            matchedVideoCodec = true
                        }
                    }
                } else if line.hasPrefix("a=control:") {
                    videoControl = String(line.dropFirst("a=control:".count))
                } else if line.hasPrefix("a=fmtp:") {
                    parseFMTP(String(line.dropFirst("a=fmtp:".count)))
                }
            } else if section == .audio {
                if line == "a=sendonly" {
                    // Skip two-way talk backchannel audio tracks (client -> camera)
                    curAudio.isSendOnly = true
                } else if line.hasPrefix("a=rtpmap:") {
                    let body = line.dropFirst("a=rtpmap:".count)
                    let parts = body.split(separator: " ")
                    if parts.count >= 2, let pt = UInt8(parts[0]) {
                        let codecFields = parts[1].split(separator: "/")
                        let encName = codecFields.first.map { $0.uppercased() } ?? ""
                        let rate = (codecFields.count >= 2 ? Double(codecFields[1]) : nil) ?? 8000
                        let ch = (codecFields.count >= 3 ? UInt32(codecFields[2]) : nil) ?? (encName == "OPUS" ? 2 : 1)
                        let safeCh = max(1, min(2, ch))
                        if encName == "OPUS" {
                            curAudio.codec = .opus(sampleRate: rate > 0 ? rate : 48000, channels: safeCh)
                            curAudio.payloadType = pt
                        } else if encName == "PCMA" {
                            curAudio.codec = .pcma(sampleRate: rate > 0 ? rate : 8000, channels: safeCh)
                            curAudio.payloadType = pt
                        } else if encName == "PCMU" {
                            curAudio.codec = .pcmu(sampleRate: rate > 0 ? rate : 8000, channels: safeCh)
                            curAudio.payloadType = pt
                        } else if encName == "MPEG4-GENERIC" || encName == "AAC" {
                            curAudio.codec = .aac(sampleRate: rate > 0 ? rate : 16000, channels: safeCh, sizeLength: curAudio.aacSizeLen, indexLength: curAudio.aacIndexLen)
                            curAudio.payloadType = pt
                        } else if encName == "L16" {
                            curAudio.codec = .l16(sampleRate: rate > 0 ? rate : 8000, channels: safeCh, littleEndian: false)
                            curAudio.payloadType = pt
                        } else if encName == "PCML" {
                            curAudio.codec = .l16(sampleRate: rate > 0 ? rate : 8000, channels: safeCh, littleEndian: true)
                            curAudio.payloadType = pt
                        }
                    }
                } else if line.hasPrefix("a=control:") {
                    curAudio.control = String(line.dropFirst("a=control:".count))
                } else if line.hasPrefix("a=fmtp:") {
                    let body = line.dropFirst("a=fmtp:".count)
                    for tok in body.split(whereSeparator: { $0 == ";" || $0 == " " }) {
                        let lower = tok.lowercased()
                        if lower.hasPrefix("sizelength="), let v = Int(lower.dropFirst("sizelength=".count)) {
                            curAudio.aacSizeLen = v
                        } else if lower.hasPrefix("indexlength="), let v = Int(lower.dropFirst("indexlength=".count)) {
                            curAudio.aacIndexLen = v
                        }
                    }
                }
            }
        }
        if section == .audio {
            commitAudioIfValid()
        }
        rebuildFormatDescriptionIfReady()
        return (videoControl, audioControl)
    }

    private func parseFMTP(_ fmtp: String) {
        let tokens = fmtp.split(whereSeparator: { $0 == ";" || $0 == " " })
        for tok in tokens {
            let s = String(tok)
            if s.hasPrefix("sprop-vps="), let d = Data(base64Encoded: String(s.dropFirst("sprop-vps=".count))) {
                vpsData = d
            } else if s.hasPrefix("sprop-sps="), let d = Data(base64Encoded: String(s.dropFirst("sprop-sps=".count))) {
                spsData = d
            } else if s.hasPrefix("sprop-pps="), let d = Data(base64Encoded: String(s.dropFirst("sprop-pps=".count))) {
                ppsData = d
            } else if s.hasPrefix("sprop-parameter-sets=") {
                let sets = s.dropFirst("sprop-parameter-sets=".count).split(separator: ",")
                if sets.count >= 2,
                   let sps = Data(base64Encoded: String(sets[0])),
                   let pps = Data(base64Encoded: String(sets[1])) {
                    spsData = sps
                    ppsData = pps
                }
            }
        }
    }

    private func rebuildFormatDescriptionIfReady() {
        switch codec {
        case .h265:
            guard let vps = vpsData, let sps = spsData, let pps = ppsData else { return }
            var desc: CMVideoFormatDescription?
            let status: OSStatus = vps.withUnsafeBytes { vPtr in
                sps.withUnsafeBytes { sPtr in
                    pps.withUnsafeBytes { pPtr in
                        guard let vb = vPtr.baseAddress?.assumingMemoryBound(to: UInt8.self),
                              let sb = sPtr.baseAddress?.assumingMemoryBound(to: UInt8.self),
                              let pb = pPtr.baseAddress?.assumingMemoryBound(to: UInt8.self) else {
                            return -1
                        }
                        let ptrs: [UnsafePointer<UInt8>] = [vb, sb, pb]
                        let sizes: [Int] = [vps.count, sps.count, pps.count]
                        return CMVideoFormatDescriptionCreateFromHEVCParameterSets(
                            allocator: kCFAllocatorDefault,
                            parameterSetCount: 3,
                            parameterSetPointers: ptrs,
                            parameterSetSizes: sizes,
                            nalUnitHeaderLength: 4,
                            extensions: nil,
                            formatDescriptionOut: &desc
                        )
                    }
                }
            }
            if status == noErr, let desc {
                stateLock.lock()
                formatDesc = desc
                stateLock.unlock()
                let dims = CMVideoFormatDescriptionGetDimensions(desc)
                currentWidth = Int(dims.width)
                currentHeight = Int(dims.height)
            }
        case .h264:
            guard let sps = spsData, let pps = ppsData else { return }
            var desc: CMVideoFormatDescription?
            let status: OSStatus = sps.withUnsafeBytes { sPtr in
                pps.withUnsafeBytes { pPtr in
                    guard let sb = sPtr.baseAddress?.assumingMemoryBound(to: UInt8.self),
                          let pb = pPtr.baseAddress?.assumingMemoryBound(to: UInt8.self) else {
                        return -1
                    }
                    let ptrs: [UnsafePointer<UInt8>] = [sb, pb]
                    let sizes: [Int] = [sps.count, pps.count]
                    return CMVideoFormatDescriptionCreateFromH264ParameterSets(
                        allocator: kCFAllocatorDefault,
                        parameterSetCount: 2,
                        parameterSetPointers: ptrs,
                        parameterSetSizes: sizes,
                        nalUnitHeaderLength: 4,
                        formatDescriptionOut: &desc
                    )
                }
            }
            if status == noErr, let desc {
                stateLock.lock()
                formatDesc = desc
                stateLock.unlock()
                let dims = CMVideoFormatDescriptionGetDimensions(desc)
                currentWidth = Int(dims.width)
                currentHeight = Int(dims.height)
            }
        case .unknown:
            break
        }
    }

    private func processRTPPacket(_ buf: [UInt8], start: Int, length: Int) {
        let b0 = buf[start]
        let b1 = buf[start + 1]
        let pt = b1 & 0x7F
        guard pt == videoPayloadType else { return }

        let marker = (b1 & 0x80) != 0
        let csrcCount = Int(b0 & 0x0F)
        let hasExt = (b0 & 0x10) != 0
        let hasPad = (b0 & 0x20) != 0

        var hdrLen = 12 + csrcCount * 4
        guard length > hdrLen else { return }

        if hasExt {
            guard length >= hdrLen + 4 else { return }
            let extWords = (Int(buf[start + hdrLen + 2]) << 8) | Int(buf[start + hdrLen + 3])
            hdrLen += 4 + extWords * 4
            guard length > hdrLen else { return }
        }

        var payloadEnd = start + length
        if hasPad {
            let padLen = Int(buf[payloadEnd - 1])
            if padLen < (payloadEnd - (start + hdrLen)) {
                payloadEnd -= padLen
            }
        }

        let payloadStart = start + hdrLen
        let payloadLen = payloadEnd - payloadStart
        guard payloadLen > 0 else { return }

        let seq: UInt16 = (UInt16(buf[start + 2]) << 8) | UInt16(buf[start + 3])
        if hasLastRTPSeq && seq != (lastRTPSeq &+ 1) {
            // Packet gap detected: drop any partial fragmented NAL to avoid corrupt reassembly.
            fuActive = false
            fuBuffer.removeAll(keepingCapacity: true)
        }
        lastRTPSeq = seq
        hasLastRTPSeq = true

        let ts: UInt32 = (UInt32(buf[start + 4]) << 24)
            | (UInt32(buf[start + 5]) << 16)
            | (UInt32(buf[start + 6]) << 8)
            | UInt32(buf[start + 7])

        byteCountWindow += payloadLen

        if hasTimestamp && ts != currentTimestamp && !auBuffer.isEmpty {
            flushAccessUnit(timestamp: currentTimestamp)
        }
        currentTimestamp = ts
        hasTimestamp = true

        switch codec {
        case .h265:
            handleHEVCPayload(buf, start: payloadStart, length: payloadLen)
        case .h264:
            handleH264Payload(buf, start: payloadStart, length: payloadLen)
        case .unknown:
            break
        }

        if marker && !auBuffer.isEmpty {
            flushAccessUnit(timestamp: currentTimestamp)
        }
    }

    private func processAudioRTPPacket(_ buf: [UInt8], start: Int, length: Int) {
        guard !isMuted, audioCodec != .none else { return }
        let b0 = buf[start]
        let b1 = buf[start + 1]
        let pt = b1 & 0x7F
        guard pt == audioPayloadType else { return }

        let csrcCount = Int(b0 & 0x0F)
        let hasExt = (b0 & 0x10) != 0
        let hasPad = (b0 & 0x20) != 0

        var hdrLen = 12 + csrcCount * 4
        guard length > hdrLen else { return }

        if hasExt {
            guard length >= hdrLen + 4 else { return }
            let extWords = (Int(buf[start + hdrLen + 2]) << 8) | Int(buf[start + hdrLen + 3])
            hdrLen += 4 + extWords * 4
            guard length > hdrLen else { return }
        }

        var payloadEnd = start + length
        if hasPad {
            let padLen = Int(buf[payloadEnd - 1])
            if padLen < (payloadEnd - (start + hdrLen)) {
                payloadEnd -= padLen
            }
        }

        let payloadStart = start + hdrLen
        guard payloadEnd > payloadStart else { return }
        let payload = Data(buf[payloadStart..<payloadEnd])
        audioOutput.enqueue(payload: payload, codec: audioCodec)
    }

    private func appendLengthPrefixedNAL(_ slice: ArraySlice<UInt8>) {
        let len = UInt32(slice.count)
        auBuffer.append(UInt8((len >> 24) & 0xFF))
        auBuffer.append(UInt8((len >> 16) & 0xFF))
        auBuffer.append(UInt8((len >> 8) & 0xFF))
        auBuffer.append(UInt8(len & 0xFF))
        auBuffer.append(contentsOf: slice)
    }

    private func handleHEVCPayload(_ buf: [UInt8], start: Int, length: Int) {
        guard length >= 2 else { return }
        let b0 = buf[start]
        let b1 = buf[start + 1]
        let nalType = (b0 >> 1) & 0x3F

        if nalType == 49 { // Fragmentation Unit (FU)
            guard length >= 3 else { return }
            let fuHdr = buf[start + 2]
            let isStart = (fuHdr & 0x80) != 0
            let isEnd = (fuHdr & 0x40) != 0
            let origType = fuHdr & 0x3F

            if isStart {
                fuBuffer.removeAll(keepingCapacity: true)
                let newB0 = (b0 & 0x81) | (origType << 1)
                fuBuffer.append(newB0)
                fuBuffer.append(b1)
                fuBuffer.append(contentsOf: buf[(start + 3)..<(start + length)])
                fuActive = true
            } else if fuActive {
                fuBuffer.append(contentsOf: buf[(start + 3)..<(start + length)])
            }
            if isEnd && fuActive {
                fuActive = false
                acceptHEVCNal(fuBuffer[...])
                fuBuffer.removeAll(keepingCapacity: true)
            }
        } else if nalType == 48 { // Aggregation Packet (AP)
            var p = start + 2
            let end = start + length
            while p + 2 <= end {
                let nlen = (Int(buf[p]) << 8) | Int(buf[p + 1])
                p += 2
                guard p + nlen <= end, nlen >= 2 else { break }
                acceptHEVCNal(buf[p..<(p + nlen)])
                p += nlen
            }
        } else if nalType < 48 {
            acceptHEVCNal(buf[start..<(start + length)])
        }
    }

    private func acceptHEVCNal(_ nal: ArraySlice<UInt8>) {
        guard nal.count >= 2 else { return }
        let nalType = (nal[nal.startIndex] >> 1) & 0x3F
        switch nalType {
        case 32:
            let d = Data(nal)
            if vpsData != d { vpsData = d; rebuildFormatDescriptionIfReady() }
        case 33:
            let d = Data(nal)
            if spsData != d { spsData = d; rebuildFormatDescriptionIfReady() }
        case 34:
            let d = Data(nal)
            if ppsData != d { ppsData = d; rebuildFormatDescriptionIfReady() }
        case 39, 40:
            break
        default:
            if nalType <= 31 {
                if nalType == 19 || nalType == 20 || nalType == 21 {
                    auHasKeyframe = true
                }
                appendLengthPrefixedNAL(nal)
            }
        }
    }

    private func handleH264Payload(_ buf: [UInt8], start: Int, length: Int) {
        let b0 = buf[start]
        let nalType = b0 & 0x1F
        if nalType == 28 { // FU-A
            guard length >= 2 else { return }
            let fuHdr = buf[start + 1]
            let isStart = (fuHdr & 0x80) != 0
            let isEnd = (fuHdr & 0x40) != 0
            let origType = fuHdr & 0x1F
            if isStart {
                fuBuffer.removeAll(keepingCapacity: true)
                fuBuffer.append((b0 & 0xE0) | origType)
                fuBuffer.append(contentsOf: buf[(start + 2)..<(start + length)])
                fuActive = true
            } else if fuActive {
                fuBuffer.append(contentsOf: buf[(start + 2)..<(start + length)])
            }
            if isEnd && fuActive {
                fuActive = false
                acceptH264Nal(fuBuffer[...])
                fuBuffer.removeAll(keepingCapacity: true)
            }
        } else if nalType == 24 { // STAP-A
            var p = start + 1
            let end = start + length
            while p + 2 <= end {
                let nlen = (Int(buf[p]) << 8) | Int(buf[p + 1])
                p += 2
                guard p + nlen <= end, nlen >= 1 else { break }
                acceptH264Nal(buf[p..<(p + nlen)])
                p += nlen
            }
        } else if nalType >= 1 && nalType <= 23 {
            acceptH264Nal(buf[start..<(start + length)])
        }
    }

    private func acceptH264Nal(_ nal: ArraySlice<UInt8>) {
        guard !nal.isEmpty else { return }
        let nalType = nal[nal.startIndex] & 0x1F
        switch nalType {
        case 7:
            let d = Data(nal)
            if spsData != d { spsData = d; rebuildFormatDescriptionIfReady() }
        case 8:
            let d = Data(nal)
            if ppsData != d { ppsData = d; rebuildFormatDescriptionIfReady() }
        case 6:
            break
        default:
            if nalType == 5 { auHasKeyframe = true }
            appendLengthPrefixedNAL(nal)
        }
    }

    private func flushAccessUnit(timestamp: UInt32) {
        defer {
            auBuffer.removeAll(keepingCapacity: true)
            auHasKeyframe = false
        }
        guard let fmt = formatDesc else { return }

        if displayLayer.status == .failed {
            // Flush synchronously on self.queue (serialized with enqueue) so we never enqueue
            // an IDR into a failed layer before an async main-thread flush runs.
            displayLayer.flush()
            pacedHasRTPTS = false
            pacedFrameCount = 0
            waitingForKeyframe = true
            if displayLayer.status == .failed {
                return
            }
        }

        if waitingForKeyframe {
            guard auHasKeyframe else { return }
            waitingForKeyframe = false
        }

        let totalSize = auBuffer.count
        guard totalSize > 4 else { return }

        var blockBuf: CMBlockBuffer?
        let allocStatus = CMBlockBufferCreateWithMemoryBlock(
            allocator: kCFAllocatorDefault,
            memoryBlock: nil,
            blockLength: totalSize,
            blockAllocator: kCFAllocatorDefault,
            customBlockSource: nil,
            offsetToData: 0,
            dataLength: totalSize,
            flags: 0,
            blockBufferOut: &blockBuf
        )
        guard allocStatus == kCMBlockBufferNoErr, let blockBuf else { return }

        _ = auBuffer.withUnsafeBytes { ptr in
            CMBlockBufferReplaceDataBytes(
                with: ptr.baseAddress!,
                blockBuffer: blockBuf,
                offsetIntoDestination: 0,
                dataLength: totalSize
            )
        }

        // Flush queued old-format/old-speed buffers BEFORE configuring the new PTS timebase
        // so live <-> 4x/16x transitions never carry stale timestamps into AVSampleBufferDisplayLayer.
        if needsFlushBeforeNextFrame {
            displayLayer.flush()
            needsFlushBeforeNextFrame = false
            pacedHasRTPTS = false
            pacedFrameCount = 0
            if !pacedPlayback {
                clearPacedTimebase()
            }
        }

        let pts: CMTime
        if pacedPlayback {
            pts = nextPacedPresentationTime(rtpTS: timestamp)
        } else {
            pts = CMTime(value: Int64(timestamp), timescale: 90000)
        }
        var timing = CMSampleTimingInfo(duration: .invalid, presentationTimeStamp: pts, decodeTimeStamp: .invalid)
        var sampleSize = totalSize
        var sampleBuf: CMSampleBuffer?
        let sbStatus = CMSampleBufferCreateReady(
            allocator: kCFAllocatorDefault,
            dataBuffer: blockBuf,
            formatDescription: fmt,
            sampleCount: 1,
            sampleTimingEntryCount: 1,
            sampleTimingArray: &timing,
            sampleSizeEntryCount: 1,
            sampleSizeArray: &sampleSize,
            sampleBufferOut: &sampleBuf
        )
        guard sbStatus == noErr, let sampleBuf else { return }

        if let attachments = CMSampleBufferGetSampleAttachmentsArray(sampleBuf, createIfNecessary: true) {
            let dict = unsafeBitCast(CFArrayGetValueAtIndex(attachments, 0), to: CFMutableDictionary.self)
            if !pacedPlayback {
                CFDictionarySetValue(
                    dict,
                    Unmanaged.passUnretained(kCMSampleAttachmentKey_DisplayImmediately).toOpaque(),
                    Unmanaged.passUnretained(kCFBooleanTrue).toOpaque()
                )
            }
            if !auHasKeyframe {
                CFDictionarySetValue(
                    dict,
                    Unmanaged.passUnretained(kCMSampleAttachmentKey_NotSync).toOpaque(),
                    Unmanaged.passUnretained(kCFBooleanTrue).toOpaque()
                )
            }
        }

        // Feed Apple Media Engine / WindowServer directly!
        if displayLayer.isReadyForMoreMediaData {
            displayLayer.enqueue(sampleBuf)
            hasEverDisplayedFrame = true
        } else if auHasKeyframe {
            displayLayer.flush()
            if pacedPlayback, let tb = pacedTimebase {
                CMTimebaseSetTime(tb, time: pts)
                CMTimebaseSetRate(tb, rate: 1.0)
            }
            displayLayer.enqueue(sampleBuf)
            hasEverDisplayedFrame = true
        } else {
            waitingForKeyframe = true
        }

        // Optional zero-CPU passthrough recording & latest IDR for VideoToolbox snapshots.
        // On iOS, skip continuous 8 MB GOP ring-buffer retention while idle to minimize RAM churn & heat;
        // recording still starts cleanly on the next IDR keyframe (~1-2s).
        stateLock.lock()
        if auHasKeyframe {
            latestKeyframeSample = sampleBuf
            latestKeyframeFmt = fmt
            #if !os(iOS)
            gopSamples.removeAll(keepingCapacity: true)
            if totalSize <= maxGOPBytes {
                gopSamples.append(GOPSample(sample: sampleBuf, rtpTS: timestamp, isKey: true, bytes: totalSize))
                gopBytes = totalSize
                gopComplete = true
            } else {
                gopBytes = 0
                gopComplete = false
            }
            #endif
        } else {
            #if !os(iOS)
            if gopComplete {
                if gopSamples.count < maxGOPFrames && (gopBytes + totalSize) <= maxGOPBytes {
                    gopSamples.append(GOPSample(sample: sampleBuf, rtpTS: timestamp, isKey: false, bytes: totalSize))
                    gopBytes += totalSize
                } else {
                    // GOP exceeded cap: invalidate entire prefix so we never splice live P-frames onto a gap.
                    gopSamples.removeAll(keepingCapacity: true)
                    gopBytes = 0
                    gopComplete = false
                }
            }
            #endif
        }
        if isRecording, let writer = assetWriter, let input = writerInput, writer.status == .writing {
            if !writerStarted {
                if auHasKeyframe {
                    writer.startSession(atSourceTime: .zero)
                    recHasRTPTS = false
                    recLastRTPTS = 0
                    recAccum90k = 0
                    writerStarted = true
                }
            }
            if writerStarted && input.isReadyForMoreMediaData {
                let pts90k = advanceRecPTSLocked(rtpTS: timestamp)
                if let retimed = makeRetimedSample(from: sampleBuf, pts90k: pts90k, isKey: auHasKeyframe) {
                    _ = input.append(retimed)
                }
            }
        }
        stateLock.unlock()

        // Emit immediate connected telemetry on the very first decoded frame, then every 10s
        frameCountWindow += 1
        let now = CFAbsoluteTimeGetCurrent()
        let isFirstFrame = (lastFrameTime == 0)
        lastFrameTime = now
        if isFirstFrame {
            silentSwitchActive = false
        }
        let elapsed = now - lastStatsTime
        if isFirstFrame || elapsed >= 10.0 {
            let fps = isFirstFrame ? 0 : Int(round(Double(frameCountWindow) / max(0.1, elapsed)))
            let kbps = isFirstFrame ? 0 : Int(round(Double(byteCountWindow * 8) / 1000.0 / max(0.1, elapsed)))
            if !isFirstFrame {
                frameCountWindow = 0
                byteCountWindow = 0
                lastStatsTime = now
            }
            let codecName = codec == .h265 ? "HEVC" : "H264"
            let resTag = currentWidth >= 3000 ? "4K" : (currentWidth >= 2000 ? "2K" : "\(currentWidth)×\(currentHeight)")
            let statStr = fps > 0 ? "\(codecName) \(resTag) · \(fps)fps" : "\(codecName) \(resTag)"
            emitTelemetry(StreamTelemetry(
                connected: true,
                codec: codecName,
                width: currentWidth,
                height: currentHeight,
                fps: fps,
                kbps: kbps,
                statusText: statStr,
                isError: false,
                progress: 100,
                stageText: "",
                phaseStartedAt: now
            ))
        }
    }

    // MARK: - Low-level BSD TCP helpers (zero Cocoa/CF overhead)

    private func connectTCP(host: String, port: UInt16) throws -> Int32 {
        let fd = Darwin.socket(AF_INET, SOCK_STREAM, 0)
        guard fd >= 0 else {
            throw NSError(domain: "RTSP", code: Int(errno), userInfo: nil)
        }
        // 25s handshake timeout so cold Xiaomi Cloud + CS2 P2P DESCRIBE never aborts prematurely
        var tv = timeval(tv_sec: 25, tv_usec: 0)
        setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &tv, socklen_t(MemoryLayout<timeval>.size))
        setsockopt(fd, SOL_SOCKET, SO_SNDTIMEO, &tv, socklen_t(MemoryLayout<timeval>.size))
        var one: Int32 = 1
        setsockopt(fd, IPPROTO_TCP, TCP_NODELAY, &one, socklen_t(MemoryLayout<Int32>.size))
        setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &one, socklen_t(MemoryLayout<Int32>.size))

        var addr = sockaddr_in()
        addr.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
        addr.sin_family = sa_family_t(AF_INET)
        addr.sin_port = port.bigEndian
        let resolvedHost = (host.lowercased() == "localhost") ? "127.0.0.1" : host
        let ptonOK = resolvedHost.withCString { inet_pton(AF_INET, $0, &addr.sin_addr) }
        guard ptonOK == 1 else {
            Darwin.close(fd)
            throw NSError(domain: "RTSP", code: -12, userInfo: [NSLocalizedDescriptionKey: "Invalid IPv4 host: \(host)"])
        }

        let res = withUnsafePointer(to: &addr) { ptr in
            ptr.withMemoryRebound(to: sockaddr.self, capacity: 1) { sa in
                Darwin.connect(fd, sa, socklen_t(MemoryLayout<sockaddr_in>.size))
            }
        }
        if res != 0 {
            Darwin.close(fd)
            throw NSError(domain: "RTSP", code: Int(errno), userInfo: [NSLocalizedDescriptionKey: "TCP connect failed"])
        }
        return fd
    }

    private func sendAll(fd: Int32, data: Data) throws {
        try data.withUnsafeBytes { raw in
            guard let base = raw.baseAddress else { return }
            var sent = 0
            while sent < data.count {
                let n = Darwin.send(fd, base.advanced(by: sent), data.count - sent, 0)
                if n <= 0 {
                    throw NSError(domain: "RTSP", code: Int(errno), userInfo: [NSLocalizedDescriptionKey: "Send failed"])
                }
                sent += n
            }
        }
    }

    private func readRTSPResponse(fd: Int32, buffer: inout Data) throws -> (String, Data) {
        let sep = Data([0x0D, 0x0A, 0x0D, 0x0A])
        var tmp = [UInt8](repeating: 0, count: 8192)
        while buffer.range(of: sep) == nil {
            let n = Darwin.recv(fd, &tmp, tmp.count, 0)
            if n <= 0 {
                throw NSError(domain: "RTSP", code: -10, userInfo: [NSLocalizedDescriptionKey: "EOF reading RTSP header"])
            }
            buffer.append(contentsOf: tmp[0..<n])
        }
        let range = buffer.range(of: sep)!
        let headerData = buffer.subdata(in: 0..<range.lowerBound)
        let headerStr = String(decoding: headerData, as: UTF8.self)
        buffer.removeSubrange(0..<range.upperBound)

        let contentLen = Int(extractHeader("Content-Length", from: headerStr) ?? "0") ?? 0
        while buffer.count < contentLen {
            let n = Darwin.recv(fd, &tmp, tmp.count, 0)
            if n <= 0 {
                throw NSError(domain: "RTSP", code: -11, userInfo: [NSLocalizedDescriptionKey: "EOF reading RTSP body"])
            }
            buffer.append(contentsOf: tmp[0..<n])
        }
        let body = contentLen > 0 ? buffer.subdata(in: 0..<contentLen) : Data()
        if contentLen > 0 {
            buffer.removeSubrange(0..<contentLen)
        }
        return (headerStr, body)
    }

    private func extractHeader(_ key: String, from headers: String) -> String? {
        Self.extractHeaderValue(key, from: headers)
    }

    private static func extractHeaderValue(_ key: String, from headers: String) -> String? {
        let lowKey = key.lowercased() + ":"
        for line in headers.components(separatedBy: CharacterSet.newlines) {
            let trimmed = line.trimmingCharacters(in: .whitespacesAndNewlines)
            if trimmed.lowercased().hasPrefix(lowKey) {
                return trimmed.dropFirst(lowKey.count).trimmingCharacters(in: .whitespaces)
            }
        }
        return nil
    }

    static func parseInterleavedChannel(from headers: String, fallback: UInt8) -> UInt8 {
        guard let transport = extractHeaderValue("Transport", from: headers) else { return fallback }
        for part in transport.split(separator: ";") {
            let trimmed = part.trimmingCharacters(in: .whitespacesAndNewlines)
            if trimmed.lowercased().hasPrefix("interleaved=") {
                let val = trimmed.dropFirst("interleaved=".count)
                let first = val.split(separator: "-", maxSplits: 1).first ?? val
                if let ch = UInt8(first.trimmingCharacters(in: .whitespaces)) {
                    return ch
                }
            }
        }
        return fallback
    }
}

/// Low-latency live audio renderer for RTSP audio tracks (Opus / PCMA / PCMU / AAC / L16).
/// Lazily spins up AVAudioEngine on unmute and tears it down immediately on mute/stop for zero idle overhead.
private final class RTSPAudioOutput: @unchecked Sendable {
    private let queue: DispatchQueue
    private let pendingLock = NSLock()
    private var pendingBuffers: Int = 0

    private var engine: AVAudioEngine?
    private var playerNode: AVAudioPlayerNode?
    private var pcmFormat: AVAudioFormat?
    private var converter: AVAudioConverter?
    private var compressedFormat: AVAudioFormat?
    private var activeCodec: RTSPStreamPlayer.AudioCodecKind = .none
    private var configObserver: NSObjectProtocol?
    private var interruptObserver: NSObjectProtocol?
    private var needsRestart: Bool = false

    private static let alawTable: [Float] = (0..<256).map { i in
        let v = UInt8(i) ^ 0x55
        var t = Int32(v & 0x0F) << 4
        let seg = Int32((v & 0x70) >> 4)
        switch seg {
        case 0: t += 8
        case 1: t += 0x108
        default: t += 0x108; t <<= (seg - 1)
        }
        let sample = (v & 0x80) != 0 ? t : -t
        return Float(sample) / 32768.0
    }

    private static let ulawTable: [Float] = (0..<256).map { i in
        let v = ~UInt8(i)
        var t = (Int32(v & 0x0F) << 3) + 0x84
        t <<= Int32((v & 0x70) >> 4)
        let sample = (v & 0x80) != 0 ? (0x84 - t) : (t - 0x84)
        return Float(sample) / 32768.0
    }

    init(label: String) {
        self.queue = DispatchQueue(label: "com.camdeck.audio.\(label)", qos: .userInteractive)
    }

    deinit {
        teardownLocked()
    }

    func enqueue(payload: Data, codec: RTSPStreamPlayer.AudioCodecKind) {
        guard !payload.isEmpty, codec != .none else { return }
        pendingLock.lock()
        let backlog = pendingBuffers
        pendingLock.unlock()
        if backlog >= 10 {
            return
        }
        queue.async { [weak self] in
            self?.processPacketLocked(payload: payload, codec: codec)
        }
    }

    func stop() {
        queue.async { [weak self] in
            self?.teardownLocked()
        }
    }

    private func configureAudioSessionIfNeeded() {
        #if os(iOS) || os(tvOS)
        let session = AVAudioSession.sharedInstance()
        do {
            try session.setCategory(.playback, mode: .default, options: [.mixWithOthers])
            try session.setActive(true)
        } catch {
            // Keep going; AVAudioEngine may still recover on route change.
        }
        #endif
    }

    private func ensureEngineLocked(for codec: RTSPStreamPlayer.AudioCodecKind) -> Bool {
        if !needsRestart, activeCodec == codec, let eng = engine, let node = playerNode {
            if !eng.isRunning {
                configureAudioSessionIfNeeded()
                do {
                    try eng.start()
                } catch {
                    return false
                }
            }
            if !node.isPlaying {
                node.play()
            }
            return true
        }

        teardownLocked()
        needsRestart = false

        let sampleRate: Double
        let channels: UInt32
        var inASBD: AudioStreamBasicDescription? = nil
        switch codec {
        case .none:
            return false
        case .pcma(let sr, let ch), .pcmu(let sr, let ch), .l16(let sr, let ch, _):
            sampleRate = sr > 0 ? sr : 8000
            channels = max(1, min(2, ch))
        case .opus(let sr, let ch):
            sampleRate = sr > 0 ? sr : 48000
            channels = max(1, min(2, ch))
            // mFramesPerPacket = 0 is critical: Xiaomi cameras send 40ms (1920-sample) or 20ms (960-sample) Opus frames.
            inASBD = AudioStreamBasicDescription(
                mSampleRate: sampleRate,
                mFormatID: kAudioFormatOpus,
                mFormatFlags: 0,
                mBytesPerPacket: 0,
                mFramesPerPacket: 0,
                mBytesPerFrame: 0,
                mChannelsPerFrame: channels,
                mBitsPerChannel: 0,
                mReserved: 0
            )
        case .aac(let sr, let ch, _, _):
            sampleRate = sr > 0 ? sr : 16000
            channels = max(1, min(2, ch))
            inASBD = AudioStreamBasicDescription(
                mSampleRate: sampleRate,
                mFormatID: kAudioFormatMPEG4AAC,
                mFormatFlags: 0,
                mBytesPerPacket: 0,
                mFramesPerPacket: 1024,
                mBytesPerFrame: 0,
                mChannelsPerFrame: channels,
                mBitsPerChannel: 0,
                mReserved: 0
            )
        }

        guard let outFmt = AVAudioFormat(
            commonFormat: .pcmFormatFloat32,
            sampleRate: sampleRate,
            channels: channels,
            interleaved: false
        ) else {
            return false
        }

        if var asbd = inASBD {
            guard let inFmt = AVAudioFormat(streamDescription: &asbd),
                  let conv = AVAudioConverter(from: inFmt, to: outFmt) else {
                return false
            }
            self.compressedFormat = inFmt
            self.converter = conv
        }

        configureAudioSessionIfNeeded()

        let eng = AVAudioEngine()
        let node = AVAudioPlayerNode()
        eng.attach(node)
        eng.connect(node, to: eng.mainMixerNode, format: outFmt)
        eng.prepare()

        self.configObserver = NotificationCenter.default.addObserver(
            forName: .AVAudioEngineConfigurationChange,
            object: eng,
            queue: nil
        ) { [weak self] _ in
            self?.queue.async {
                self?.needsRestart = true
            }
        }
        #if os(iOS) || os(tvOS)
        self.interruptObserver = NotificationCenter.default.addObserver(
            forName: AVAudioSession.interruptionNotification,
            object: AVAudioSession.sharedInstance(),
            queue: nil
        ) { [weak self] note in
            let typeVal = (note.userInfo?[AVAudioSessionInterruptionTypeKey] as? UInt) ?? 0
            if typeVal == AVAudioSession.InterruptionType.ended.rawValue {
                self?.queue.async {
                    self?.needsRestart = true
                }
            }
        }
        #endif

        do {
            try eng.start()
            node.play()
        } catch {
            teardownLocked()
            return false
        }

        self.engine = eng
        self.playerNode = node
        self.pcmFormat = outFmt
        self.activeCodec = codec
        return true
    }

    private func teardownLocked() {
        if let obs = configObserver {
            NotificationCenter.default.removeObserver(obs)
            configObserver = nil
        }
        if let obs = interruptObserver {
            NotificationCenter.default.removeObserver(obs)
            interruptObserver = nil
        }
        playerNode?.stop()
        engine?.stop()
        engine?.reset()
        playerNode = nil
        engine = nil
        pcmFormat = nil
        converter = nil
        compressedFormat = nil
        activeCodec = .none
        needsRestart = false
        pendingLock.lock()
        pendingBuffers = 0
        pendingLock.unlock()
    }

    private func processPacketLocked(payload: Data, codec: RTSPStreamPlayer.AudioCodecKind) {
        guard ensureEngineLocked(for: codec),
              let node = playerNode,
              let outFmt = pcmFormat else {
            return
        }

        let buffers: [AVAudioPCMBuffer]
        switch codec {
        case .none:
            return
        case .pcma(_, let ch):
            buffers = decodeG711(payload: payload, table: Self.alawTable, format: outFmt, channels: Int(ch)).map { [$0] } ?? []
        case .pcmu(_, let ch):
            buffers = decodeG711(payload: payload, table: Self.ulawTable, format: outFmt, channels: Int(ch)).map { [$0] } ?? []
        case .l16(_, let ch, let littleEndian):
            buffers = decodeL16(payload: payload, format: outFmt, channels: Int(ch), littleEndian: littleEndian).map { [$0] } ?? []
        case .opus:
            buffers = decodeCompressed(packet: payload, format: outFmt, maxFrames: 5760).map { [$0] } ?? []
        case .aac(_, _, let sizeLen, let indexLen):
            buffers = decodeRFC3640AAC(payload: payload, sizeLen: sizeLen, indexLen: indexLen, format: outFmt)
        }

        for buf in buffers where buf.frameLength > 0 {
            pendingLock.lock()
            let cur = pendingBuffers
            if cur >= 10 {
                pendingLock.unlock()
                break
            }
            pendingBuffers = cur + 1
            pendingLock.unlock()
            node.scheduleBuffer(buf) { [weak self] in
                guard let self else { return }
                self.pendingLock.lock()
                if self.pendingBuffers > 0 { self.pendingBuffers -= 1 }
                self.pendingLock.unlock()
            }
        }
    }

    private func decodeG711(payload: Data, table: [Float], format: AVAudioFormat, channels: Int) -> AVAudioPCMBuffer? {
        let ch = max(1, channels)
        let frameCount = payload.count / ch
        guard frameCount > 0,
              let buf = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: AVAudioFrameCount(frameCount)),
              let chData = buf.floatChannelData else {
            return nil
        }
        buf.frameLength = AVAudioFrameCount(frameCount)
        payload.withUnsafeBytes { raw in
            guard let src = raw.bindMemory(to: UInt8.self).baseAddress else { return }
            if ch == 1 {
                let dst = chData[0]
                for i in 0..<frameCount {
                    dst[i] = table[Int(src[i])]
                }
            } else {
                let dst0 = chData[0]
                let dst1 = chData[1]
                for i in 0..<frameCount {
                    dst0[i] = table[Int(src[i * 2])]
                    dst1[i] = table[Int(src[i * 2 + 1])]
                }
            }
        }
        return buf
    }

    private func decodeL16(payload: Data, format: AVAudioFormat, channels: Int, littleEndian: Bool) -> AVAudioPCMBuffer? {
        let ch = max(1, channels)
        let frameCount = payload.count / (2 * ch)
        guard frameCount > 0,
              let buf = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: AVAudioFrameCount(frameCount)),
              let chData = buf.floatChannelData else {
            return nil
        }
        buf.frameLength = AVAudioFrameCount(frameCount)
        payload.withUnsafeBytes { raw in
            guard let src = raw.bindMemory(to: UInt8.self).baseAddress else { return }
            for i in 0..<frameCount {
                for c in 0..<ch {
                    let off = (i * ch + c) * 2
                    let sample: Int16 = littleEndian
                        ? Int16(bitPattern: UInt16(src[off]) | (UInt16(src[off + 1]) << 8))
                        : Int16(bitPattern: (UInt16(src[off]) << 8) | UInt16(src[off + 1]))
                    chData[c][i] = Float(sample) / 32768.0
                }
            }
        }
        return buf
    }

    private func decodeCompressed(packet: Data, format: AVAudioFormat, maxFrames: AVAudioFrameCount) -> AVAudioPCMBuffer? {
        guard !packet.isEmpty,
              let inFmt = compressedFormat,
              let conv = converter,
              let outBuf = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: maxFrames) else {
            return nil
        }
        let comp = AVAudioCompressedBuffer(format: inFmt, packetCapacity: 1, maximumPacketSize: max(64, packet.count))
        comp.packetCount = 1
        comp.byteLength = UInt32(packet.count)
        packet.withUnsafeBytes { raw in
            if let base = raw.baseAddress {
                memcpy(comp.data, base, packet.count)
            }
        }
        comp.packetDescriptions?.pointee = AudioStreamPacketDescription(
            mStartOffset: 0,
            mVariableFramesInPacket: 0,
            mDataByteSize: UInt32(packet.count)
        )
        var fed = false
        var err: NSError?
        let status = conv.convert(to: outBuf, error: &err) { _, outStatus in
            if fed {
                outStatus.pointee = .noDataNow
                return nil
            }
            fed = true
            outStatus.pointee = .haveData
            return comp
        }
        if status == .error || err != nil {
            conv.reset()
            return nil
        }
        return outBuf.frameLength > 0 ? outBuf : nil
    }

    private func decodeRFC3640AAC(payload: Data, sizeLen: Int, indexLen: Int, format: AVAudioFormat) -> [AVAudioPCMBuffer] {
        guard payload.count > 2 else { return [] }
        let bytes = [UInt8](payload)
        let auHeadersBits = (Int(bytes[0]) << 8) | Int(bytes[1])
        let auHeadersBytes = (auHeadersBits + 7) / 8
        let hdrBits = max(1, sizeLen + indexLen)
        guard auHeadersBytes > 0, 2 + auHeadersBytes <= bytes.count, hdrBits == 16 else {
            if let b = decodeCompressed(packet: payload, format: format, maxFrames: 2048) {
                return [b]
            }
            return []
        }
        let auCount = auHeadersBits / 16
        var sizes: [Int] = []
        sizes.reserveCapacity(auCount)
        for i in 0..<auCount {
            let off = 2 + i * 2
            guard off + 1 < bytes.count else { break }
            let word = (Int(bytes[off]) << 8) | Int(bytes[off + 1])
            sizes.append(word >> indexLen)
        }
        var dataOff = 2 + auHeadersBytes
        var out: [AVAudioPCMBuffer] = []
        for sz in sizes where sz > 0 && dataOff + sz <= bytes.count {
            let au = Data(bytes[dataOff..<(dataOff + sz)])
            dataOff += sz
            if let b = decodeCompressed(packet: au, format: format, maxFrames: 2048) {
                out.append(b)
            }
        }
        return out
    }
}
