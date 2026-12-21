import CoreGraphics
import CoreMedia
import CoreVideo
import Foundation
import VideoToolbox

/// VideoToolbox H264 硬编/硬解（WebRTC 媒体轨用）。
///
/// 编码：CVPixelBuffer（屏幕采集/摄像头）-> VTCompressionSession
/// 实时硬编 -> Annex-B（关键帧带 SPS/PPS）喂 llrtc_peer_send_video。
/// 解码：media_cb 的 H264 Annex-B 样本 -> VTDecompressionSession
/// 硬解 -> CGImage 渲染到远控/通话画面区（通话 JPEG 帧同为
/// CGImage 发布，界面层不用改）。
///
/// 线程：编/解码器内部锁保护会话状态，可从采集队列/回调
/// 线程调用；编码输出回调在 VideoToolbox 内部线程触发。
/// 未经 swiftc/真机验证（编写环境无 Xcode），VT API 签名
/// 按 Apple 文档写，首次 Mac 编译逐项对照。

/// CVPixelBuffer 构造/缩放工具（CGImage 采集路径转像素缓冲）。
enum PixelBufferFactory {
    /// CGImage -> BGRA CVPixelBuffer（指定尺寸拉伸绘制）。
    static func make(
        from image: CGImage, width: Int, height: Int
    ) -> CVPixelBuffer? {
        guard width > 0, height > 0 else { return nil }
        var pixelBuffer: CVPixelBuffer?
        let attrs: [CFString: Any] = [
            kCVPixelBufferIOSurfacePropertiesKey: [:] as CFDictionary
        ]
        let status = CVPixelBufferCreate(
            kCFAllocatorDefault, width, height,
            kCVPixelFormatType_32BGRA, attrs as CFDictionary,
            &pixelBuffer)
        guard status == kCVReturnSuccess, let pixelBuffer else {
            return nil
        }
        CVPixelBufferLockBaseAddress(pixelBuffer, [])
        defer { CVPixelBufferUnlockBaseAddress(pixelBuffer, []) }
        guard let base = CVPixelBufferGetBaseAddress(pixelBuffer),
              let context = CGContext(
                data: base, width: width, height: height,
                bitsPerComponent: 8,
                bytesPerRow: CVPixelBufferGetBytesPerRow(pixelBuffer),
                space: CGColorSpaceCreateDeviceRGB(),
                bitmapInfo: CGImageAlphaInfo.premultipliedFirst.rawValue
                    | CGBitmapInfo.byteOrder32Little.rawValue)
        else { return nil }
        context.interpolationQuality = .medium
        context.draw(
            image, in: CGRect(x: 0, y: 0, width: width, height: height))
        return pixelBuffer
    }

    /// VideoToolbox 硬编可直接吃的像素格式。ReplayKit
    /// 产出多为 420 biplanar（video/full range），摄像头
    /// 本壳配 BGRA；其余格式（如 10bit/planar）一律转
    /// BGRA 再喂，避免编码器对陌生格式逐帧报错。
    static func isEncoderFriendly(_ pixelBuffer: CVPixelBuffer) -> Bool {
        switch CVPixelBufferGetPixelFormatType(pixelBuffer) {
        case kCVPixelFormatType_32BGRA,
             kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
             kCVPixelFormatType_420YpCbCr8BiPlanarFullRange:
            return true
        default:
            return false
        }
    }

    /// 归一化到编码尺寸：同时受 maxWidth 与 maxLongEdge
    /// 约束（竖屏手机宽 1280 时高可达 2780、像素量远超
    /// 1080p，只限宽会把硬编 level/码率顶爆，首帧关键帧
    /// 过后 P 帧连续 malfunction 是真机实测形态）。
    /// alignTo16 时宽高向下对齐 16（H264 宏块尺寸，
    /// 降级档用，排除非对齐尺寸的裁剪/level 兼容问题）；
    /// 否则只保证偶数。尺寸与格式都合规时原样零拷贝返回。
    static func normalized(
        _ pixelBuffer: CVPixelBuffer,
        maxWidth: Int, maxLongEdge: Int, alignTo16: Bool
    ) -> CVPixelBuffer? {
        let width = CVPixelBufferGetWidth(pixelBuffer)
        let height = CVPixelBufferGetHeight(pixelBuffer)
        guard width > 0, height > 0 else { return nil }
        var scale = 1.0
        if width > maxWidth {
            scale = min(scale, Double(maxWidth) / Double(width))
        }
        let longEdge = max(width, height)
        if maxLongEdge > 0, longEdge > maxLongEdge {
            scale = min(scale, Double(maxLongEdge) / Double(longEdge))
        }
        let alignment = alignTo16 ? 16 : 2
        func aligned(_ value: Double) -> Int {
            let floored = Int(value) / alignment * alignment
            return max(alignment, floored)
        }
        let targetWidth = aligned(Double(width) * scale)
        let targetHeight = aligned(Double(height) * scale)
        if targetWidth == width, targetHeight == height,
           isEncoderFriendly(pixelBuffer) {
            return pixelBuffer
        }
        var cgImage: CGImage?
        VTCreateCGImageFromCVPixelBuffer(
            pixelBuffer, options: nil, imageOut: &cgImage)
        guard let cgImage else { return nil }
        return make(
            from: cgImage, width: targetWidth, height: targetHeight)
    }
}

