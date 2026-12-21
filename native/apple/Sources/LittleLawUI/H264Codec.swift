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
/// 硬解 -> CGImage 渲染到远控/通话画面区（与 JPEG 帧同为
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

    /// 像素缓冲缩到 maxWidth 内（等比、不放大、偶数尺寸）。
    /// 已不宽于上限且尺寸为偶数时原样返回。
    static func scaled(
        _ pixelBuffer: CVPixelBuffer, maxWidth: Int
    ) -> CVPixelBuffer? {
        let width = CVPixelBufferGetWidth(pixelBuffer)
        let height = CVPixelBufferGetHeight(pixelBuffer)
        guard width > 0, height > 0 else { return nil }
        if width <= maxWidth, width % 2 == 0, height % 2 == 0 {
            return pixelBuffer
        }
        var cgImage: CGImage?
        VTCreateCGImageFromCVPixelBuffer(
            pixelBuffer, options: nil, imageOut: &cgImage)
        guard let cgImage else { return nil }
        let scaled = JPEGEncoder.scale(cgImage, maxWidth: maxWidth)
            ?? cgImage
        let targetWidth = max(2, scaled.width - scaled.width % 2)
        let targetHeight = max(2, scaled.height - scaled.height % 2)
        return make(
            from: scaled, width: targetWidth, height: targetHeight)
    }
}

/// H264 硬编码器（Annex-B 输出）。
final class H264Encoder: @unchecked Sendable {
    /// 编码输出（Annex-B 数据, 是否关键帧）。在 VT 线程回调。
    var onEncoded: (@Sendable (Data, Bool) -> Void)? {
        get { lock.lock(); defer { lock.unlock() }; return _onEncoded }
        set { lock.lock(); _onEncoded = newValue; lock.unlock() }
    }
    private var _onEncoded: (@Sendable (Data, Bool) -> Void)?

    private let lock = NSLock()
    private var session: VTCompressionSession?
    private var sessionWidth = 0
    private var sessionHeight = 0
    private var frameIndex: Int64 = 0
    private var maxWidth = 1280
    private var fps = 15
    private var forceKeyframeNext = true
    /// 连续编码失败计数（上层据此回退 JPEG，不逐帧刷日志）。
    private(set) var consecutiveFailures = 0

    /// 目标档位（远控画质选择/通话固定档）。变化后下一帧
    /// 重建会话并强制关键帧。
    func setTarget(maxWidth: Int, fps: Int) {
        lock.lock()
        let changed = maxWidth != self.maxWidth || fps != self.fps
        self.maxWidth = max(320, maxWidth)
        self.fps = min(30, max(5, fps))
        if changed {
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
        frameIndex = 0
        forceKeyframeNext = true
        consecutiveFailures = 0
        lock.unlock()
        if let old {
            VTCompressionSessionCompleteFrames(
                old, untilPresentationTimeStamp: .invalid)
            VTCompressionSessionInvalidate(old)
        }
    }

    /// 编一帧。返回 false 表示本帧编码失败（会话创建失败/
    /// 缩放失败/VT 报错），调用方计数决定是否回退。
    @discardableResult
    func encode(_ pixelBuffer: CVPixelBuffer) -> Bool {
        lock.lock()
        let targetMaxWidth = maxWidth
        let targetFps = fps
        lock.unlock()
        guard let scaled = PixelBufferFactory.scaled(
            pixelBuffer, maxWidth: targetMaxWidth) else {
            noteFailure()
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
                width: width, height: height, fps: targetFps) else {
                noteFailure()
                return false
            }
            lock.lock()
            session = created
            sessionWidth = width
            sessionHeight = height
            frameIndex = 0
            forceKeyframeNext = true
        }
        guard let active = session else {
            lock.unlock()
            noteFailure()
            return false
        }
        let force = forceKeyframeNext
        forceKeyframeNext = false
        frameIndex += 1
        let pts = CMTime(
            value: frameIndex, timescale: CMTimeScale(targetFps))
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
            noteFailure()
            return false
        }
        lock.lock()
        consecutiveFailures = 0
        lock.unlock()
        return true
    }

    private func noteFailure() {
        lock.lock()
        consecutiveFailures += 1
        lock.unlock()
    }

    private func makeSession(
        width: Int, height: Int, fps: Int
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
        // 实时模式 + 不重排（无 B 帧延迟，远控/通话要低延迟）。
        VTSessionSetProperty(
            created, key: kVTCompressionPropertyKey_RealTime,
            value: kCFBooleanTrue)
        VTSessionSetProperty(
            created, key: kVTCompressionPropertyKey_AllowFrameReordering,
            value: kCFBooleanFalse)
        VTSessionSetProperty(
            created, key: kVTCompressionPropertyKey_ProfileLevel,
            value: kVTProfileLevel_H264_High_AutoLevel)
        // 关键帧间隔约 2 秒：丢包恢复与中途加入的平衡。
        VTSessionSetProperty(
            created, key: kVTCompressionPropertyKey_MaxKeyFrameInterval,
            value: NSNumber(value: fps * 2))
        VTSessionSetProperty(
            created, key: kVTCompressionPropertyKey_ExpectedFrameRate,
            value: NSNumber(value: fps))
        // 码率按像素量估：屏 1280×720@15 ≈ 1.7Mbps，
        // 通话 640×480@15 ≈ 0.55Mbps，钳在 0.4~6Mbps。
        let bitrate = min(
            6_000_000,
            max(400_000, Int(Double(width * height * fps) * 0.12)))
        VTSessionSetProperty(
            created, key: kVTCompressionPropertyKey_AverageBitRate,
            value: NSNumber(value: bitrate))
        VTCompressionSessionPrepareToEncodeFrames(created)
        return created
    }

    /// VT 输出回调转入：AVCC 样本 -> Annex-B，关键帧前置
    /// SPS/PPS（对端解码器靠它建格式描述）。
    fileprivate func handleEncodedSample(_ sampleBuffer: CMSampleBuffer) {
        guard let dataBuffer = CMSampleBufferGetDataBuffer(sampleBuffer)
        else { return }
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
        guard totalLength > 0 else { return }
        var avcc = Data(count: totalLength)
        let copyStatus = avcc.withUnsafeMutableBytes { dst in
            CMBlockBufferCopyDataBytes(
                dataBuffer, atOffset: 0, dataLength: totalLength,
                destination: dst.baseAddress!)
        }
        guard copyStatus == kCMBlockBufferNoErr else { return }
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
        guard !annexB.isEmpty else { return }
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
    guard status == noErr, let refcon, let sampleBuffer else { return }
    let encoder = Unmanaged<H264Encoder>.fromOpaque(refcon)
        .takeUnretainedValue()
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
    /// 连续解码失败计数（上层据此回退 JPEG）。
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
                blockLength: avcc.count,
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
