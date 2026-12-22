import CoreGraphics
import CoreMedia
import CoreVideo
import Foundation
#if os(iOS)
import ReplayKit
import UIKit
#elseif os(macOS)
import ScreenCaptureKit

/// 将每个输出绑定到本次采集。上一次会话迟到的帧和错误不会进入下一次会话。
private final class DisplayOutput: NSObject, SCStreamOutput, SCStreamDelegate {
    var video: ((CVPixelBuffer) -> Void)?
    var failure: ((Error) -> Void)?

    func stream(_ stream: SCStream, didOutputSampleBuffer sampleBuffer: CMSampleBuffer,
                of type: SCStreamOutputType) {
        guard type == .screen, sampleBuffer.isValid,
              let frames = CMSampleBufferGetSampleAttachmentsArray(
                sampleBuffer, createIfNecessary: false) as? [[SCStreamFrameInfo: Any]],
              let status = frames.first?[.status] as? Int,
              status == SCFrameStatus.complete.rawValue,
              let buffer = sampleBuffer.imageBuffer else { return }
        video?(buffer)
    }

    func stream(_ stream: SCStream, didStopWithError error: Error) {
        failure?(error)
    }
}
#endif

/// 被控采集阶段。界面按阶段决定标题与是否给重试按钮，
/// 不再把「已请求启动」误报成「正在共享」。
enum ScreenCapturePhase: Equatable, Sendable {
    case idle
    /// 已请求启动，等系统授权弹窗结果或首帧。
    case awaitingAuthorization
    /// 已有真实帧采集上行。
    case capturing
    /// 用户拒绝 / 系统禁用等需人工处理后重试。
    case blocked
    /// App 在后台被系统暂停，回前台自动重试。
    case backgroundPaused
    /// ReplayKit 本机不可用。
    case unavailable
    /// 启动失败 / 中断 / 已授权无帧 / 帧转换失败。
    case failed
}

/// 一次采集诊断：给用户看的原因 + 下一步 + 原始错误。
/// rawError 保留 domain/code，方便真机反馈时定位，
/// 不只剩一句本地化描述。
struct ScreenCaptureStatus: Equatable, Sendable {
    var phase: ScreenCapturePhase
    var message: String
    var guidance: String?
    var canRetry: Bool
    var rawError: String?

    init(
        phase: ScreenCapturePhase,
        message: String,
        guidance: String? = nil,
        canRetry: Bool = false,
        rawError: String? = nil
    ) {
        self.phase = phase
        self.message = message
        self.guidance = guidance
        self.canRetry = canRetry
        self.rawError = rawError
    }

    static let idle = ScreenCaptureStatus(phase: .idle, message: "")
}

/// 被控画面采集：截屏 -> 原始像素缓冲回调上行
/// （AppState 交 WebRTC H264 硬编，远控只走 WebRTC，
/// 没有 JPEG 编码/上行通道）。
/// - macOS：ScreenCaptureKit 采集主屏。需屏幕录制
///   权限（CGPreflightScreenCaptureAccess），未授权时
///   请求并如实报错，不发黑帧冒充。
/// - iOS：RPScreenRecorder.startCapture 应用内采集。
///   每次启动系统都会弹窗要用户点「允许」录制，
///   设置里没有常开开关；用户拒绝后只能由用户点
///   重试重新触发弹窗，绝不自动连环重弹。切后台/
///   锁屏系统会停帧，回前台自动重试。
/// 采集在采集队列上，不占主线程。
///
/// 状态机要点（修「用户拒绝了应用程序录制」后主控
/// 永远等帧）：desiredRunning（会话意图）与 running
/// （真在采集）分开；启动失败必须清 running/starting，
/// 否则上层轮询以为还在跑、永不重试。start() 对同一
/// 意图幂等（轮询反复调用不重弹授权），retry() 才是
/// 用户明确点按后的重新尝试。
final class ScreenCaptureEngine: @unchecked Sendable {
    /// 一帧原始像素缓冲（WebRTC H264 硬编上行用，
    /// 唯一画面上行路径）。
    var onVideoBuffer: (@Sendable (CVPixelBuffer) -> Void)?
    /// 采集状态/诊断变化（已去重，相同状态不重复回调）。
    var onStatus: (@Sendable (ScreenCaptureStatus) -> Void)?