/// H264 硬编码器（Annex-B 输出）。
///
/// 自恢复口径（真机故障：首帧关键帧到达对端后硬编连续
/// 失败 30 帧、旧代码关 WebRTC 且画面停在首帧）：
/// - 任一失败（建会话/格式转换/EncodeFrame 报错/输出
///   回调报错/长时间无输出）都立即失效当前
///   VTCompressionSession，下一帧重建并强制关键帧，
///   绝不让中毒会话逐帧重复同一错误；
/// - 同一档位连续失败 3 次自动降一档（分辨率/长边/
///   码率/帧率阶梯，见 ladder），最低档持续重试重建；
/// - 成功以「输出回调真产出 Annex-B」为准，不以
///   EncodeFrame 返回 noErr 为准（提交成功但输出已死
///   时旧代码会把失败计数清零，故障被掩盖）；
/// - PTS 用 host clock 单调时间，不用合成帧序号
///   （RealTime 编码器按 PTS 判断迟到/丢帧，合成 PTS
///   与真实到达节拍脱节会诱发丢帧与码率误判）。
final class H264Encoder: @unchecked Sendable {
    /// 编码输出（Annex-B 数据, 是否关键帧）。在 VT 线程回调。
    var onEncoded: (@Sendable (Data, Bool) -> Void)? {
        get { lock.lock(); defer { lock.unlock() }; return _onEncoded }
        set { lock.lock(); _onEncoded = newValue; lock.unlock() }
    }
    private var _onEncoded: (@Sendable (Data, Bool) -> Void)?

    /// 诊断日志（首败/降档/恢复时触发，不逐帧刷）。
    var onDiagnostic: (@Sendable (String) -> Void)? {
        get { lock.lock(); defer { lock.unlock() }; return _onDiagnostic }
        set { lock.lock(); _onDiagnostic = newValue; lock.unlock() }
    }
    private var _onDiagnostic: (@Sendable (String) -> Void)?

    /// 降级阶梯：档位越高分辨率/长边/码率/帧率越低，
    /// 1 档起宽高对齐 16。0 档长边上限 2880 只挡异常
    /// 大帧，不改变既有 1280 宽竖屏档的实际尺寸。
    private struct Ladder {
        var maxWidthScale: Double
        var maxLongEdge: Int
        var bitrateScale: Double
        var fpsCap: Int
        var alignTo16: Bool
    }
    private static let ladder: [Ladder] = [
        Ladder(maxWidthScale: 1.0, maxLongEdge: 2880,
               bitrateScale: 1.0, fpsCap: 30, alignTo16: false),
        Ladder(maxWidthScale: 0.75, maxLongEdge: 1920,
               bitrateScale: 0.6, fpsCap: 15, alignTo16: true),
        Ladder(maxWidthScale: 0.5, maxLongEdge: 1280,
               bitrateScale: 0.35, fpsCap: 12, alignTo16: true),
        Ladder(maxWidthScale: 0.375, maxLongEdge: 960,
               bitrateScale: 0.22, fpsCap: 10, alignTo16: true),
    ]
    /// 同档连续失败多少次降一档。
    private static let failuresPerLevel = 3

    private let lock = NSLock()
    private var session: VTCompressionSession?
    private var sessionWidth = 0
    private var sessionHeight = 0
    private var maxWidth = 1280
    private var fps = 15
    private var forceKeyframeNext = true
    /// 输出回调报错/无输出看门狗置位，下一帧 encode
    /// 先失效旧会话再重建（不在 VT 回调线程里直接
    /// Invalidate，避免与编码器内部锁互等）。
    private var sessionBroken = false
    private var level = 0
    private var failuresAtLevel = 0
    private var submittedSinceOutput = 0
    private var lastPtsSeconds = 0.0
    private var _consecutiveFailures = 0
    private var _lastFailureReason: String?
    private var _lastOutputAt: Date?

    /// 连续编码失败计数（上层据此报错/降级提示并继续
    /// 尝试硬编，不关会话；真产出帧后清零。远控不切
    /// JPEG，通话可切 JPEG 信令帧保底）。
    var consecutiveFailures: Int {
        lock.lock(); defer { lock.unlock() }
        return _consecutiveFailures
    }

