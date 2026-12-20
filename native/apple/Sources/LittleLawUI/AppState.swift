import Foundation
import LittleLawCore
import SwiftUI

/// 一级导航（原创信息架构，方案 §3.1，不照搬 Telegram）：
/// 工作台 / 设备 / 消息 / 文件 / 协助 / 设置。
/// iOS 底部 tab 只放五项（协助从工作台与设备页双入口进），
/// macOS 左栏六项全放。枚举本身六项共用，平台差异在 RootView。
/// 命名 AppSection 而非 Section：同模块内 Section 会遮蔽
/// SwiftUI.Section，导致各页 List 里的 Section{} 全部解析到枚举。
public enum AppSection: String, CaseIterable, Identifiable, Sendable {
    case workbench = "工作台"
    case devices = "设备"
    case messages = "消息"
    case files = "文件"
    case assist = "协助"
    case settings = "设置"

    public var id: String { rawValue }

    var systemImage: String {
        switch self {
        case .workbench: return "square.grid.2x2"
        case .devices: return "laptopcomputer.and.iphone"
        case .messages: return "bubble.left.and.bubble.right"
        case .files: return "folder"
        case .assist: return "person.wave.2"
        case .settings: return "gearshape"
        }
    }

    /// iOS 底部 tab 的五项（不含协助）。
    static var phoneTabs: [AppSection] {
        [.workbench, .devices, .messages, .files, .settings]
    }
}

/// 待处理事项（工作台置顶）：配对请求 / 远控申请 / 传输任务 / 离线邮箱。
/// 骨架只接通配对请求一类，其余待内核事件联调后填充。
public struct PendingItem: Identifiable, Equatable, Sendable {
    public enum Kind: String, Sendable {
        case pairRequest = "配对请求"
        case assistRequest = "协助申请"
        case transfer = "传输任务"
        case mailbox = "离线消息待收"
    }

    public var id: String
    public var kind: Kind
    public var title: String
    public var detail: String?
}

/// 全局状态：持有引擎、首屏数据、皮肤与 transport 配置/状态。
/// 数据来源是真引擎调用（store.allPeers 等）；引擎未启动或调用失败时
/// 列表为空并把原因写进 lastError 展示，不拿假数据充数。
///
/// transport 生命周期：
/// - 启动时从 UserDefaults 读 TransportSettings 传入 engine create，
///   内核真节点随引擎起停；设置页改配置走 applyTransportSettings
///   持久化 + 重建引擎（llcore.h 无运行时改 transport 的方法）。
/// - 前台：tick 循环 drain 事件 + 周期刷新 engine.info 状态
///   （在线/中继连接只认 info 的 transport 字段，不认配置值）。
/// - iOS 后台：系统会挂起进程，socket 保不住——不关引擎（身份/store
///   还在），只停 tick 循环省电；回前台 pollEvents 收割积压事件、
///   rescanDiscovery 重扫、refresh 拉状态。后台期间靠中转离线邮箱
///   补投（配了 rendezvousUrl 时），没配中转则消息等对方重连补投。
/// - macOS 无此挂起问题，inactive 不停 tick（见 handleScenePhase）。
@MainActor
public final class AppState: ObservableObject {
    @Published public var skin: Skin = .plain
    @Published public private(set) var info: EngineInfo?
    @Published public private(set) var peers: [Peer] = []
    @Published public private(set) var conversations: [ConversationSummary] = []
    @Published public private(set) var pendingItems: [PendingItem] = []
    @Published public private(set) var lastError: String?
    /// 当前生效的 transport 配置（启动时从 UserDefaults 读）。
    @Published public private(set) var transportSettings = TransportSettings.load()

    private var engine: LittleLawEngine?
    private var tickTask: Task<Void, Never>?
    private var eventTask: Task<Void, Never>?
    /// 记住启动参数，改 transport 配置时按原样重建引擎。
    private var dataDirectory: URL?
    private var deviceName: String?
    private var isForeground = true

    public init() {}

    /// 我的设备（isSelfDevice）与好友设备分开，设备页统一列表内分组。
    public var myDevices: [Peer] { peers.filter(\.isMine) }
    public var friendDevices: [Peer] { peers.filter { !$0.isMine } }

    /// transport 运行状态（来自最近一次 engine.info）。
    public var transportStatus: TransportStatus {
        TransportStatus(info: info)
    }

    /// 启动引擎并拉首屏数据。dataDir 由 App 入口决定
    /// （iOS 沙盒 Documents / macOS Application Support）。
    /// 重复调用先关旧引擎，避免句柄泄漏与双 tick。
    public func start(dataDirectory: URL, deviceName: String? = nil) async {
        self.dataDirectory = dataDirectory
        self.deviceName = deviceName
        transportSettings = TransportSettings.load()
        await restartEngine()
    }

