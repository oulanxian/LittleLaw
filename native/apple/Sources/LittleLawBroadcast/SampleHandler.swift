// ReplayKit Broadcast Upload Extension 占位（iOS 看屏指导的帧源）。
//
// 系统上限先说清：iOS 禁止任何 App 向其他 App 注入触控/按键，
// ReplayKit 只能共享屏幕画面。被控方看到的是「对方在看我屏幕 +
// 语音/标注指导」，操作必须机主本人完成。UI 与宣传文案不得承诺
// iOS 真控制。主控方（看对方屏幕）不受此限。
//
// 骨架状态：只接住 ReplayKit 回调并计数丢帧，未编码、未推流。
// 真实链路（方案 §5.2）：扩展进程把帧经 App Group 共享容器或
// 本地 socket 交给主 App，主 App 硬编后直推 WebRTC 视频轨，
// 信令/授权走 Rust 内核 remote 模块。扩展内存上限紧（约 50MB 量级），
// 分辨率/帧率/编码策略必须真机实测，不能凭桌面经验拍。
//
// 集成方式：SPM target 产不出 .appex。真机时在 Xcode 建
// Broadcast Upload Extension target，把本文件加入该 target，
// Info.plist 用 Support/BroadcastExtension-Info.plist 为模板，
// 主 App 与扩展配同一 App Group。见 README 真机步骤。
#if os(iOS)
import CoreMedia
import ReplayKit

/// 广播扩展入口。类名须与扩展 Info.plist 的
/// NSExtensionPrincipalClass 一致（模板里写 $(PRODUCT_MODULE_NAME).SampleHandler，
/// 若把本文件直接加入扩展 target 则模块名随 target 变，记得同步改）。
final class SampleHandler: RPBroadcastSampleHandler {
    private var videoFrameCount = 0
    private var droppedFrameCount = 0

    override func broadcastStarted(withSetupInfo setupInfo: [String: NSObject]?) {
        // TODO: 与主 App 建 App Group 通道，通知内核 remote 会话已开始共享。
        // setupInfo 可带主 App 传的会话标识（RPSystemBroadcastPickerView
        // 或 RPBroadcastController.startBroadcast 的 setupInfo）。
        videoFrameCount = 0
        droppedFrameCount = 0
    }

    override func broadcastPaused() {
        // 系统暂停（如来电打断）：停推流但保留会话，恢复时继续。
    }

    override func broadcastResumed() {
        // TODO: 恢复推流并通知主控方画面恢复。
    }

    override func broadcastFinished() {
        // TODO: 通知主 App 与内核 remote 会话结束，释放编码器与通道。
    }

    override func processSampleBuffer(
        _ sampleBuffer: CMSampleBuffer,
        with sampleBufferType: RPSampleBufferType
    ) {
        switch sampleBufferType {
        case .video:
            videoFrameCount += 1
            // TODO: 取 CVPixelBuffer 交主 App/编码器。
            // 骨架阶段直接丢帧计数，不做任何拷贝，避免误以为已推流。
            droppedFrameCount += 1
        case .audioApp, .audioMic:
            // TODO: 应用音频/麦克风音频分别上行；看屏指导至少要麦克风语音。
            break
        @unknown default:
            break
        }
    }
}
#endif