    /// 当前降级档位（0=原档）。
    var degradationLevel: Int {
        lock.lock(); defer { lock.unlock() }
        return level
    }

    /// 最近一次失败的详细原因（含 VT status 码）。
    var lastFailureReason: String? {
        lock.lock(); defer { lock.unlock() }
        return _lastFailureReason
    }

    /// 最近一次真产出编码帧的时间（上层无输出降级判定）。
    var lastOutputAt: Date? {
        lock.lock(); defer { lock.unlock() }
        return _lastOutputAt
    }

    /// 目标档位（远控画质选择/通话固定档）。真变化时
    /// 回到原档、重建会话并强制关键帧；同值重复调用
    /// （上层逐帧同步）无副作用，不打断降级恢复。
    func setTarget(maxWidth: Int, fps: Int) {
        lock.lock()
        let clampedWidth = max(320, maxWidth)
        let clampedFps = min(30, max(5, fps))
        let changed = clampedWidth != self.maxWidth
            || clampedFps != self.fps
        self.maxWidth = clampedWidth
        self.fps = clampedFps
        if changed {
            level = 0
            failuresAtLevel = 0
            sessionBroken = true
            forceKeyframeNext = true
        }
        lock.unlock()
    }

    /// 下一帧强制关键帧（连接刚建立/对端请求时）。
    func requestKeyframe() {
        lock.lock()
        forceKeyframeNext = true
        lock.unlock()
    }

    func reset() {
        lock.lock()
        let old = session
        session = nil
        sessionWidth = 0
        sessionHeight = 0
        forceKeyframeNext = true
        sessionBroken = false
        level = 0
        failuresAtLevel = 0
        submittedSinceOutput = 0
        _consecutiveFailures = 0
        _lastFailureReason = nil
        _lastOutputAt = nil
        lock.unlock()
        if let old {
            VTCompressionSessionCompleteFrames(
                old, untilPresentationTimeStamp: .invalid)
            VTCompressionSessionInvalidate(old)
        }
    }

    /// 编一帧。返回 false 表示本帧未成功提交/会话已判定
    /// 失效，下一帧会自动重建（必要时降档）重试；上层
    /// 只需据 consecutiveFailures 报错/降级提示，不要关
    /// WebRTC 会话（远控不切 JPEG）。
    @discardableResult
    func encode(_ pixelBuffer: CVPixelBuffer) -> Bool {
        lock.lock()
        let currentLevel = level
        let rung = Self.ladder[currentLevel]
        let targetMaxWidth = max(
            320, Int(Double(maxWidth) * rung.maxWidthScale))
        let targetFps = min(fps, rung.fpsCap)
        let broken = sessionBroken
        sessionBroken = false
        var stale: VTCompressionSession?
        if broken {
            stale = session
            session = nil
            sessionWidth = 0
            sessionHeight = 0
            forceKeyframeNext = true
        }
        lock.unlock()
        if let stale {
            VTCompressionSessionInvalidate(stale)
        }
        guard let scaled = PixelBufferFactory.normalized(
            pixelBuffer, maxWidth: targetMaxWidth,
            maxLongEdge: rung.maxLongEdge,
            alignTo16: rung.alignTo16) else {
            registerFailure(
                reason: "帧归一化失败（源 "
                    + "\(CVPixelBufferGetWidth(pixelBuffer))×"
                    + "\(CVPixelBufferGetHeight(pixelBuffer)) "
                    + "格式 0x"
                    + String(
                        CVPixelBufferGetPixelFormatType(pixelBuffer),
                        radix: 16)
                    + "，目标宽≤\(targetMaxWidth)）",
                invalidateSession: false)
            return false
        }
        let width = CVPixelBufferGetWidth(scaled)
        let height = CVPixelBufferGetHeight(scaled)
        lock.lock()
        if session == nil || width != sessionWidth
            || height != sessionHeight {
            let old = session
            session = nil
            lock.unlock()
            if let old {
                VTCompressionSessionInvalidate(old)
            }
            guard let created = makeSession(
                width: width, height: height, fps: targetFps,
                bitrateScale: rung.bitrateScale) else {
                registerFailure(
                    reason: "VTCompressionSession 创建/配置失败"
                        + "（\(width)×\(height)@\(targetFps)fps"
                        + "，降级档 \(currentLevel)）",
                    invalidateSession: false)
                return false
            }
            lock.lock()
            session = created
            sessionWidth = width
            sessionHeight = height
            forceKeyframeNext = true
        }
        guard let active = session else {
            lock.unlock()
            registerFailure(
                reason: "编码会话不存在且重建未完成",
                invalidateSession: false)
            return false
        }
        let force = forceKeyframeNext
        forceKeyframeNext = false
        // host clock 单调 PTS：与真实到达节拍一致，且
        // 跨会话重建不倒退；同毫秒多帧强制递增 1ms。
        let hostSeconds = CMTimeGetSeconds(
            CMClockGetTime(CMClockGetHostTimeClock()))
        let ptsSeconds = max(hostSeconds, lastPtsSeconds + 0.001)
        lastPtsSeconds = ptsSeconds
        let pts = CMTime(
            seconds: ptsSeconds, preferredTimescale: 1_000_000)
        lock.unlock()

        var frameProperties: CFDictionary?
        if force {
            frameProperties = [
                kVTEncodeFrameOptionKey_ForceKeyFrame: true
            ] as CFDictionary
        }
        var infoFlags = VTEncodeInfoFlags()
        let status = VTCompressionSessionEncodeFrame(
            active, imageBuffer: scaled,
            presentationTimeStamp: pts,
            duration: CMTime(
                value: 1, timescale: CMTimeScale(targetFps)),
            frameProperties: frameProperties,
            sourceFrameRefcon: nil, infoFlagsOut: &infoFlags)
        if status != noErr {
            registerFailure(
                reason: "VTCompressionSessionEncodeFrame 失败"
                    + " status=\(status)"
                    + "（\(width)×\(height)@\(targetFps)fps"
                    + "，关键帧=\(force)，降级档 \(currentLevel)）",
                invalidateSession: true)
            return false
        }
        // 提交成功不等于编码器活着：连续提交多帧无输出
        // 回调（RealTime 静默丢帧/编码器已死）同样判定
        // 失效重建。阈值约 3 秒帧量，容忍正常流水线延迟。
        lock.lock()
        submittedSinceOutput += 1
        let starved = submittedSinceOutput
            > max(45, targetFps * 3)
        lock.unlock()
        if starved {
            registerFailure(
                reason: "编码器连续提交无输出回调"
                    + "（\(width)×\(height)@\(targetFps)fps"
                    + "，降级档 \(currentLevel)）",
                invalidateSession: true)
            return false
        }
        return true
    }

