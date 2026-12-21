import Foundation

/// 远程协助的平台能力上限（方案 §5.1）。
///
/// iOS 系统禁止任何 App 向其他 App 注入触控/按键事件，
/// 这是系统上限、不是实现没做完：iOS 被控只能「看屏指导」——
/// ReplayKit 共享屏幕，主控方看画面 + 语音/标注指引，
/// 操作仍由机主本人完成。UI 文案必须如实写清，不能承诺真控制。
/// macOS 被控可真控制：键鼠注入走 CGEvent（需辅助功能
/// 权限，见 AppState 的注入层）；截屏帧源（ScreenCaptureKit）
/// 与内核帧管线未接，画面区如实标注等待帧。
public enum AssistCapability: Equatable, Sendable {
    /// 看屏指导：共享画面 + 标注/语音，无注入（iOS 上限）。
    case viewOnlyGuidance
    /// 真控制：截屏 + 键鼠注入（macOS，待实现）。
    case fullControl
    /// 本机暂不支持被控。
    case unsupported

    /// 本机被控能力。
    public static var local: AssistCapability {
        #if os(iOS)
        return .viewOnlyGuidance
        #elseif os(macOS)
        return .fullControl
        #else
        return .unsupported
        #endif
    }

    public var userDescription: String {
        switch self {
        case .viewOnlyGuidance:
            return "本机只能共享屏幕供对方看屏指导，iOS 系统不允许远程注入操作"
        case .fullControl:
            return "本机可被远程控制（需授予屏幕录制与辅助功能权限）"
        case .unsupported:
            return "本机暂不支持被远程协助"
        }
    }
}

/// 主控方在对方画面上画的标注（看屏指导用，坐标归一化 0...1）。
/// 发送走 facade remote.sendInput 的 annotation 事件
/// （内核已支持，见 Models.remoteSendInput），不再有
/// 独立的接收端协议桩：画面只走 WebRTC H264 媒体轨
/// （见 WebRtcSignaling.swift），iOS 被控侧帧源是 Broadcast
/// Upload Extension（见 LittleLawBroadcast/SampleHandler.swift），
/// 扩展进程内存上限很紧（约 50MB 量级），编码与推流策略
/// 需真机实测。
public struct GuidanceAnnotation: Equatable, Sendable {
    public var x: Double
    public var y: Double
    public var text: String?

    public init(x: Double, y: Double, text: String? = nil) {
        self.x = x
        self.y = y
        self.text = text
    }
}
