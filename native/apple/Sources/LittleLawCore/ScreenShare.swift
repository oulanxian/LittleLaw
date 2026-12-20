import Foundation

/// 远程协助的平台能力上限（方案 §5.1）。
///
/// iOS 系统禁止任何 App 向其他 App 注入触控/按键事件，
/// 这是系统上限、不是实现没做完：iOS 被控只能「看屏指导」——
/// ReplayKit 共享屏幕，主控方看画面 + 语音/标注指引，
/// 操作仍由机主本人完成。UI 文案必须如实写清，不能承诺真控制。
/// macOS 被控可真控制（ScreenCaptureKit + CGEvent，需屏幕录制 +
/// 辅助功能双权限），但本骨架未实现，仅占位标注。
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

/// 主 App 接收端接口：作为主控方接收对方屏幕流、发送标注。
///
/// 骨架状态：只有接口与未实现桩。真实链路按方案 §5.2：
/// 信令/授权进 Rust 内核 remote 模块（复用配对信任与
/// rendezvous/WebRTC 建链），媒体帧在平台层直通 WebRTC 视频轨、
/// 不进内核。iOS 被控侧帧源是 Broadcast Upload Extension
/// （见 LittleLawBroadcast/SampleHandler.swift），
/// 经 App Group 共享容器或本地 socket 交给主 App 再上行——
/// 扩展进程内存上限很紧（约 50MB 量级），编码与推流策略需真机实测。
public protocol ScreenShareReceiving: AnyObject {
    /// 向已配对设备申请看屏/控制；对方授权后开始收流。
    /// 授权弹窗、指纹安全码核对由内核 remote 状态机驱动。
    func startViewing(peerId: String) async throws
    /// 发送一处指导标注（iOS 被控时这是主控方唯一能做的「操作」）。
    func sendAnnotation(_ annotation: GuidanceAnnotation) async throws
    /// 结束会话（任一端可随时断开，被控端有常驻指示与一键断开）。
    func stopViewing() async
}

/// 未实现桩：明确抛错而非假装成功，避免 UI 误报已连通。
public final class UnimplementedScreenShareReceiver: ScreenShareReceiving {
    public enum Failure: Error, Equatable {
        case notImplemented(String)
    }

    public init() {}

    public func startViewing(peerId: String) async throws {
        throw Failure.notImplemented(
            "看屏接收端未实现：待 WebRTC 媒体管线与内核 remote 信令联调（peerId=\(peerId)）")
    }

    public func sendAnnotation(_ annotation: GuidanceAnnotation) async throws {
        throw Failure.notImplemented("标注通道未实现：待 DataChannel 联调")
    }

    public func stopViewing() async {}
}