    /// 统一失败登记：计数、按阶梯降档、必要时失效会话。
    /// invalidateSession 时只置 broken 标志并在下帧
    /// encode 真正 Invalidate（本函数可被 VT 输出回调
    /// 线程调用，不在回调里直接拆会话）。
    private func registerFailure(
        reason: String, invalidateSession: Bool
    ) {
        lock.lock()
        _consecutiveFailures += 1
        failuresAtLevel += 1
        _lastFailureReason = reason
        submittedSinceOutput = 0
        if invalidateSession {
            sessionBroken = true
        }
        forceKeyframeNext = true
        var diagnostic: String?
        if failuresAtLevel >= Self.failuresPerLevel,
           level < Self.ladder.count - 1 {
            level += 1
            failuresAtLevel = 0
            sessionBroken = true
            diagnostic = "H264 硬编降档至 \(level) 档重试：\(reason)"
        } else if _consecutiveFailures == 1 {
            diagnostic = "H264 硬编失败，下一帧重建会话重试：\(reason)"
        }
        let callback = _onDiagnostic
        lock.unlock()
        if let diagnostic {
            callback?(diagnostic)
        }
    }

    /// 输出回调报错（VT 线程）：登记失败并标记会话失效，
    /// 下一帧重建+关键帧；不直接 Invalidate。
    fileprivate func noteOutputFailure(status: OSStatus) {
        registerFailure(
            reason: "编码输出回调失败 status=\(status)"
                + "（降级档 \(degradationLevel)）",
            invalidateSession: true)
    }

    /// 真产出 Annex-B 帧：失败计数清零（降级档位保留，
    /// 避免在原档与降档之间反复横跳；setTarget 变化或
    /// reset 时才回原档）。
    fileprivate func noteOutputSuccess() {
        lock.lock()
        let recovered = _consecutiveFailures > 0
        let recoveredLevel = level
        _consecutiveFailures = 0
        failuresAtLevel = 0
        submittedSinceOutput = 0
        _lastOutputAt = Date()
        let callback = _onDiagnostic
        lock.unlock()
        if recovered {
            callback?(
                "H264 硬编已恢复输出（当前降级档 \(recoveredLevel)）")
        }
    }