    private let lock = NSLock()
    private var desiredRunning = false
    private var running = false
    private var starting = false
    /// 每次 start/retry/stop/进后台递增，迟到回调按代次丢弃，
    /// 避免旧尝试的失败覆盖新尝试（或把后台误报成拒绝）。
    private var generation = 0
    private var framesThisAttempt: Int64 = 0
    private var targetWidth = 1280
    private var targetFps = 15
    private var lastFrameAt = Date.distantPast
    private var lastEncodeErrorAt = Date.distantPast
    private var lastStatus: ScreenCaptureStatus?
    private var autoRetryCount = 0
    private var watchdogWorkItem: DispatchWorkItem?
    private var retryWorkItem: DispatchWorkItem?

    #if os(macOS)
    private let captureQueue = DispatchQueue(
        label: "cc.joywiki.littlelaw.screencapture",
        qos: .userInitiated)
    private var displayStream: SCStream?
    private var displayOutput: DisplayOutput?
    #endif

    #if os(iOS)
    private var observers: [NSObjectProtocol] = []
    #endif

    init() {
        #if os(iOS)
        let center = NotificationCenter.default
        observers.append(center.addObserver(
            forName: UIApplication.didBecomeActiveNotification,
            object: nil, queue: .main
        ) { [weak self] _ in
            self?.handleDidBecomeActive()
        })
        observers.append(center.addObserver(
            forName: UIApplication.didEnterBackgroundNotification,
            object: nil, queue: .main
        ) { [weak self] _ in
            self?.handleDidEnterBackground()
        })
        #endif
    }

    deinit {
        #if os(macOS)
        displayStream?.stopCapture { _ in }
        #elseif os(iOS)
        for observer in observers {
            NotificationCenter.default.removeObserver(observer)
        }
        #endif
        watchdogWorkItem?.cancel()
        retryWorkItem?.cancel()
    }

    /// 会话意图：被控 active 期间为 true（哪怕被拒绝/暂停）。
    var isDesiredRunning: Bool {
        lock.lock(); defer { lock.unlock() }
        return desiredRunning
    }

    /// 真在采集（已授权且未被系统停掉）。
    var isRunning: Bool {
        lock.lock(); defer { lock.unlock() }
        return running
    }

    /// 画质/帧率目标（主控工具栏选择经内核同步后，
    /// 本机采集按同档位缩放限帧；上限防带宽爆炸）。
    func setTarget(width: Int, fps: Int) {
        lock.lock()
        let newWidth = min(1920, max(320, width))
        let newFps = min(30, max(5, fps))
        // 状态轮询每秒都会同步一次：无变化不重启定时器，
        // 否则截屏节拍被反复重置、帧率永远上不去。
        let targetChanged = newFps != targetFps || newWidth != targetWidth
        targetWidth = newWidth
        targetFps = newFps
        let wasDesired = desiredRunning
        lock.unlock()
        #if os(macOS)
        if wasDesired, targetChanged, CGPreflightScreenCaptureAccess() {
            retry()
        }
        #endif
    }

    /// 表达「要共享」意图。已表达过则什么都不做：
    /// 上层每秒轮询调用也不能把授权弹窗连环弹出来，
    /// 被拒绝后必须等用户点重试（retry）。
    func start() {
        lock.lock()
        if desiredRunning {
            lock.unlock()
            return
        }
        desiredRunning = true
        autoRetryCount = 0
        generation += 1
        let gen = generation
        lock.unlock()
        beginAttempt(generation: gen)
    }

    /// 用户点「重新授权并开始共享」：清掉失败态，
    /// 先停掉可能残留的录制再重新触发系统授权。
    func retry() {
        lock.lock()
        desiredRunning = true
        autoRetryCount = 0
        running = false
        starting = false
        generation += 1
        let gen = generation
        lock.unlock()
        cancelScheduledWork()
        #if os(iOS)
        let recorder = RPScreenRecorder.shared()
        if recorder.isRecording {
            recorder.stopCapture { [weak self] _ in
                self?.beginAttempt(generation: gen)
            }
            return
        }
        #endif
        beginAttempt(generation: gen)
    }

    func stop() {
        lock.lock()
        desiredRunning = false
        running = false
        starting = false
        generation += 1
        lock.unlock()
        cancelScheduledWork()
        #if os(macOS)
        stopDisplayStream()
        #elseif os(iOS)
        let recorder = RPScreenRecorder.shared()
        if recorder.isRecording {
            recorder.stopCapture { _ in }
        }
        #endif
        emitStatus(.idle)
    }

