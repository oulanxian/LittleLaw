import CoreGraphics
import CoreMedia
import CoreVideo
import Foundation
import VideoToolbox
#if os(iOS)
import ReplayKit
#endif

/// 被控画面采集：截屏 -> 缩放 -> JPEG -> 回调上行
/// （AppState 经 remote.sendMediaFrame 注入内核，
/// 内核投递主控、主控 frameLatest 拉 jpeg 显示）。
/// - macOS：定时 CGDisplayCreateImage 主屏。需屏幕录制
///   权限（CGPreflightScreenCaptureAccess），未授权时
///   请求并如实报错，不发黑帧冒充。
/// - iOS：RPScreenRecorder.startCapture 应用内采集。
///   系统限制：切到后台/锁屏即停帧（全屏广播扩展是
///   另一条路），界面如实标注。
/// 编码在采集队列上，不占主线程；sequence 本类单调递增。
final class ScreenCaptureEngine: @unchecked Sendable {
    /// 一帧 JPEG（数据, 宽, 高, sequence）。
    var onFrame: (@Sendable (Data, Int, Int, Int64) -> Void)?
    /// 采集失败原因（权限/不可用），节流后回调。
    var onError: (@Sendable (String) -> Void)?

    private let lock = NSLock()
    private var running = false
    private var sequence: Int64 = 0
    private var targetWidth = 1280
    private var targetFps = 15
    private var lastFrameAt = Date.distantPast
    private var lastErrorAt = Date.distantPast

    #if os(macOS)
    private let captureQueue = DispatchQueue(
        label: "cc.joywiki.littlelaw.screencapture",
        qos: .userInitiated)
    private var timer: DispatchSourceTimer?
    #endif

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
        let fpsChanged = newFps != targetFps
        targetWidth = newWidth
        targetFps = newFps
        let wasRunning = running
        lock.unlock()
        #if os(macOS)
        if wasRunning, fpsChanged {
            restartTimer()
        }
        #endif
    }

    func start() {
        lock.lock()
        if running {
            lock.unlock()
            return
        }
        running = true
        lock.unlock()
        #if os(macOS)
        if !CGPreflightScreenCaptureAccess() {
            // 触发系统授权弹窗；未授权前截屏只会拿到
            // 桌面壁纸/空帧，必须如实标注而不是发假画面。
            _ = CGRequestScreenCaptureAccess()
            reportError(
                "本机未授予屏幕录制权限，对方看不到画面（系统设置 > 隐私与安全性 > 屏幕录制，勾选 LittleLaw 后重连）")
        }
        restartTimer()
        #elseif os(iOS)
        let recorder = RPScreenRecorder.shared()
        guard recorder.isAvailable else {
            reportError("本机屏幕采集不可用（ReplayKit 不可用），对方看不到画面")
            lock.lock()
            running = false
            lock.unlock()
            return
        }
        recorder.startCapture(handler: { [weak self] sampleBuffer, type, error in
            guard let self else { return }
            if let error {
                self.reportError(
                    "屏幕采集出错：\(error.localizedDescription)")
                return
            }
            guard type == .video,
                  let pixelBuffer = CMSampleBufferGetImageBuffer(
                    sampleBuffer) else {
                return
            }
            self.handlePixelBuffer(pixelBuffer)
        }, completionHandler: { [weak self] error in
            if let error {
                self?.reportError(
                    "屏幕采集启动失败：\(error.localizedDescription)（切到后台会停帧，回前台自动恢复）")
            }
        })
        #endif
    }

    func stop() {
        lock.lock()
        running = false
        lock.unlock()
        #if os(macOS)
        timer?.cancel()
        timer = nil
        #elseif os(iOS)
        let recorder = RPScreenRecorder.shared()
        if recorder.isRecording {
            recorder.stopCapture { _ in }
        }
        #endif
    }

    // MARK: - macOS 定时截屏

    #if os(macOS)
    private func restartTimer() {
        timer?.cancel()
        lock.lock()
        let fps = targetFps
        let active = running
        lock.unlock()
        guard active else { return }
        let timer = DispatchSource.makeTimerSource(queue: captureQueue)
        timer.schedule(
            deadline: .now(),
            repeating: .milliseconds(max(33, 1000 / fps)),
            leeway: .milliseconds(10))
        timer.setEventHandler { [weak self] in
            self?.captureMainDisplay()
        }
        self.timer = timer
        timer.resume()
    }

    private func captureMainDisplay() {
        guard isRunning else { return }
        guard CGPreflightScreenCaptureAccess() else {
            // 权限未给：不截（只会是壁纸），节流报错等授权。
            reportError(
                "本机未授予屏幕录制权限，对方看不到画面（系统设置 > 隐私与安全性 > 屏幕录制）")
            return
        }
        guard let image = CGDisplayCreateImage(CGMainDisplayID()) else {
            reportError("截屏失败（CGDisplayCreateImage 返回空），对方画面暂停")
            return
        }
        emit(image)
    }
    #endif

    // MARK: - 共用编码上行

    private func handlePixelBuffer(_ pixelBuffer: CVPixelBuffer) {
        lock.lock()
        let active = running
        let fps = targetFps
        let now = Date()
        let due = now.timeIntervalSince(lastFrameAt)
            >= 1.0 / Double(max(1, fps))
        if active, due { lastFrameAt = now }
        lock.unlock()
        guard active, due else { return }
        var cgImage: CGImage?
        VTCreateCGImageFromCVPixelBuffer(
            pixelBuffer, options: nil, imageOut: &cgImage)
        guard let cgImage else { return }
        emit(cgImage)
    }

    private func emit(_ image: CGImage) {
        lock.lock()
        let width = targetWidth
        lock.unlock()
        // 画质档位越高 JPEG 质量略升；1080p 上限，
        // 帧体积与清晰度平衡（中继带宽优先不断帧）。
        let quality = width >= 1600 ? 0.62 : (width >= 1000 ? 0.58 : 0.5)
        guard let encoded = JPEGEncoder.encode(
            image, maxWidth: width, quality: quality) else {
            return
        }
        lock.lock()
        sequence += 1
        let seq = sequence
        lock.unlock()
        onFrame?(encoded.data, encoded.width, encoded.height, seq)
    }

    private func reportError(_ text: String) {
        lock.lock()
        let now = Date()
        let due = now.timeIntervalSince(lastErrorAt) > 10
        if due { lastErrorAt = now }
        lock.unlock()
        if due {
            onError?(text)
        }
    }
}