    /// 设置页保存 transport 配置：先校验，再持久化，最后重建引擎
    /// 使新配置生效。返回 nil 表示已应用；否则返回可展示的原因
    /// （校验失败不落盘、不动正在运行的引擎）。
    public func applyTransportSettings(_ settings: TransportSettings) async -> String? {
        if let error = settings.validationError() {
            return error
        }
        var normalized = settings
        normalized.rendezvousUrl = settings.normalizedRendezvousUrl
        normalized.save()
        transportSettings = normalized
        guard dataDirectory != nil else {
            // 引擎还没启动过：配置已落盘，下次 start 自动读。
            return nil
        }
        await restartEngine()
        return lastError
    }

    private func restartEngine() async {
        stop()
        guard let dataDirectory else { return }
        do {
            let engine = try LittleLawEngine(
                dataDirectory: dataDirectory, deviceName: deviceName,
                transport: transportSettings)
            self.engine = engine
            lastError = nil
            await refresh()
            startEventLoop(engine: engine)
            if isForeground {
                startTickLoop(engine: engine)
            }
        } catch let error as LlcoreError {
            lastError = "引擎启动失败：\(error.userMessage)"
        } catch {
            lastError = "引擎启动失败：\(error)"
        }
    }

    public func stop() {
        tickTask?.cancel()
        tickTask = nil
        eventTask?.cancel()
        eventTask = nil
        engine?.close()
        engine = nil
    }

    /// 前后台切换（App 入口把 scenePhase 转进来）。
    /// iOS 进后台停 tick、回前台恢复并收割；macOS 只在回前台时
    /// 刷新一次，不停 tick（桌面进程不被系统挂起）。
    public func handleScenePhase(isActive: Bool) async {
        isForeground = isActive
        guard let engine else { return }
        if isActive {
            // 先 drain 后台积压事件，再重扫发现、拉全量状态。
            _ = try? await engine.pollEvents()
            _ = try? await engine.rescanDiscovery()
            await refresh()
            if tickTask == nil {
                startTickLoop(engine: engine)
            }
        } else {
            #if os(iOS)
            tickTask?.cancel()
            tickTask = nil
            #endif
        }
    }

    /// 拉首屏数据：身份、对端、会话摘要、挂起配对请求。
    /// pendingPairRequests 是回放语义，启动/回前台都要拉，
    /// 不能只靠事件推送（订阅晚到会丢配对弹窗）。
    public func refresh() async {
        guard let engine else { return }
        do {
            let info = try await engine.info()
            self.info = info
            peers = try await engine.allPeers()
            conversations = try await engine.conversationSummaries(
                myDeviceId: info.deviceId)
            let pending = try await engine.pendingPairRequests()
            pendingItems = pending.map { request in
                PendingItem(
                    id: "pair-\(request.requestId)",
                    kind: .pairRequest,
                    title: "有设备请求配对",
                    detail: request.pin.map { "安全码 \($0)" })
            }
            lastError = nil
        } catch let error as LlcoreError {
            lastError = "数据加载失败：\(error.userMessage)"
        } catch {
            lastError = "数据加载失败：\(error)"
        }
    }

    /// 事件订阅：收到 peersChanged/messageAdded 等后刷新对应数据。
    /// 骨架粗粒度全量 refresh；数据量上来后按事件类型增量更新。
    private func startEventLoop(engine: LittleLawEngine) {
        eventTask = Task { [weak self] in
            for await event in engine.eventStream() {
                guard let self, !Task.isCancelled else { return }
                switch event.type {
                case "pairRequested", "peersChanged", "peerPaired",
                     "peerRemoved", "messageAdded", "messagesDeleted",
                     "receiptsUpdated", "profileReceived",
                     // rendezvous 在线/中继状态变化：refresh 会重拉
                     // engine.info，状态展示随之更新。
                     "connected", "disconnected", "peerOnline", "peerOffline":
                    await self.refresh()
                default:
                    break
                }
            }
        }
    }

    /// 定时 drain 内核事件。transport 模式下推进在内核维护线程，
    /// tick 只收割事件；每 10 轮（约 5 秒）顺带刷新一次 engine.info，
    /// 让在线/中继状态展示不靠事件猜（断线重连的中间态也要如实显示）。
    private func startTickLoop(engine: LittleLawEngine) {
        tickTask?.cancel()
        tickTask = Task { [weak self] in
            var rounds = 0
            while !Task.isCancelled {
                try? await engine.tick()
                rounds += 1
                if rounds % 10 == 0, let self {
                    if let info = try? await engine.info() {
                        self.info = info
                    }
                }
                try? await Task.sleep(nanoseconds: 500_000_000)
            }
        }
    }
}