    private func makeSession(
        width: Int, height: Int, fps: Int, bitrateScale: Double
    ) -> VTCompressionSession? {
        var created: VTCompressionSession?
        let status = VTCompressionSessionCreate(
            allocator: kCFAllocatorDefault,
            width: Int32(width), height: Int32(height),
            codecType: kCMVideoCodecType_H264,
            encoderSpecification: nil,
            imageBufferAttributes: nil,
            compressedDataAllocator: nil,
            outputCallback: h264EncoderOutputCallback,
            refcon: Unmanaged.passUnretained(self).toOpaque(),
            compressionSessionOut: &created)
        guard status == noErr, let created else { return nil }
        func setProperty(_ key: CFString, _ value: CFTypeRef) -> Bool {
            VTSessionSetProperty(created, key: key, value: value)
                == noErr
        }
        // 实时模式 + 不重排（无 B 帧延迟，远控/通话要低延迟）。
        _ = setProperty(
            kVTCompressionPropertyKey_RealTime, kCFBooleanTrue)
        _ = setProperty(
            kVTCompressionPropertyKey_AllowFrameReordering,
            kCFBooleanFalse)
        _ = setProperty(
            kVTCompressionPropertyKey_AllowTemporalCompression,
            kCFBooleanTrue)
        // Profile 逐级回退并核对设置结果：个别机型/尺寸
        // 下 High 不被硬编接受时，旧代码忽略设置失败、
        // 会话带着不一致配置逐帧报错；Baseline 兼容性
        // 最高且对端解码无压力。
        let profiles: [CFString] = [
            kVTProfileLevel_H264_High_AutoLevel,
            kVTProfileLevel_H264_Main_AutoLevel,
            kVTProfileLevel_H264_Baseline_AutoLevel,
        ]
        var profileSet = false
        for profile in profiles {
            if setProperty(
                kVTCompressionPropertyKey_ProfileLevel, profile) {
                profileSet = true
                break
            }
        }
        guard profileSet else {
            VTCompressionSessionInvalidate(created)
            return nil
        }
        // 关键帧间隔约 2 秒：丢包恢复与中途加入的平衡；
        // 帧数与时长双限，低帧率降级档也不拖长恢复。
        _ = setProperty(
            kVTCompressionPropertyKey_MaxKeyFrameInterval,
            NSNumber(value: fps * 2))
        _ = setProperty(
            kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration,
            NSNumber(value: 2.0))
        _ = setProperty(
            kVTCompressionPropertyKey_ExpectedFrameRate,
            NSNumber(value: fps))
        // 码率按像素量估：屏 1280×720@15 ≈ 1.7Mbps，
        // 通话 640×480@15 ≈ 0.55Mbps，钳在 0.4~6Mbps，
        // 再乘降级档系数（下限 200kbps 保画面可辨）。
        let baseBitrate = min(
            6_000_000,
            max(400_000, Int(Double(width * height * fps) * 0.12)))
        let bitrate = max(
            200_000, Int(Double(baseBitrate) * bitrateScale))
        _ = setProperty(
            kVTCompressionPropertyKey_AverageBitRate,
            NSNumber(value: bitrate))
        // 数据率上限（字节/秒，留 25% 余量）：防关键帧
        // 突发把实时编码器/链路顶到逐帧丢弃。
        let dataRateLimit = [
            NSNumber(value: bitrate / 8 * 5 / 4),
            NSNumber(value: 1),
        ] as CFArray
        _ = setProperty(
            kVTCompressionPropertyKey_DataRateLimits, dataRateLimit)
        guard VTCompressionSessionPrepareToEncodeFrames(created)
            == noErr else {
            VTCompressionSessionInvalidate(created)
            return nil
        }
        return created
    }