    // MARK: - 启动尝试

    private func beginAttempt(generation gen: Int) {
        cancelScheduledWork()
        #if os(macOS)
        lock.lock()
        let desired = desiredRunning && gen == generation
        if desired { framesThisAttempt = 0 }
        lock.unlock()
        guard desired else { return }
        stopDisplayStream()
        guard CGPreflightScreenCaptureAccess() else {
            emitStatus(ScreenCaptureStatus(
                phase: .blocked, message: "请先允许屏幕录制",
                guidance: "打开系统设置允许 LittleLaw 录制屏幕；已开启仍提示时，重启 LittleLaw 后重试（macOS 录屏授权需重启应用才生效）。",
                canRetry: true))
            return
        }
        emitStatus(ScreenCaptureStatus(
            phase: .awaitingAuthorization, message: "正在连接主显示器…"))
        startDisplayStream(gen)
        #elseif os(iOS)
        lock.lock()
        let desired = desiredRunning && gen == generation
        lock.unlock()
        guard desired else { return }
        emitStatus(ScreenCaptureStatus(
            phase: .awaitingAuthorization,
            message: "等待系统录制授权…",
            guidance: "接下来系统会弹窗询问是否录制屏幕，请点「允许」。这是每次共享都要确认的系统授权，设置里没有常开开关"))
        // 延迟一小步再触发授权：接受邀请时邀请 sheet
        // 正在收起、远控 sheet 正在呈现，此刻立刻
        // startCapture 系统弹窗可能呈现失败并直接以
        // 「用户拒绝」回调。等界面稳定再弹。
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.7) {
            [weak self] in
            self?.startCaptureOnMain(generation: gen)
        }
        #endif
    }

    #if os(iOS)
    private func startCaptureOnMain(generation gen: Int) {
        lock.lock()
        let desired = desiredRunning && gen == generation
        lock.unlock()
        guard desired else { return }
        guard UIApplication.shared.applicationState == .active else {
            // 后台调 startCapture 只会换来「用户拒绝」式
            // 失败且无从授权：明确标后台暂停，回前台自恢复。
            emitStatus(ScreenCaptureStatus(
                phase: .backgroundPaused,
                message: "App 在后台，屏幕采集已暂停，对方暂时看不到画面",
                guidance: "回到 LittleLaw 前台后会自动重新请求授权并恢复共享"))
            return
        }
        let recorder = RPScreenRecorder.shared()
        guard recorder.isAvailable else {
            lock.lock()
            running = false
            starting = false
            lock.unlock()
            emitStatus(ScreenCaptureStatus(
                phase: .unavailable,
                message: "本机屏幕采集不可用（ReplayKit 不可用），对方看不到画面",
                guidance: "常见于模拟器、屏幕录制被系统限制，或已有其他录制在进行。结束其他录制后点「重新授权并开始共享」",
                canRetry: true))
            return
        }
        if recorder.isRecording {
            // 上一次尝试/后台暂停残留的录制没停干净时
            // 直接 startCapture 必失败：先停再起。
            recorder.stopCapture { [weak self] _ in
                DispatchQueue.main.async {
                    self?.startCaptureOnMain(generation: gen)
                }
            }
            return
        }
        lock.lock()
        starting = true
        framesThisAttempt = 0
        lock.unlock()
        // 只采画面：麦克风/摄像头开着会额外要权限，
        // 拒绝任一都可能让整次录制以「用户拒绝」失败。
        recorder.isMicrophoneEnabled = false
        recorder.isCameraEnabled = false
        recorder.startCapture(handler: { [weak self] sampleBuffer, type, error in
            guard let self else { return }
            if let error {
                self.handleCaptureError(
                    error, generation: gen, duringCapture: true)
                return
            }
            guard type == .video,
                  let pixelBuffer = CMSampleBufferGetImageBuffer(
                    sampleBuffer) else {
                return
            }
            self.handlePixelBuffer(pixelBuffer)
        }, completionHandler: { [weak self] error in
            guard let self else { return }
            if let error {
                self.handleCaptureError(
                    error, generation: gen, duringCapture: false)
                return
            }
            self.lock.lock()
            let current = self.desiredRunning && gen == self.generation
            let alreadyFraming = self.framesThisAttempt > 0
            if current {
                self.starting = false
                self.running = true
                self.autoRetryCount = 0
            }
            self.lock.unlock()
            guard current else { return }
            if alreadyFraming {
                self.emitCapturingStatus()
            } else {
                self.emitStatus(ScreenCaptureStatus(
                    phase: .awaitingAuthorization,
                    message: "已授权，等待首帧…"))
                self.scheduleNoFrameWatchdog(generation: gen)
            }
        })
    }

    /// 启动/采集中失败的统一诊断：按 RPRecordingErrorCode
    /// 区分拒绝、禁用、中断、存储、启动失败，并结合
    /// 当时 App 是否在前台判断是不是后台造成的假拒绝。
    /// 拒绝/禁用/不可用永不自动重试（不连环弹授权），
    /// 中断与偶发启动失败最多自动重试一次。
    private func handleCaptureError(
        _ error: Error, generation gen: Int, duringCapture: Bool
    ) {
        DispatchQueue.main.async { [weak self] in
            guard let self else { return }
            let nsError = error as NSError
            // 画面尺寸变化不是失败，采集继续。
            if nsError.domain == RPRecordingErrorDomain,
               nsError.code == RPRecordingErrorCode.contentResize.rawValue {
                return
            }
            self.lock.lock()
            let current = self.desiredRunning && gen == self.generation
            if current {
                self.starting = false
                self.running = false
            }
            let retries = self.autoRetryCount
            self.lock.unlock()
            guard current else { return }
            self.cancelScheduledWork()
            let recorder = RPScreenRecorder.shared()
            if recorder.isRecording {
                recorder.stopCapture { _ in }
            }
            let raw = "\(nsError.domain) \(nsError.code)：\(nsError.localizedDescription)"
            let isActive =
                UIApplication.shared.applicationState == .active
            let code = nsError.domain == RPRecordingErrorDomain
                ? RPRecordingErrorCode(rawValue: nsError.code) : nil

            if !isActive,
               code == .userDeclined || code == .interrupted
                || code == .failedToStart || code == nil {
                self.emitStatus(ScreenCaptureStatus(
                    phase: .backgroundPaused,
                    message: "App 切到后台，屏幕采集已暂停，对方暂时看不到画面",
                    guidance: "回到 LittleLaw 前台后会自动重新请求授权并恢复共享",
                    rawError: raw))
                return
            }
            switch code {
            case .userDeclined:
                self.emitStatus(ScreenCaptureStatus(
                    phase: .blocked,
                    message: "你拒绝了系统录制授权，对方看不到画面",
                    guidance: "点下方「重新授权并开始共享」，系统弹窗出现时点「允许」。iOS 没有可常开的录制开关，拒绝后只能重新触发弹窗",
                    canRetry: true,
                    rawError: raw))
            case .disabled:
                self.emitStatus(ScreenCaptureStatus(
                    phase: .blocked,
                    message: "系统已禁用屏幕录制，对方看不到画面",
                    guidance: "检查 设置 > 屏幕使用时间 > 内容和隐私访问限制 是否禁止录屏；解除后点「重新授权并开始共享」",
                    canRetry: true,
                    rawError: raw))
            case .insufficientStorage:
                self.emitStatus(ScreenCaptureStatus(
                    phase: .blocked,
                    message: "本机存储空间不足，屏幕采集启动失败",
                    guidance: "清理出可用空间后点「重新授权并开始共享」",
                    canRetry: true,
                    rawError: raw))
            case .interrupted, .failedToStart, .failed:
                let interrupted = code == .interrupted
                if retries < 1 {
                    self.lock.lock()
                    self.autoRetryCount += 1
                    self.lock.unlock()
                    self.emitStatus(ScreenCaptureStatus(
                        phase: .failed,
                        message: interrupted
                            ? "屏幕采集被系统中断，正在自动重试…"
                            : "屏幕采集启动失败，正在自动重试一次…",
                        rawError: raw))
                    self.scheduleAutoRetry(generation: gen, delay: 2)
                } else {
                    self.emitStatus(ScreenCaptureStatus(
                        phase: .failed,
                        message: duringCapture
                            ? "屏幕采集已中断，对方画面停在最后一帧"
                            : "屏幕采集启动失败，对方看不到画面",
                        guidance: "确认 LittleLaw 在前台、没有其他录屏在进行，再点「重新授权并开始共享」",
                        canRetry: true,
                        rawError: raw))
                }
            default:
                self.emitStatus(ScreenCaptureStatus(
                    phase: .failed,
                    message: duringCapture
                        ? "屏幕采集出错，对方画面停在最后一帧"
                        : "屏幕采集启动失败，对方看不到画面",
                    guidance: "点「重新授权并开始共享」再试；仍失败请把下方原始错误发给对方排查",
                    canRetry: true,
                    rawError: raw))
            }
        }
    }

    private func handleDidBecomeActive() {
        lock.lock()
        let shouldResume = desiredRunning
            && lastStatus?.phase == .backgroundPaused
        if shouldResume {
            autoRetryCount = 0
            generation += 1
        }
        let gen = generation
        lock.unlock()
        guard shouldResume else { return }
        beginAttempt(generation: gen)
    }

    private func handleDidEnterBackground() {
        lock.lock()
        let wasActive = desiredRunning
            && (running || starting
                || lastStatus?.phase == .awaitingAuthorization
                || lastStatus?.phase == .capturing)
        if wasActive {
            // 作废在途尝试：后台期间到达的失败回调
            // 不许把状态改写成「用户拒绝」。
            generation += 1
            running = false
            starting = false
        }
        lock.unlock()
        guard wasActive else { return }
        cancelScheduledWork()
        emitStatus(ScreenCaptureStatus(
            phase: .backgroundPaused,
            message: "App 切到后台，屏幕采集已暂停，对方暂时看不到画面",
            guidance: "回到 LittleLaw 前台后会自动重新请求授权并恢复共享"))
    }

    /// 已授权却迟迟无帧（被系统暂停/其他录制占用等）：
    /// 不停采集（帧可能随后到并自动恢复 capturing），
    /// 但必须让被控看得见并能手动重来。
    private func scheduleNoFrameWatchdog(generation gen: Int) {
        let item = DispatchWorkItem { [weak self] in
            guard let self else { return }
            self.lock.lock()
            let stalled = self.desiredRunning
                && gen == self.generation
                && self.running
                && self.framesThisAttempt == 0
            self.lock.unlock()
            guard stalled else { return }
            self.emitStatus(ScreenCaptureStatus(
                phase: .failed,
                message: "已授权但 4 秒内没有收到画面帧，对方仍在等待画面",
                guidance: "确认 LittleLaw 在前台、没有其他录屏在进行，再点「重新授权并开始共享」",
                canRetry: true))
        }
        lock.lock()
        watchdogWorkItem?.cancel()
        watchdogWorkItem = item
        lock.unlock()
        DispatchQueue.main.asyncAfter(
            deadline: .now() + 4, execute: item)
    }

    private func scheduleAutoRetry(generation gen: Int, delay: TimeInterval) {
        let item = DispatchWorkItem { [weak self] in
            guard let self else { return }
            self.lock.lock()
            let current = self.desiredRunning && gen == self.generation
            self.lock.unlock()
            guard current else { return }
            self.beginAttempt(generation: gen)
        }
        lock.lock()
        retryWorkItem?.cancel()
        retryWorkItem = item
        lock.unlock()
        DispatchQueue.main.asyncAfter(
            deadline: .now() + delay, execute: item)
    }
    #endif

    private func cancelScheduledWork() {
        lock.lock()
        let watchdog = watchdogWorkItem
        let retry = retryWorkItem
        watchdogWorkItem = nil
        retryWorkItem = nil
        lock.unlock()
        watchdog?.cancel()
        retry?.cancel()
    }

    // MARK: - macOS 主显示器

    #if os(macOS)
    private func stopDisplayStream() {
        lock.lock()
        let old = displayStream
        displayStream = nil
        displayOutput = nil
        lock.unlock()
        old?.stopCapture { _ in }
    }

    private func startDisplayStream(_ gen: Int) {
        Task { [weak self] in
            do {
                let content = try await SCShareableContent.excludingDesktopWindows(
                    false, onScreenWindowsOnly: true)
                guard let display = content.displays.first(where: {
                    $0.displayID == CGMainDisplayID()
                }) else {
                    self?.displayFailed(gen, "找不到主显示器")
                    return
                }
                try self?.attachDisplay(display, generation: gen)
            } catch {
                self?.displayFailed(gen, error.localizedDescription)
            }
        }
    }

    private func attachDisplay(_ display: SCDisplay, generation gen: Int) throws {
        lock.lock()
        let width = min(targetWidth, display.width) & ~1
        let fps = targetFps
        let live = desiredRunning && gen == generation
        lock.unlock()
        guard live, width > 0 else { return }
        let config = SCStreamConfiguration()
        config.width = width
        config.height = max(2, width * display.height / display.width) & ~1
        config.minimumFrameInterval = CMTime(value: 1, timescale: CMTimeScale(fps))
        config.pixelFormat = kCVPixelFormatType_32BGRA
        config.showsCursor = true
        config.queueDepth = 3
        let output = DisplayOutput()
        output.video = { [weak self] buffer in
            guard let self else { return }
            self.lock.lock()
            let valid = self.desiredRunning && gen == self.generation && self.displayStream != nil
            if valid { self.running = true }
            self.lock.unlock()
            guard valid else { return }
            self.onVideoBuffer?(buffer)
            self.noteFrameCaptured()
        }
        output.failure = { [weak self] error in
            self?.displayFailed(gen, error.localizedDescription)
        }
        let filter = SCContentFilter(display: display, excludingWindows: [])
        let stream = SCStream(filter: filter, configuration: config, delegate: output)
        try stream.addStreamOutput(output, type: .screen, sampleHandlerQueue: captureQueue)
        lock.lock()
        guard desiredRunning, generation == gen else { lock.unlock(); return }
        displayStream = stream
        displayOutput = output
        lock.unlock()
        stream.startCapture { [weak self, weak stream] error in
            guard let self else { stream?.stopCapture { _ in }; return }
            self.lock.lock()
            let current = self.desiredRunning && self.generation == gen
            self.lock.unlock()
            if !current { stream?.stopCapture { _ in }; return }
            if let error { self.displayFailed(gen, error.localizedDescription) }
        }
    }

    private func displayFailed(_ gen: Int, _ message: String) {
        lock.lock()
        guard desiredRunning, generation == gen else { lock.unlock(); return }
        running = false
        displayStream = nil
        displayOutput = nil
        lock.unlock()
        emitStatus(ScreenCaptureStatus(
            phase: .failed, message: "主屏共享已暂停",
            guidance: "检查屏幕录制权限和显示器连接后重试。",
            canRetry: true, rawError: message))
    }
    #endif

    // MARK: - 共用编码上行

    private func handlePixelBuffer(_ pixelBuffer: CVPixelBuffer) {
        lock.lock()
        let active = desiredRunning
        let fps = targetFps
        let now = Date()
        let due = now.timeIntervalSince(lastFrameAt)
            >= 1.0 / Double(max(1, fps))
        if active, due { lastFrameAt = now }
        lock.unlock()
        guard active, due else { return }
        onVideoBuffer?(pixelBuffer)
        noteFrameCaptured()
    }

    /// 记一帧真采集（首帧或失败后恢复的第一帧才宣布
    /// 正在共享，此前界面只能说等待授权/等待首帧）。
    private func noteFrameCaptured() {
        lock.lock()
        framesThisAttempt += 1
        let wasCapturing = lastStatus?.phase == .capturing
        lock.unlock()
        if !wasCapturing {
            emitCapturingStatus()
        }
    }

    private func emitCapturingStatus() {
        #if os(iOS)
        emitStatus(ScreenCaptureStatus(
            phase: .capturing,
            message: "正在共享本机画面（仅 App 内；切到后台/锁屏会停帧，回前台自动恢复）"))
        #else
        emitStatus(ScreenCaptureStatus(
            phase: .capturing,
            message: "正在共享本机屏幕"))
        #endif
    }

    /// 帧转换失败此前静默丢帧、主控只看到等帧。节流
    /// 报出（10 秒一次）；下一帧成功会自动恢复
    /// capturing 状态，不用手动重试也能自愈。
    private func reportEncodeFailure(_ text: String) {
        lock.lock()
        let now = Date()
        let due = now.timeIntervalSince(lastEncodeErrorAt) > 10
        if due { lastEncodeErrorAt = now }
        lock.unlock()
        guard due else { return }
        emitStatus(ScreenCaptureStatus(
            phase: .failed,
            message: text,
            guidance: "采集仍在运行，帧转换恢复后画面自动继续；持续失败可点下方按钮重试采集",
            canRetry: true))
    }

    private func emitStatus(_ status: ScreenCaptureStatus) {
        lock.lock()
        if lastStatus == status {
            lock.unlock()
            return
        }
        lastStatus = status
        lock.unlock()
        onStatus?(status)
    }
}
