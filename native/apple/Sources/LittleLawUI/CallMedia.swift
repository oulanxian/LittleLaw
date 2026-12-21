import AVFoundation
import CoreMedia
import CoreVideo
import Foundation
import VideoToolbox
#if os(iOS)
import UIKit
#endif

/// 通话真实媒体引擎：麦克风 PCM16 16kHz 单声道分片上行、
/// 对端 PCM16 播放、前摄 JPEG 帧上行。信令/投递走内核
/// call.sendMediaFrame / callMediaFrame 事件（AppState 桥接），
/// 本类只管采集与播放，不碰引擎与 UI 状态。
///
/// 线程：tap/采集回调在音频与采集队列上，回调闭包由
/// AppState 切回主线程发帧；内部可变状态用锁保护。
final class CallMediaEngine: NSObject,
    AVCaptureVideoDataOutputSampleBufferDelegate, @unchecked Sendable {

    /// 上行音频分片（640 字节 = 20ms @16kHz PCM16 单声道）。
    var onAudioFrame: (@Sendable (Data) -> Void)?
    /// 上行视频帧（JPEG + 实际宽高）。
    var onVideoFrame: (@Sendable (Data, Int, Int) -> Void)?
    /// 上行视频像素缓冲（WebRTC H264 硬编用，与 JPEG
    /// 同源同节拍；本地预览仍走 JPEG 帧）。
    var onVideoBuffer: (@Sendable (CVPixelBuffer) -> Void)?
    /// 本地预览帧（与上行同帧 JPEG，界面小窗显示）。
    var onLocalPreview: (@Sendable (Data) -> Void)?
    /// 采集/播放失败原因（如实提示，不假装有媒体）。
    var onError: (@Sendable (String) -> Void)?

    private let lock = NSLock()
    private var mutedFlag = false
    private var runningFlag = false
    private var pendingPCM = Data()
    private var scheduledBuffers = 0
    private var lastVideoAt = Date.distantPast

    private let audioEngine = AVAudioEngine()
    private let playerNode = AVAudioPlayerNode()
    private var playerAttached = false
    private var tapInstalled = false
    private var converter: AVAudioConverter?
    private var converterInputFormat: AVAudioFormat?

    private let captureSession = AVCaptureSession()
    private let captureQueue = DispatchQueue(
        label: "cc.joywiki.littlelaw.callcapture")
    private var captureConfigured = false
    private var cameraWanted = false

    /// 16kHz 单声道 PCM16（小端交织），上下行同格式。
    private let pcmFormat = AVAudioFormat(
        commonFormat: .pcmFormatInt16, sampleRate: 16_000,
        channels: 1, interleaved: true)!

    private var isRunning: Bool {
        lock.lock(); defer { lock.unlock() }
        return runningFlag
    }

    // MARK: - 启停

    /// 启动音频（+可选视频）。返回 nil 表示已启动，
    /// 非 nil 为失败原因（权限/设备），调用方如实提示；
    /// 音频失败不拖垮通话信令，界面标注媒体未接通。
    func start(video: Bool, speaker: Bool) async -> String? {
        let micGranted = await Self.requestMicrophone()
        guard micGranted else {
            return "麦克风权限未开启，通话没有声音（系统设置里为 LittleLaw 打开麦克风）"
        }
        #if os(iOS)
        do {
            let session = AVAudioSession.sharedInstance()
            try session.setCategory(
                .playAndRecord, mode: .voiceChat,
                options: [.allowBluetooth, .allowBluetoothA2DP])
            try session.setActive(true)
            try session.overrideOutputAudioPort(
                speaker ? .speaker : .none)
        } catch {
            return "音频会话启动失败：\(error.localizedDescription)"
        }
        #endif
        do {
            try startAudioEngine()
        } catch {
            return "麦克风采集启动失败：\(error.localizedDescription)"
        }
        lock.lock()
        runningFlag = true
        cameraWanted = video
        lock.unlock()
        if video {
            let cameraGranted = await Self.requestCamera()
            if cameraGranted {
                setCameraOn(true)
            } else {
                onError?("摄像头权限未开启，视频通话只有声音（系统设置里为 LittleLaw 打开相机）")
            }
        }
        return nil
    }

    func stop() {
        lock.lock()
        runningFlag = false
        cameraWanted = false
        pendingPCM.removeAll()
        scheduledBuffers = 0
        lock.unlock()
        if tapInstalled {
            audioEngine.inputNode.removeTap(onBus: 0)
            tapInstalled = false
        }
        playerNode.stop()
        audioEngine.stop()
        converter = nil
        converterInputFormat = nil
        captureQueue.async { [captureSession] in
            if captureSession.isRunning {
                captureSession.stopRunning()
            }
        }
        #if os(iOS)
        try? AVAudioSession.sharedInstance().setActive(
            false, options: .notifyOthersOnDeactivation)
        #endif
    }

    func setMuted(_ muted: Bool) {
        lock.lock()
        mutedFlag = muted
        if muted { pendingPCM.removeAll() }
        lock.unlock()
    }

    func setSpeaker(_ speaker: Bool) {
        #if os(iOS)
        try? AVAudioSession.sharedInstance().overrideOutputAudioPort(
            speaker ? .speaker : .none)
        #endif
    }

    func setCameraOn(_ on: Bool) {
        lock.lock()
        cameraWanted = on
        let running = runningFlag
        lock.unlock()
        guard running else { return }
        if on {
            // 通话中途开摄像头（语音转视频）也要先过权限，
            // 否则采集会话只会出黑帧/无帧且无提示。
            switch AVCaptureDevice.authorizationStatus(for: .video) {
            case .authorized:
                break
            case .notDetermined:
                AVCaptureDevice.requestAccess(for: .video) {
                    [weak self] granted in
                    if granted {
                        self?.setCameraOn(true)
                    } else {
                        self?.onError?(
                            "摄像头权限未开启，视频只有声音（系统设置里为 LittleLaw 打开相机）")
                    }
                }
                return
            default:
                onError?(
                    "摄像头权限未开启，视频只有声音（系统设置里为 LittleLaw 打开相机）")
                return
            }
            captureQueue.async { [weak self] in
                guard let self else { return }
                if !self.captureConfigured {
                    self.configureCapture()
                }
                if self.captureConfigured,
                   !self.captureSession.isRunning {
                    self.captureSession.startRunning()
                }
            }
        } else {
            captureQueue.async { [captureSession] in
                if captureSession.isRunning {
                    captureSession.stopRunning()
                }
            }
        }
    }

    // MARK: - 音频上行（麦克风 -> PCM16 16k 分片）

    private func startAudioEngine() throws {
        if !playerAttached {
            audioEngine.attach(playerNode)
            audioEngine.connect(
                playerNode, to: audioEngine.mainMixerNode,
                format: pcmFormat)
            playerAttached = true
        }
        if !tapInstalled {
            let input = audioEngine.inputNode
            // tap 用设备原生格式（48k 浮点等），再用
            // AVAudioConverter 转 16k PCM16：直接给 tap
            // 指定异格式在部分设备上会抛异常。
            input.installTap(
                onBus: 0, bufferSize: 2048, format: nil
            ) { [weak self] buffer, _ in
                self?.handleMicBuffer(buffer)
            }
            tapInstalled = true
        }
        if !audioEngine.isRunning {
            try audioEngine.start()
        }
        if !playerNode.isPlaying {
            playerNode.play()
        }
    }

    private func handleMicBuffer(_ buffer: AVAudioPCMBuffer) {
        lock.lock()
        let muted = mutedFlag
        let running = runningFlag
        lock.unlock()
        guard running, !muted else { return }
        if converter == nil
            || converterInputFormat != buffer.format {
            converter = AVAudioConverter(
                from: buffer.format, to: pcmFormat)
            converterInputFormat = buffer.format
        }
        guard let converter else { return }
        let ratio = 16_000 / buffer.format.sampleRate
        let capacity = AVAudioFrameCount(
            Double(buffer.frameLength) * ratio) + 1024
        guard let output = AVAudioPCMBuffer(
            pcmFormat: pcmFormat, frameCapacity: capacity) else {
            return
        }
        var provided = false
        var convertError: NSError?
        let status = converter.convert(
            to: output, error: &convertError
        ) { _, outStatus in
            if provided {
                outStatus.pointee = .noDataNow
                return nil
            }
            provided = true
            outStatus.pointee = .haveData
            return buffer
        }
        guard status != .error, output.frameLength > 0,
              let channel = output.int16ChannelData?[0] else {
            return
        }
        let bytes = Data(
            bytes: channel, count: Int(output.frameLength) * 2)
        // 切 20ms 分片逐片上行；尾巴留到下一 tap 拼齐，
        // 不发半片（对端按整片播放）。
        var frames: [Data] = []
        lock.lock()
        pendingPCM.append(bytes)
        while pendingPCM.count >= 640 {
            frames.append(Data(pendingPCM.prefix(640)))
            pendingPCM.removeFirst(640)
        }
        lock.unlock()
        for frame in frames {
            onAudioFrame?(frame)
        }
    }

    // MARK: - 音频下行（对端 PCM16 -> 扬声器）

    /// 播放一帧对端 PCM16。引擎未启动（还没接通就收到）
    /// 或队列积压超过约 1 秒时丢弃，防延迟越积越大。
    func playRemoteAudio(_ data: Data) {
        guard isRunning, data.count >= 2 else { return }
        lock.lock()
        let queued = scheduledBuffers
        lock.unlock()
        guard queued < 50 else { return }
        let frameCount = AVAudioFrameCount(data.count / 2)
        guard let buffer = AVAudioPCMBuffer(
            pcmFormat: pcmFormat, frameCapacity: frameCount),
              let channel = buffer.int16ChannelData?[0] else {
            return
        }
        buffer.frameLength = frameCount
        data.withUnsafeBytes { raw in
            if let base = raw.baseAddress {
                memcpy(channel, base, Int(frameCount) * 2)
            }
        }
        lock.lock()
        scheduledBuffers += 1
        lock.unlock()
        if !playerNode.isPlaying {
            playerNode.play()
        }
        playerNode.scheduleBuffer(buffer) { [weak self] in
            guard let self else { return }
            self.lock.lock()
            self.scheduledBuffers = max(0, self.scheduledBuffers - 1)
            self.lock.unlock()
        }
    }

    // MARK: - 视频上行（前摄 -> JPEG 帧，约 10fps）

    private func configureCapture() {
        captureSession.beginConfiguration()
        defer { captureSession.commitConfiguration() }
        if captureSession.canSetSessionPreset(.vga640x480) {
            captureSession.sessionPreset = .vga640x480
        } else if captureSession.canSetSessionPreset(.medium) {
            captureSession.sessionPreset = .medium
        }
        #if os(iOS)
        let device = AVCaptureDevice.default(
            .builtInWideAngleCamera, for: .video, position: .front)
            ?? AVCaptureDevice.default(for: .video)
        #else
        let device = AVCaptureDevice.default(for: .video)
        #endif
        guard let device,
              let input = try? AVCaptureDeviceInput(device: device),
              captureSession.canAddInput(input) else {
            onError?("找不到可用摄像头，视频通话只有声音")
            return
        }
        captureSession.addInput(input)
        let output = AVCaptureVideoDataOutput()
        output.videoSettings = [
            kCVPixelBufferPixelFormatTypeKey as String:
                kCVPixelFormatType_32BGRA
        ]
        output.alwaysDiscardsLateVideoFrames = true
        output.setSampleBufferDelegate(self, queue: captureQueue)
        guard captureSession.canAddOutput(output) else {
            onError?("摄像头输出配置失败，视频通话只有声音")
            return
        }
        captureSession.addOutput(output)
        if let connection = output.connection(with: .video) {
            #if os(iOS)
            // 前摄竖屏：旋转 90 度，镜像与自拍预览一致。
            if connection.isVideoRotationAngleSupported(90) {
                connection.videoRotationAngle = 90
            }
            if device.position == .front,
               connection.isVideoMirroringSupported {
                connection.isVideoMirrored = true
            }
            #endif
        }
        captureConfigured = true
    }

    func captureOutput(
        _ output: AVCaptureOutput,
        didOutput sampleBuffer: CMSampleBuffer,
        from connection: AVCaptureConnection
    ) {
        lock.lock()
        let wanted = cameraWanted && runningFlag
        let now = Date()
        let due = now.timeIntervalSince(lastVideoAt) >= 0.1
        if wanted, due { lastVideoAt = now }
        lock.unlock()
        guard wanted, due,
              let pixelBuffer = CMSampleBufferGetImageBuffer(
                sampleBuffer) else {
            return
        }
        onVideoBuffer?(pixelBuffer)
        var cgImage: CGImage?
        VTCreateCGImageFromCVPixelBuffer(
            pixelBuffer, options: nil, imageOut: &cgImage)
        guard let cgImage,
              let encoded = JPEGEncoder.encode(
                cgImage, maxWidth: 640, quality: 0.55) else {
            return
        }
        onLocalPreview?(encoded.data)
        onVideoFrame?(encoded.data, encoded.width, encoded.height)
    }

    // MARK: - 权限

    private static func requestMicrophone() async -> Bool {
        #if os(iOS)
        return await AVAudioApplication.requestRecordPermission()
        #else
        return await withCheckedContinuation { continuation in
            AVCaptureDevice.requestAccess(for: .audio) {
                continuation.resume(returning: $0)
            }
        }
        #endif
    }

    private static func requestCamera() async -> Bool {
        await withCheckedContinuation { continuation in
            AVCaptureDevice.requestAccess(for: .video) {
                continuation.resume(returning: $0)
            }
        }
    }
}