    /// VT 输出回调转入：AVCC 样本 -> Annex-B，关键帧前置
    /// SPS/PPS（对端解码器靠它建格式描述）。
    fileprivate func handleEncodedSample(_ sampleBuffer: CMSampleBuffer) {
        guard let dataBuffer = CMSampleBufferGetDataBuffer(sampleBuffer)
        else {
            noteOutputFailure(status: -2)
            return
        }
        let isKeyframe = Self.isKeyframe(sampleBuffer)
        var annexB = Data()
        if isKeyframe,
           let format = CMSampleBufferGetFormatDescription(sampleBuffer) {
            for index in 0..<2 {
                var ptr: UnsafePointer<UInt8>?
                var size = 0
                var count = 0
                var headerLength: Int32 = 0
                let status =
                    CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                        format, parameterSetIndex: index,
                        parameterSetPointerOut: &ptr,
                        parameterSetSizeOut: &size,
                        parameterSetCountOut: &count,
                        nalUnitHeaderLengthOut: &headerLength)
                if status == noErr, let ptr, size > 0 {
                    annexB.append(contentsOf: [0, 0, 0, 1])
                    annexB.append(Data(bytes: ptr, count: size))
                }
            }
        }
        let totalLength = CMBlockBufferGetDataLength(dataBuffer)
        guard totalLength > 0 else {
            noteOutputFailure(status: -3)
            return
        }
        var avcc = Data(count: totalLength)
        let copyStatus = avcc.withUnsafeMutableBytes { dst in
            CMBlockBufferCopyDataBytes(
                dataBuffer, atOffset: 0, dataLength: totalLength,
                destination: dst.baseAddress!)
        }
        guard copyStatus == kCMBlockBufferNoErr else {
            noteOutputFailure(status: copyStatus)
            return
        }
        // AVCC（4 字节大端长度前缀）逐 NAL 转 Annex-B 起始码。
        var offset = 0
        while offset + 4 <= avcc.count {
            let length = avcc.withUnsafeBytes { raw -> Int in
                let base = raw.bindMemory(to: UInt8.self).baseAddress!
                return Int(base[offset]) << 24
                    | Int(base[offset + 1]) << 16
                    | Int(base[offset + 2]) << 8
                    | Int(base[offset + 3])
            }
            offset += 4
            guard length > 0, offset + length <= avcc.count else {
                break
            }
            annexB.append(contentsOf: [0, 0, 0, 1])
            annexB.append(avcc.subdata(in: offset..<(offset + length)))
            offset += length
        }
        guard !annexB.isEmpty else {
            noteOutputFailure(status: -1)
            return
        }
        noteOutputSuccess()
        onEncoded?(annexB, isKeyframe)
    }

    private static func isKeyframe(
        _ sampleBuffer: CMSampleBuffer
    ) -> Bool {
        guard let attachments = CMSampleBufferGetSampleAttachmentsArray(
            sampleBuffer, createIfNecessary: false),
            CFArrayGetCount(attachments) > 0,
            let first = CFArrayGetValueAtIndex(attachments, 0)
        else {
            return true
        }
        let dict = unsafeBitCast(first, to: CFDictionary.self)
        let key = Unmanaged.passUnretained(
            kCMSampleAttachmentKey_NotSync).toOpaque()
        guard let value = CFDictionaryGetValue(dict, key) else {
            // NotSync 缺失即关键帧。
            return true
        }
        // NotSync=true 为非关键帧。
        return !CFBooleanGetValue(
            unsafeBitCast(value, to: CFBoolean.self))
    }
}

private func h264EncoderOutputCallback(
    _ refcon: UnsafeMutableRawPointer?,
    _ sourceFrameRefcon: UnsafeMutableRawPointer?,
    _ status: OSStatus,
    _ infoFlags: VTEncodeInfoFlags,
    _ sampleBuffer: CMSampleBuffer?
) {
    guard let refcon else { return }
    let encoder = Unmanaged<H264Encoder>.fromOpaque(refcon)
        .takeUnretainedValue()
    if status != noErr {
        // 输出层报错同样判定会话失效（下一帧重建+降档），
        // 旧代码静默吞掉，编码器已死也无人知道。
        encoder.noteOutputFailure(status: status)
        return
    }
    // sampleBuffer 为空多为 RealTime 丢帧：单帧丢弃正常，
    // 持续无输出由 encode 侧看门狗判定失效重建。
    guard let sampleBuffer else { return }
    encoder.handleEncodedSample(sampleBuffer)
}

/// H264 硬解码器（Annex-B 输入 -> CGImage）。
final class H264Decoder: @unchecked Sendable {
    private let lock = NSLock()
    private var session: VTDecompressionSession?
    private var formatDescription: CMFormatDescription?
    private var sps = Data()
    private var pps = Data()
    private var decodedBuffer: CVPixelBuffer?
    /// 连续解码失败计数（上层据此重置解码器并报错；
    /// 远控不回退 JPEG）。
    private(set) var consecutiveFailures = 0

    func reset() {
        lock.lock()
        let old = session
        session = nil
        formatDescription = nil
        sps = Data()
        pps = Data()
        decodedBuffer = nil
        consecutiveFailures = 0
        lock.unlock()
        if let old {
            VTDecompressionSessionInvalidate(old)
        }
    }

    /// 解一帧 Annex-B。返回 nil：等 SPS/PPS/关键帧或解码
    /// 失败（consecutiveFailures 区分：等关键帧不计数）。
    func decode(annexB: Data) -> CGImage? {
        let nals = Self.splitAnnexB(annexB)
        guard !nals.isEmpty else {
            noteFailure()
            return nil
        }
        var newSps: Data?
        var newPps: Data?
        var avcc = Data()
        for nal in nals {
            guard let header = nal.first else { continue }
            switch header & 0x1F {
            case 7: newSps = nal
            case 8: newPps = nal
            case 9: continue  // AUD 不喂解码器
            default:
                var length = UInt32(nal.count).bigEndian
                withUnsafeBytes(of: &length) { avcc.append(contentsOf: $0) }
                avcc.append(nal)
            }
        }
        lock.lock()
        if let newSps { sps = newSps }
        if let newPps { pps = newPps }
        let currentSps = sps
        let currentPps = pps
        let hasSession = session != nil
        lock.unlock()
        // 会话不存在或本帧带参数集时重建：参数集只随
        // 关键帧来，重建成本可接受且保证尺寸变化跟随。
        if !hasSession || newSps != nil || newPps != nil {
            guard !currentSps.isEmpty, !currentPps.isEmpty else {
                // 还没收到参数集，等关键帧，不算失败。
                return nil
            }
            guard rebuildSession(sps: currentSps, pps: currentPps)
            else {
                noteFailure()
                return nil
            }
        }
        guard !avcc.isEmpty else { return nil }
        lock.lock()
        let active = session
        let format = formatDescription
        decodedBuffer = nil
        lock.unlock()
        guard let active, let format,
              let sampleBuffer = Self.makeSampleBuffer(
                avcc: avcc, format: format) else {
            noteFailure()
            return nil
        }
        var infoFlags = VTDecodeInfoFlags()
        let status = VTDecompressionSessionDecodeFrame(
            active, sampleBuffer: sampleBuffer,
            flags: VTDecodeFrameFlags(rawValue: 0),
            frameRefcon: nil, infoFlagsOut: &infoFlags)
        VTDecompressionSessionWaitForAsynchronousFrames(active)
        lock.lock()
        let pixelBuffer = decodedBuffer
        decodedBuffer = nil
        lock.unlock()
        guard status == noErr, let pixelBuffer else {
            noteFailure()
            return nil
        }
        var cgImage: CGImage?
        VTCreateCGImageFromCVPixelBuffer(
            pixelBuffer, options: nil, imageOut: &cgImage)
        if cgImage != nil {
            lock.lock()
            consecutiveFailures = 0
            lock.unlock()
        } else {
            noteFailure()
        }
        return cgImage
    }

    private func noteFailure() {
        lock.lock()
        consecutiveFailures += 1
        lock.unlock()
    }

    private func rebuildSession(sps: Data, pps: Data) -> Bool {
        var format: CMFormatDescription?
        let status: OSStatus = sps.withUnsafeBytes { spsRaw in
            pps.withUnsafeBytes { ppsRaw in
                let pointers: [UnsafePointer<UInt8>] = [
                    spsRaw.bindMemory(to: UInt8.self).baseAddress!,
                    ppsRaw.bindMemory(to: UInt8.self).baseAddress!,
                ]
                let sizes = [sps.count, pps.count]
                return CMVideoFormatDescriptionCreateFromH264ParameterSets(
                    allocator: kCFAllocatorDefault,
                    parameterSetCount: 2,
                    parameterSetPointers: pointers,
                    parameterSetSizes: sizes,
                    nalUnitHeaderLength: 4,
                    formatDescriptionOut: &format)
            }
        }
        guard status == noErr, let format else { return false }
        var callbackRecord = VTDecompressionOutputCallbackRecord(
            decompressionOutputCallback: h264DecoderOutputCallback,
            decompressionOutputRefCon:
                Unmanaged.passUnretained(self).toOpaque())
        let imageAttrs: [CFString: Any] = [
            kCVPixelBufferPixelFormatTypeKey:
                kCVPixelFormatType_32BGRA
        ]
        var created: VTDecompressionSession?
        let createStatus = VTDecompressionSessionCreate(
            allocator: kCFAllocatorDefault,
            formatDescription: format,
            decoderSpecification: nil,
            imageBufferAttributes: imageAttrs as CFDictionary,
            outputCallback: &callbackRecord,
            decompressionSessionOut: &created)
        guard createStatus == noErr, let created else { return false }
        lock.lock()
        let old = session
        session = created
        formatDescription = format
        lock.unlock()
        if let old {
            VTDecompressionSessionInvalidate(old)
        }
        return true
    }

    fileprivate func handleDecodedBuffer(_ pixelBuffer: CVPixelBuffer) {
        lock.lock()
        decodedBuffer = pixelBuffer
        lock.unlock()
    }

    private static func makeSampleBuffer(
        avcc: Data, format: CMFormatDescription
    ) -> CMSampleBuffer? {
        var blockBuffer: CMBlockBuffer?
        var status = CMBlockBufferCreateEmpty(
            allocator: kCFAllocatorDefault, capacity: 1,
            flags: 0, blockBufferOut: &blockBuffer)
        guard status == kCMBlockBufferNoErr, let blockBuffer else {
            return nil
        }
        status = avcc.withUnsafeBytes { raw in
            CMBlockBufferAppendMemoryBlock(
                blockBuffer,
                memoryBlock: UnsafeMutableRawPointer(
                    mutating: raw.baseAddress!),
                length: avcc.count,
                blockAllocator: kCFAllocatorNull,
                customBlockSource: nil,
                offsetToData: 0, dataLength: avcc.count, flags: 0)
        }
        guard status == kCMBlockBufferNoErr else { return nil }
        var timing = CMSampleTimingInfo(
            duration: .invalid,
            presentationTimeStamp: .zero,
            decodeTimeStamp: .invalid)
        var sampleSize = avcc.count
        var sampleBuffer: CMSampleBuffer?
        status = CMSampleBufferCreateReady(
            allocator: kCFAllocatorDefault,
            dataBuffer: blockBuffer,
            formatDescription: format,
            sampleCount: 1,
            sampleTimingEntryCount: 1,
            sampleTimingArray: &timing,
            sampleSizeEntryCount: 1,
            sampleSizeArray: &sampleSize,
            sampleBufferOut: &sampleBuffer)
        guard status == noErr else { return nil }
        return sampleBuffer
    }

    /// Annex-B 切 NAL（兼容 3/4 字节起始码，防竞争字节
    /// 0x03 不处理——VT/llwebrtc 产出为标准 Annex-B，
    /// 解码器内部处理 emulation prevention）。
    static func splitAnnexB(_ data: Data) -> [Data] {
        var starts: [(offset: Int, headerLength: Int)] = []
        data.withUnsafeBytes { raw in
            let bytes = raw.bindMemory(to: UInt8.self)
            var i = 0
            while i + 3 <= bytes.count {
                if bytes[i] == 0, bytes[i + 1] == 0 {
                    if i + 4 <= bytes.count, bytes[i + 2] == 0,
                       bytes[i + 3] == 1 {
                        starts.append((i, 4))
                        i += 4
                        continue
                    }
                    if bytes[i + 2] == 1 {
                        starts.append((i, 3))
                        i += 3
                        continue
                    }
                }
                i += 1
            }
        }
        var nals: [Data] = []
        for (index, start) in starts.enumerated() {
            let begin = start.offset + start.headerLength
            let end = index + 1 < starts.count
                ? starts[index + 1].offset : data.count
            if begin < end {
                nals.append(data.subdata(in: begin..<end))
            }
        }
        return nals
    }
}

private func h264DecoderOutputCallback(
    _ refcon: UnsafeMutableRawPointer?,
    _ sourceFrameRefcon: UnsafeMutableRawPointer?,
    _ status: OSStatus,
    _ infoFlags: VTDecodeInfoFlags,
    _ imageBuffer: CVImageBuffer?,
    _ presentationTimeStamp: CMTime,
    _ presentationDuration: CMTime
) {
    guard status == noErr, let refcon, let imageBuffer else { return }
    let decoder = Unmanaged<H264Decoder>.fromOpaque(refcon)
        .takeUnretainedValue()
    decoder.handleDecodedBuffer(imageBuffer)
}

/// I420 平面 -> CGImage（media_cb kind 2，VP8 解码或对端
/// 原始帧时）。BT.601 limited range 转换；逐像素 Swift
/// 循环只作兜底路径，正常 H264 轨不走这里。
enum I420Converter {
    static func cgImage(data: Data, width: Int, height: Int) -> CGImage? {
        guard width > 0, height > 0,
              data.count >= width * height * 3 / 2 else { return nil }
        let chromaWidth = (width + 1) / 2
        let chromaHeight = (height + 1) / 2
        let ySize = width * height
        let uSize = chromaWidth * chromaHeight
        var bgra = Data(count: width * height * 4)
        data.withUnsafeBytes { srcRaw in
            bgra.withUnsafeMutableBytes { dstRaw in
                let src = srcRaw.bindMemory(to: UInt8.self).baseAddress!
                let dst = dstRaw.bindMemory(to: UInt8.self).baseAddress!
                for row in 0..<height {
                    for col in 0..<width {
                        let y = Double(src[row * width + col])
                        let uIndex = ySize
                            + (row / 2) * chromaWidth + col / 2
                        let vIndex = ySize + uSize
                            + (row / 2) * chromaWidth + col / 2
                        let u = Double(src[uIndex]) - 128
                        let v = Double(src[vIndex]) - 128
                        let yy = 1.164 * (y - 16)
                        let r = yy + 1.596 * v
                        let g = yy - 0.813 * v - 0.391 * u
                        let b = yy + 2.018 * u
                        let offset = (row * width + col) * 4
                        dst[offset] = UInt8(clamping: Int(b))
                        dst[offset + 1] = UInt8(clamping: Int(g))
                        dst[offset + 2] = UInt8(clamping: Int(r))
                        dst[offset + 3] = 255
                    }
                }
            }
        }
        guard let provider = CGDataProvider(data: bgra as CFData)
        else { return nil }
        return CGImage(
            width: width, height: height,
            bitsPerComponent: 8, bitsPerPixel: 32,
            bytesPerRow: width * 4,
            space: CGColorSpaceCreateDeviceRGB(),
            bitmapInfo: CGBitmapInfo(
                rawValue: CGImageAlphaInfo.premultipliedFirst.rawValue
                    | CGBitmapInfo.byteOrder32Little.rawValue),
            provider: provider, decode: nil,
            shouldInterpolate: true, intent: .defaultIntent)
    }
}
