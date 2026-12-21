import Foundation
import LittleLawCore
import SwiftUI
import UserNotifications
#if os(iOS)
import UIKit
#elseif os(macOS)
import AppKit
import ApplicationServices
// CGEvent/CGEventType/CGMouseButton 的正主模块，
// 不靠 AppKit/SwiftUI 的传递导入。
import CoreGraphics
#endif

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

/// 会话列表项：conversationSummaries 摘要 + 命名解析后的展示形态。
/// 无消息的已配对设备/群也补入口（preview「还没有消息」），
/// 与 Qt 壳 loadRealData 口径一致，方便发第一条。
public struct ConversationItem: Identifiable, Equatable, Sendable {
    public var convId: String
    public var name: String
    public var preview: String
    public var atMs: Int64
    public var unread: Int
    public var isGroup: Bool
    public var peerId: String?
    public var groupId: String?

    public var id: String { convId }
    /// sync.markRead 的 convKey：私聊 peerId、群聊 groupId。
    public var convKey: String { groupId ?? peerId ?? "" }
}

/// 线程安全 Bool 标志（采集队列读、主线程写）。
/// 采集层 wantsJpegFrame 在采集队列回调，不能碰
/// MainActor 隔离的 AppState/协调器状态，靠它镜像。
final class BoolFlag: @unchecked Sendable {
    private let lock = NSLock()
    private var storage = false
    var value: Bool {
        get { lock.lock(); defer { lock.unlock() }; return storage }
        set { lock.lock(); storage = newValue; lock.unlock() }
    }
}

/// 待授权的协助申请（remoteRequested 事件 / remote.state 回放）。
public struct RemoteIncoming: Identifiable, Equatable, Sendable {
    public var peerId: String
    public var peerName: String
    public var safetyCode: String
    public var reason: String

    public var id: String { peerId }
}

/// 删除同步通知（messagesDeleted 事件）：聊天页据此
/// 只移除对应 msgId，不靠全量重拉猜删了哪条。
public struct DeletedNotice: Identifiable, Equatable, Sendable {
    public var id = UUID()
    public var peerId: String
    public var msgIds: [String]
    public var clearAll: Bool
}

/// 一次性提示（配对结果/发送结果/失败原因），RootView 顶部横幅展示。
public struct NoticeItem: Identifiable, Equatable, Sendable {
    public var id = UUID()
    public var text: String
}

/// 本机设备名/型号（传给内核身份；内核自动名是
/// 「苹果-Unknown」这类占位，真机个人卡与对方发现列表
/// 都顶着它，必须传真名）。
/// iOS 16+ 无 entitlement 时 UIDevice.name 返回通用名
/// （如 "iPhone"），仍优于 Unknown；型号用 utsname
/// machine（如 iPhone17,1）。macOS 用 Host localizedName。
public enum DeviceIdentity {
    public static var name: String {
        #if os(iOS)
        let name = UIDevice.current.name
        return name.isEmpty ? "iPhone" : name
        #elseif os(macOS)
        let name = Host.current().localizedName ?? ""
        return name.isEmpty ? "Mac" : name
        #else
        return "LittleLaw"
        #endif
    }

    public static var model: String {
        var systemInfo = utsname()
        uname(&systemInfo)
        let machine = withUnsafeBytes(of: &systemInfo.machine) { raw in
            String(decoding: raw.prefix(while: { $0 != 0 }), as: UTF8.self)
        }
        return machine
    }
}

/// 扫码/粘贴引导码的处理结果。answerBlob 非空表示已入账
/// 对方 offer、但应答未能自动回传（或直连回传进行中），
/// 界面应展示应答码让对方扫/粘贴兜底。
public struct ScanPairOutcome: Equatable, Sendable {
    public var message: String
    public var answerBlob: String?
}

/// 本地收藏项（与 Flutter FeatureStore 同口径：本地偏好，
/// 不跨设备同步；存 UserDefaults JSON）。
public struct FavoriteItem: Codable, Equatable, Identifiable, Sendable {
    public var msgId: String
    public var convKey: String
    public var title: String
    public var preview: String
    public var atMs: Int64
    public var kind: Int
    public var id: String { msgId }
}

/// 本地剪贴板历史项（发送/接收时记录，本地偏好）。
public struct ClipboardHistoryItem: Codable, Equatable, Identifiable, Sendable {
    public var id: String
    public var text: String
    public var peerName: String
    public var outgoing: Bool
    public var atMs: Int64
}

/// 全局状态：持有引擎与六页真数据。
/// 数据口径与 Qt 壳 loadRealData 一致：store.allPeers + sync.linkKind +
/// pairing.pinFor、store.allGroups、store.conversationSummaries、
/// store.listFileMessages + fileStorageStats、pairing.pendingRequests、
/// discovery.current、remote.state。引擎未启动或单项调用失败时
/// 该项为空并把原因拼进 lastError 展示，不拿演示数据充数。
///
/// transport 生命周期：
/// - 启动时从 UserDefaults 读 TransportSettings 传入 engine create，
///   内核真节点随引擎起停；设置页改配置走 applyTransportSettings
///   持久化 + 重建引擎（llcore.h 无运行时改 transport 的方法）。
/// - 前台：tick 循环 drain 事件；事件驱动 refresh（新消息/在线/
///   配对/发现集合变化），不靠手动刷新。
/// - iOS 后台：停 tick 省电；回前台 pollEvents 收割积压、
///   rescanDiscovery 重扫、refresh 拉全量（含 pendingRequests 回放，
///   配对弹窗不丢）。后台靠中转离线邮箱补投（配了中转时）。
@MainActor
public final class AppState: ObservableObject {
    /// 氛围皮肤（持久化到 UserDefaults，重启不丢）。
    @Published public var skin: Skin = Skin(
        rawValue: UserDefaults.standard.string(forKey: "ui.skin") ?? "") ?? .plain {
        didSet {
            UserDefaults.standard.set(skin.rawValue, forKey: "ui.skin")
        }
    }
    @Published public private(set) var info: EngineInfo?
    @Published public private(set) var peers: [Peer] = []
    @Published public private(set) var groups: [GroupInfo] = []
    @Published public private(set) var conversations: [ConversationItem] = []
    @Published public private(set) var discovered: [DiscoveredDevice] = []
    @Published public private(set) var pendingPairRequests: [PendingPairRequest] = []
    @Published public private(set) var fileMessages: [ChatMessage] = []
    @Published public private(set) var fileStats: FileStorageStats?
    /// peerId -> direct/mailbox/offline（sync.linkKind 真状态）。
    @Published public private(set) var linkKinds: [String: String] = [:]
    /// peerId -> 安全码原文 6 位（pairing.pinFor）。
    @Published public private(set) var safetyCodes: [String: String] = [:]
    /// fileId -> (doneBytes,totalBytes)（transfer progress 事件）。
    @Published public private(set) var transferProgress: [String: [Int64]] = [:]
    @Published public private(set) var remoteState: RemoteStateInfo = .idle
    @Published public private(set) var remoteLog: [String] = []
    /// 配对请求弹窗（新请求到达时置位，接受/拒绝后清）。
    @Published public var pairAlert: PendingPairRequest?
    /// 协助授权弹窗（remoteRequested 到达时置位）。
    @Published public var remoteAlert: RemoteIncoming?
    /// 已发出「邀请控制」等待对方发起请求控制的对端
    /// （邀请=本机被控：先上报能力/权限上限并给对方发
    /// 邀请消息，对方点「请求控制」后走 remote.request
    /// 到本机、本机在授权弹窗点允许才真正共享；内核
    /// 无反向邀请信令，不假装已建立会话）。
    @Published public private(set) var remoteInvitePeer: Peer?
    @Published public var notice: NoticeItem?
    /// 最近一次删除同步（聊天页增量移除用）。
    @Published public private(set) var deletedNotice: DeletedNotice?
    @Published public private(set) var lastError: String?
    /// 当前生效的 transport 配置（启动时从 UserDefaults 读）。
    @Published public private(set) var transportSettings = TransportSettings.load()
    /// 协助权限开关（随 remote.request/respond 的 permissions 发出，
    /// 与 Qt 壳默认一致：操作关、剪贴板/文件开）。
    /// 本地收藏/置顶会话/置顶消息/剪贴板历史（本地偏好，
    /// UserDefaults 持久化；不跨设备同步，与现版一致）。
    @Published public private(set) var favorites: [FavoriteItem] = []
    @Published public private(set) var pinnedConversations: Set<String> = []
    @Published public private(set) var pinnedMessages: [String: String] = [:]
    @Published public private(set) var clipboardHistory: [ClipboardHistoryItem] = []
    @Published public var permInput = false
    @Published public var permClipboard = true
    @Published public var permFile = true
    /// 公网远控（remote.public* 真 facade）：状态/验证码/
    /// 审计。验证码只存内存展示，不落盘。
    @Published public private(set) var publicRemote: PublicRemoteState = .idle
    @Published public private(set) var publicCode: String?
    @Published public private(set) var publicAudit: [String] = []
    /// 公网远控待确认弹窗（publicRequested 事件）。
    @Published public var publicAlert: RemoteIncoming?
    /// 远控画面最新帧（remote.frameLatest 轮询，后台
    /// 降采样解码后发布 CGImage；主线程不解整帧）。
    @Published public private(set) var remoteFrameImage: CGImage?
    @Published public private(set) var remoteFrameAtMs: Int64?
    @Published public private(set) var remoteFrameNote: String?
    /// 被控采集状态文案（权限/停帧原因如实展示）。
    @Published public private(set) var screenCaptureNote: String?
    /// 被控采集结构化诊断（阶段/下一步/能否重试/原始
    /// 错误），远控界面据此给重试按钮，不靠文案猜。
    @Published private(set) var screenCaptureStatus: ScreenCaptureStatus?
    /// 画面帧上行失败文案（与采集诊断分开：采集正常
    /// 但发送失败时两条都可见，互不覆盖）。
    @Published public private(set) var screenFrameSendNote: String?
    /// 本次被控已成功上行的帧数（节流发布，证明真在发）。
    @Published public private(set) var screenFramesSent: Int64 = 0
    /// 通话对端视频最新帧 / 本地预览帧（后台解码）。
    @Published public private(set) var callRemoteVideoImage: CGImage?
    @Published public private(set) var callLocalVideoImage: CGImage?
    /// 通话媒体状态文案（权限失败/无帧原因；nil=正常）。
    @Published public private(set) var callMediaNote: String?
    /// 通话 UI 状态（约定 call.*；内核未上线时发起会
    /// 如实失败，不假装接通）。
    @Published public private(set) var callState: CallStateInfo = .idle
    @Published public var callMuted = false
    @Published public var callSpeaker = false
    @Published public var callCameraOn = true
    /// 独立远控界面是否呈现（根视图全局 sheet；收起不
    /// 断会话，悬浮条可再打开）。会话 active/申请中自动置位。
    @Published public var remoteSessionPresented = false
    /// 远控会话开始时刻（界面计时；idle 时 nil）。
    @Published public private(set) var remoteSessionSince: Date?
    /// 远控画质/帧率选择（工具栏；经 remote.mediaConfigure
    /// 下发内核，帧轮询间隔随帧率调整）。
    @Published public private(set) var remoteMediaWidth = 1280
    @Published public private(set) var remoteMediaHeight = 720
    @Published public private(set) var remoteMediaFps = 30
    /// 进行中的主动配对（deviceId 集合，取消入口用）。
    @Published public private(set) var pairingInFlight: Set<String> = []
    /// 本机局域网地址 "IP:端口"（多网卡列全，refresh 更新；
    /// facade 枚举与壳 getifaddrs 取并集，手动配对核对用）。
    @Published public private(set) var localAddresses: [String] = []

    private var engine: LittleLawEngine?
    private var tickTask: Task<Void, Never>?
    private var eventTask: Task<Void, Never>?
    private var dataDirectory: URL?
    private var deviceName: String?
    private var isForeground = true
    private var refreshing = false
    private var refreshAgain = false
    /// 已弹过窗的配对请求 id，避免 refresh 回放反复弹窗；
    /// 请求消失后从集合移除（对方取消后同 id 不会复用）。
    private var shownPairIds: Set<String> = []
    private var remoteInputLogged = false
    private var noticeTask: Task<Void, Never>?
    /// 已处理过的 answerDelivered 引导包，防事件重放重复入账
    /// （重复入账会被内核以令牌已消费拒绝，误报配对失败）。
    private var handledAnswerBlobs: Set<String> = []
    private var frameTask: Task<Void, Never>?
    private var framePeerId: String?
    /// 本机主动结束标记：区分「我挂断/取消」与「对方拒绝/
    /// 超时/断线」，后者必须给明确原因提示，前者不误报失败。
    private var callLocalEnd = false
    private var remoteLocalEnd = false
    private var publicLocalEnd = false
    /// 呼叫/申请发出时刻（超时看门狗：事件丢了也不能
    /// 永远停在「正在呼叫/等待授权」无提示）。
    private var callOutgoingSince: Date?
    private var remoteRequestSince: Date?
    private var publicRequestSince: Date?
    private var sessionPolling = false
    /// 真实媒体引擎（懒建：首次通话 active / 被控 active
    /// 才创建并接回调，避免启动期占麦克风/摄像头）。
    private var callMedia: CallMediaEngine?
    private var callMediaActive = false
    private var screenCapture: ScreenCaptureEngine?
    /// 媒体帧上行连续失败计数（节流提示，不逐帧刷 toast）。
    private var mediaSendFailures = 0
    /// 帧上行单飞合并：发送慢时只留最新一帧，
    /// 不让 Task 排队堆积出过期画面与连环失败。
    private var screenFrameSending = false
    private var pendingScreenFrame: (Data, Int, Int, Int64)?
    private var screenFramesSentTotal: Int64 = 0
    private var lastRemoteFrameAtMs: Int64?
    /// WebRTC 媒体轨协调器（远控/通话 H264+PCM，
    /// 失败回退 JPEG/PCM 信令帧，见 WebRtcCoordinator）。
    private let webRtc = WebRtcCoordinator()
    /// webRtc.isRemoteHostLive 的跨线程镜像（采集队列读）。
    private let remoteHostLiveFlag = BoolFlag()

    public init() {
        loadLocalFeatures()
        wireWebRtc()
    }

    /// WebRTC 协调器回调接线：硬解帧发布到既有画面区
    /// （与 JPEG 帧同为 CGImage，界面不用改），DataChannel
    /// 输入先过权限门控再注入（绕过内核门控的通道必须
    /// 本地复核授权，见 handleWebRtcRemoteInput）。
    private func wireWebRtc() {
        webRtc.engineProvider = { [weak self] in self?.engine }
        webRtc.onLog = { [weak self] text in
            self?.appendRemoteLog(text)
        }
        webRtc.onRemoteFrame = { [weak self] image in
            guard let self else { return }
            self.remoteFrameImage = image
            self.remoteFrameAtMs =
                Int64(Date().timeIntervalSince1970 * 1000)
            self.remoteFrameNote = nil
        }
        webRtc.onRemoteLiveChanged = { [weak self] in
            self?.syncFramePolling()
        }
        webRtc.onRemoteInput = { [weak self] event in
            self?.handleWebRtcRemoteInput(event)
        }
        webRtc.onCallVideo = { [weak self] image in
            self?.callRemoteVideoImage = image
        }
        webRtc.onCallAudio = { [weak self] data in
            self?.callMedia?.playRemoteAudio(data)
        }
        webRtc.onCallNote = { [weak self] text in
            self?.callMediaNote = text
        }
    }

    private func loadLocalFeatures() {
        let defaults = UserDefaults.standard
        if let data = defaults.data(forKey: "features.favorites"),
           let items = try? JSONDecoder().decode([FavoriteItem].self, from: data) {
            favorites = items
        }
        pinnedConversations = Set(
            defaults.stringArray(forKey: "features.pinnedConvs") ?? [])
        if let data = defaults.data(forKey: "features.pinnedMessages"),
           let map = try? JSONDecoder().decode([String: String].self, from: data) {
            pinnedMessages = map
        }
        if let data = defaults.data(forKey: "features.clipboardHistory"),
           let items = try? JSONDecoder().decode(
               [ClipboardHistoryItem].self, from: data) {
            clipboardHistory = items
        }
    }

    private func saveLocalFeatures() {
        let defaults = UserDefaults.standard
        if let data = try? JSONEncoder().encode(favorites) {
            defaults.set(data, forKey: "features.favorites")
        }
        defaults.set(Array(pinnedConversations), forKey: "features.pinnedConvs")
        if let data = try? JSONEncoder().encode(pinnedMessages) {
            defaults.set(data, forKey: "features.pinnedMessages")
        }
        if let data = try? JSONEncoder().encode(clipboardHistory) {
            defaults.set(data, forKey: "features.clipboardHistory")
        }
    }

    public func isFavorite(msgId: String) -> Bool {
        favorites.contains { $0.msgId == msgId }
    }

    public func toggleFavorite(_ item: FavoriteItem) {
        if isFavorite(msgId: item.msgId) {
            favorites.removeAll { $0.msgId == item.msgId }
            showNotice("已取消收藏")
        } else {
            favorites.insert(item, at: 0)
            showNotice("已收藏")
        }
        saveLocalFeatures()
    }

    public func removeFavorite(msgId: String) {
        favorites.removeAll { $0.msgId == msgId }
        saveLocalFeatures()
    }

    /// 置顶会话 key：群 groupId、私聊 peerId（与现版同口径）。
    public func togglePinnedConversation(key: String) {
        if pinnedConversations.contains(key) {
            pinnedConversations.remove(key)
        } else {
            pinnedConversations.insert(key)
        }
        saveLocalFeatures()
    }

    public func setPinnedMessage(convKey: String, msgId: String?) {
        if let msgId {
            pinnedMessages[convKey] = msgId
        } else {
            pinnedMessages.removeValue(forKey: convKey)
        }
        saveLocalFeatures()
    }

    private func recordClipboard(text: String, peerName: String, outgoing: Bool) {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return }
        clipboardHistory.insert(
            ClipboardHistoryItem(
                id: UUID().uuidString, text: text, peerName: peerName,
                outgoing: outgoing,
                atMs: Int64(Date().timeIntervalSince1970 * 1000)),
            at: 0)
        if clipboardHistory.count > 50 {
            clipboardHistory.removeLast(clipboardHistory.count - 50)
        }
        saveLocalFeatures()
    }

    public func clearClipboardHistory() {
        clipboardHistory = []
        saveLocalFeatures()
    }

    public var myDevices: [Peer] { peers.filter(\.isMine) }
    public var friendDevices: [Peer] { peers.filter { !$0.isMine } }
    public var myId: String { info?.deviceId ?? "" }
    public var engineReady: Bool { engine != nil }
    public var totalUnread: Int { conversations.reduce(0) { $0 + $1.unread } }
    /// 发现到但未配对的设备（设备页「配对」入口与工作台待处理用）。
    public var unpairedDiscovered: [DiscoveredDevice] {
        let paired = Set(peers.map(\.deviceId))
        return discovered.filter { !paired.contains($0.deviceId) && $0.deviceId != myId }
    }

    public var transportStatus: TransportStatus {
        TransportStatus(info: info)
    }

    public func peerName(_ deviceId: String) -> String {
        if deviceId == myId { return info?.deviceName ?? "本机" }
        if let peer = peers.first(where: { $0.deviceId == deviceId }) {
            return peer.displayName
        }
        if let device = discovered.first(where: { $0.deviceId == deviceId }) {
            return device.displayName
        }
        return deviceId.isEmpty ? "未知设备" : String(deviceId.prefix(8)) + "…"
    }

    /// 当前连接模式（route 契约优先：lan/p2p/relay/offline
    /// + 内核中文 routeLabel；旧内核无 route 时回退
    /// sync.linkKind 口径，不编造 P2P/局域网细分）。
    public func routeInfo(peerId: String) -> (route: String, label: String) {
        if let peer = peers.first(where: { $0.deviceId == peerId }),
           let route = peer.route, !route.isEmpty {
            if let label = peer.routeLabel, !label.isEmpty {
                return (route, label)
            }
            return (route, Self.routeLabel(route))
        }
        switch linkKinds[peerId] {
        case "direct": return ("direct", "直连")
        case "mailbox": return ("relay", "中继")
        default: return ("offline", "离线排队")
        }
    }

    static func routeLabel(_ route: String) -> String {
        switch route {
        case "lan": return "局域网直连"
        case "p2p": return "P2P"
        case "relay": return "中继"
        case "offline": return "离线排队"
        default: return route
        }
    }

    public func linkText(peerId: String) -> String {
        let info = routeInfo(peerId: peerId)
        return info.route == "offline" ? info.label : "在线 · \(info.label)"
    }

    public func isOnline(peerId: String) -> Bool {
        routeInfo(peerId: peerId).route != "offline"
    }

    private var permissions: RemotePermissions {
        RemotePermissions(view: true, input: permInput,
                          clipboard: permClipboard, file: permFile)
    }

    // MARK: - 引擎生命周期

    public func start(dataDirectory: URL, deviceName: String? = nil) async {
        self.dataDirectory = dataDirectory
        // 壳没传名时兜底取真设备名，绝不让内核落到
        // 「苹果-Unknown」自动名（老安装的自动名由内核
        // 在传真名后自动补正落盘）。
        let trimmed = deviceName?.trimmingCharacters(in: .whitespacesAndNewlines)
        self.deviceName = (trimmed?.isEmpty == false) ? trimmed : DeviceIdentity.name
        transportSettings = TransportSettings.load()
        await restartEngine()
        // 本地通知授权：未决定时启动即请求，否则后台新消息/
        // 配对请求通知被系统静默丢弃（此前只有设置页按钮，
        // 多数用户永远收不到）。拒绝后设置页仍可改。
        let center = UNUserNotificationCenter.current()
        let settings = await center.notificationSettings()
        if settings.authorizationStatus == .notDetermined {
            _ = try? await center.requestAuthorization(
                options: [.alert, .sound, .badge])
        }
    }

    /// 设置页保存 transport 配置：校验 -> 持久化 -> 重建引擎。
    /// 返回 nil 表示已应用；否则返回可展示的原因
    /// （校验失败不落盘、不动正在运行的引擎）。
    public func applyTransportSettings(_ settings: TransportSettings) async -> String? {
        if let error = settings.validationError() {
            return error
        }
        var normalized = settings
        normalized.rendezvousUrl = settings.normalizedRendezvousUrl
        normalized.save()
        transportSettings = normalized
        guard dataDirectory != nil else { return nil }
        await restartEngine()
        return lastError
    }

    private func restartEngine() async {
        stop()
        guard let dataDirectory else { return }
        do {
            let engine = try LittleLawEngine(
                dataDirectory: dataDirectory, deviceName: deviceName,
                deviceModel: DeviceIdentity.model,
                transport: transportSettings)
            self.engine = engine
            lastError = nil
            await refresh()
            await configureRemote(engine: engine)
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
        stopFramePolling()
        callMedia?.stop()
        callMediaActive = false
        screenCapture?.stop()
        webRtc.teardownAll()
        pendingScreenFrame = nil
        screenFrameSendNote = nil
        engine?.close()
        engine = nil
    }

    /// 上报本机远控能力/显示器/权限上限（remote.configure）。
    /// 此前从未调用：内核 displays 恒空、能力只靠 platform
    /// 缺省推断。权限开关变化后由协助页再次调用收紧上限。
    public func configureRemote() async {
        guard let engine else { return }
        await configureRemote(engine: engine)
    }

    private func configureRemote(engine: LittleLawEngine) async {
        #if os(iOS)
        let capability = "viewOnly"
        #else
        let capability = "fullControl"
        #endif
        do {
            try await engine.remoteConfigure(
                capability: capability,
                displays: Self.localDisplays(),
                allowedPermissions: permissions)
        } catch {
            appendRemoteLog(failureText("上报本机远控能力", error))
        }
    }

    /// 本机显示器像素尺寸（configure 的 displays）。
    public static func localDisplays() -> [RemoteDisplay] {
        #if os(iOS)
        let screen = UIScreen.main
        let scale = screen.scale
        return [RemoteDisplay(
            id: 0,
            width: Int(screen.bounds.width * scale),
            height: Int(screen.bounds.height * scale),
            scaleMilli: Int(scale * 1000),
            primary: true)]
        #elseif os(macOS)
        return NSScreen.screens.enumerated().map { index, screen in
            let scale = screen.backingScaleFactor
            return RemoteDisplay(
                id: index,
                width: Int(screen.frame.width * scale),
                height: Int(screen.frame.height * scale),
                scaleMilli: Int(scale * 1000),
                primary: index == 0)
        }
        #else
        return []
        #endif
    }

    public func handleScenePhase(isActive: Bool) async {
        isForeground = isActive
        if isActive {
            // 回前台同步被控采集意图；后台暂停的恢复由
            // 采集引擎监听 didBecomeActive 自动重试，
            // 被拒绝的不会在这里偷偷重弹授权。
            syncScreenCapture()
        }
        guard let engine else { return }
        if isActive {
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

    // MARK: - 真数据刷新

    /// 全量拉六页数据。单项失败不拖垮整表：失败项保留空/旧值，
    /// 原因逐项拼进 lastError（如实标注，不静默）。
    public func refresh() async {
        guard let engine else { return }
        if refreshing {
            refreshAgain = true
            return
        }
        refreshing = true
        defer {
            refreshing = false
            if refreshAgain {
                refreshAgain = false
                Task { await self.refresh() }
            }
        }
        var errors: [String] = []
        func note(_ label: String, _ error: Error) {
            if let llError = error as? LlcoreError {
                errors.append("\(label)：\(llError.userMessage)")
            } else {
                errors.append("\(label)：\(error)")
            }
        }
        do {
            info = try await engine.info()
        } catch { note("engine.info", error) }
        do {
            let local = try await engine.localAddresses()
            var merged = local.addresses
            for ip in Self.localIPv4Addresses() {
                let text = "\(ip):\(local.grpcPort)"
                if !merged.contains(text) {
                    merged.append(text)
                }
            }
            localAddresses = merged
        } catch { note("pairing.localAddresses", error) }
        do {
            peers = try await engine.allPeers()
        } catch { note("store.allPeers", error) }
        do {
            groups = try await engine.allGroups()
        } catch { note("store.allGroups", error) }
        if let info {
            do {
                let summaries = try await engine.conversationSummaries(
                    myDeviceId: info.deviceId)
                conversations = buildConversations(summaries: summaries)
            } catch { note("store.conversationSummaries", error) }
        }
        do {
            fileMessages = try await engine.listFileMessages(limit: 200)
        } catch { note("store.listFileMessages", error) }
        do {
            fileStats = try await engine.fileStorageStats()
        } catch { note("store.fileStorageStats", error) }
        do {
            pendingPairRequests = try await engine.pendingPairRequests()
            surfacePairAlertIfNeeded()
        } catch { note("pairing.pendingRequests", error) }
        do {
            discovered = try await engine.discoveredDevices()
        } catch { note("discovery.current", error) }
        // 链路与安全码逐台拉（已配对设备量级小；失败按离线/无码处理）。
        var kinds: [String: String] = [:]
        var codes: [String: String] = [:]
        for peer in peers {
            kinds[peer.deviceId] = (try? await engine.linkKind(
                peerId: peer.deviceId)) ?? "offline"
            if let fingerprint = peer.certFingerprint, fingerprint.count == 64,
               let pin = try? await engine.pinFor(peerFingerprint: fingerprint),
               !pin.isEmpty {
                codes[peer.deviceId] = pin
            }
        }
        linkKinds = kinds
        safetyCodes = codes
        // 已完成文件清掉残留进度，避免气泡停在旧百分比。
        for message in fileMessages where message.fileState == 3 {
            if let fileId = message.fileId {
                transferProgress.removeValue(forKey: fileId)
            }
        }
        do {
            applyRemoteState(try await engine.remoteState())
        } catch { note("remote.state", error) }
        do {
            applyPublicState(try await engine.remotePublicState())
        } catch { note("remote.publicState", error) }
        // 通话状态同样靠轮询兜底：此前 refresh 从不拉
        // call.state，来电只靠事件，事件一丢对方毫无提示。
        // 旧内核无 call.state 时静默（发起侧超时看门狗兜底）。
        if let pulled = try? await engine.callState() {
            applyCallState(pulled)
        }
        // 未读角标跟随会话未读总数（清未读后自动归零）。
        #if os(iOS)
        try? await UNUserNotificationCenter.current()
            .setBadgeCount(totalUnread)
        #endif
        lastError = errors.isEmpty ? nil : errors.joined(separator: "；")
    }

    private func buildConversations(
        summaries: [ConversationSummary]
    ) -> [ConversationItem] {
        let groupNames = Dictionary(
            groups.map { ($0.id, $0.name) }, uniquingKeysWith: { first, _ in first })
        var items: [ConversationItem] = []
        var seen: Set<String> = []
        for summary in summaries {
            seen.insert(summary.convId)
            var item = ConversationItem(
                convId: summary.convId, name: summary.convId,
                preview: Self.preview(
                    kind: summary.kind ?? 0, text: summary.text ?? "",
                    fileName: summary.fileName),
                atMs: summary.atMs ?? 0, unread: summary.unread ?? 0,
                isGroup: false, peerId: nil, groupId: nil)
            if summary.convId.hasPrefix("g:") {
                let groupId = String(summary.convId.dropFirst(2))
                item.isGroup = true
                item.groupId = groupId
                item.name = groupNames[groupId] ?? "群聊"
            } else {
                let parts = summary.convId.split(separator: ":").map(String.init)
                if parts.count == 2 {
                    item.peerId = parts[0] == myId ? parts[1] : parts[0]
                }
                item.name = item.peerId.map { peerName($0) } ?? summary.convId
            }
            items.append(item)
        }
        items.sort { $0.atMs > $1.atMs }
        // 置顶会话排前（本地偏好），组内保持时间序。
        let pinned = pinnedConversations
        items.sort {
            let left = pinned.contains($0.convKey)
            let right = pinned.contains($1.convKey)
            if left != right { return left }
            return $0.atMs > $1.atMs
        }
        // 无消息的已配对设备/群补入口（convIdFor=排序后 "a:b"）。
        for peer in peers {
            let convId = myId < peer.deviceId
                ? "\(myId):\(peer.deviceId)" : "\(peer.deviceId):\(myId)"
            if seen.contains(convId) { continue }
            items.append(ConversationItem(
                convId: convId, name: peer.displayName, preview: "还没有消息",
                atMs: 0, unread: 0, isGroup: false,
                peerId: peer.deviceId, groupId: nil))
        }
        for group in groups {
            let convId = "g:\(group.id)"
            if seen.contains(convId) { continue }
            items.append(ConversationItem(
                convId: convId, name: group.name.isEmpty ? "群聊" : group.name,
                preview: "还没有消息", atMs: 0, unread: 0, isGroup: true,
                peerId: nil, groupId: group.id))
        }
        return items
    }

    static func preview(kind: Int, text: String, fileName: String?) -> String {
        let tag: String
        switch kind {
        case 1: tag = "[图片]"
        case 2: tag = "[文件]"
        case 3: tag = "[视频]"
        case 4: tag = "[语音]"
        default: tag = ""
        }
        if tag.isEmpty { return text }
        let name = (fileName?.isEmpty == false) ? fileName! : text
        return name.isEmpty ? tag : "\(tag) \(name)"
    }

    // MARK: - 通话/远控状态转移（事件与轮询共用一条路）

    /// 断点修复：此前来电/远控邀请只靠事件驱动 UI，
    /// refresh 不拉 call.state、tick 不轮询，事件一丢
    /// （后台/订阅晚到/类型名漂移）对方就毫无提示。
    /// 现在事件与 1 秒轮询都汇到 apply*，转移在此统一
    /// 弹窗/提示/呈现独立界面，重复应用同状态无副作用。
    func applyCallState(_ new: CallStateInfo) {
        let prev = callState
        // 轮询可能在 call.request 刚发出、内核状态还没
        // 翻到 outgoing 时读到 idle，别把刚拨的电话误杀：
        // 本地 outgoing 2 秒内忽略 idle 回读。
        if new.state == "idle", prev.state == "outgoing",
           let since = callOutgoingSince,
           Date().timeIntervalSince(since) < 2 {
            return
        }
        if new.state == "incoming", prev.state != "incoming" {
            callLocalEnd = false
            callMuted = false
            callCameraOn = true
            callSpeaker = new.video
            postLocalNotification(
                title: new.video ? "视频通话" : "语音通话",
                body: "\(peerName(new.peerId ?? "")) 正在呼叫你")
        }
        if new.state == "outgoing", prev.state != "outgoing" {
            callLocalEnd = false
            if callOutgoingSince == nil { callOutgoingSince = Date() }
        }
        if new.state == "connecting", callOutgoingSince == nil {
            callOutgoingSince = Date()
        }
        if new.state == "active" {
            callOutgoingSince = nil
        }
        if new.state == "idle", prev.state != "idle" {
            let name = peerName(prev.peerId ?? "")
            let reason = (new.reason?.isEmpty == false) ? new.reason! : nil
            if !callLocalEnd {
                switch prev.state {
                case "outgoing", "connecting":
                    showNotice(
                        reason.map { "呼叫「\(name)」失败：\($0)" }
                            ?? "呼叫「\(name)」未接通：对方拒绝、无应答或已离线（当前连接：\(routeInfo(peerId: prev.peerId ?? "").label)）。请确认对方在线并打开了 LittleLaw",
                        seconds: 7)
                case "incoming":
                    showNotice(
                        reason.map { "「\(name)」的来电已结束：\($0)" }
                            ?? "「\(name)」已取消呼叫", seconds: 6)
                default:
                    showNotice(
                        reason.map { "通话已结束：\($0)" } ?? "通话已结束",
                        seconds: 5)
                }
            }
            callOutgoingSince = nil
            callLocalEnd = false
        }
        // 保留本地已知的 startedAt/peerId/video（轮询回读
        // 个别字段缺失时不把界面打回空白）。
        var merged = new
        if merged.peerId == nil { merged.peerId = prev.peerId }
        if merged.state == "active", merged.startedAtMs == nil {
            merged.startedAtMs = prev.startedAtMs
                ?? Int64(Date().timeIntervalSince1970 * 1000)
        }
        if merged.state != "idle", prev.state != "idle",
           merged.peerId == prev.peerId {
            merged.video = new.video || prev.video
        }
        callState = merged
        syncCallMedia()
        webRtc.syncCall(
            state: merged.state, peerId: merged.peerId,
            video: merged.video)
    }

    func applyRemoteState(_ new: RemoteStateInfo) {
        let prev = remoteState
        if new.state == "incoming" || new.state == "active" {
            // 对方已发起请求控制（或会话已建立），邀请等待结束，
            // 后续走授权弹窗 / 远控界面，不再显示等待行。
            remoteInvitePeer = nil
        }
        if new.state == "requesting", prev.state != "requesting" {
            remoteLocalEnd = false
            if remoteRequestSince == nil { remoteRequestSince = Date() }
            remoteSessionPresented = true
        }
        if new.state == "active", prev.state != "active" {
            remoteRequestSince = nil
            remoteSessionSince = Date()
            remoteSessionPresented = true
            showNotice(prev.role == "host" || new.role == "host"
                ? "协助会话已建立，对方正在查看你的屏幕"
                : "协助会话已建立")
        }
        if new.state == "idle", prev.state != "idle" {
            if !remoteLocalEnd {
                if prev.state == "requesting" {
                    showNotice(
                        "协助申请未通过：对方拒绝、未响应或已离线（当前连接：\(routeInfo(peerId: prev.peerId ?? "").label)）",
                        seconds: 7)
                } else if prev.state == "active" {
                    showNotice("协助会话已结束（对方断开或连接中断）",
                               seconds: 6)
                }
            }
            remoteRequestSince = nil
            remoteSessionSince = nil
            remoteSessionPresented = false
            remoteLocalEnd = false
        }
        remoteState = new
        surfaceRemoteAlertIfNeeded()
        // WebRTC 先同步（被控建 PC 发 offer / 主控等 offer），
        // 帧轮询再按 remoteVideoLive 决定跑不跑 JPEG。
        webRtc.syncRemote(
            active: new.state == "active",
            role: new.role, peerId: new.peerId)
        syncFramePolling()
        syncScreenCapture()
    }

    func applyPublicState(_ new: PublicRemoteState) {
        let prev = publicRemote
        if !new.codeIssued {
            publicCode = nil
        }
        let dialing = ["dialing", "requesting"].contains(new.controllerState)
        let wasDialing = ["dialing", "requesting"].contains(prev.controllerState)
        if dialing, !wasDialing {
            publicLocalEnd = false
            if publicRequestSince == nil { publicRequestSince = Date() }
            remoteSessionPresented = true
        }
        if new.controllerState == "active",
           prev.controllerState != "active" {
            publicRequestSince = nil
            if remoteSessionSince == nil { remoteSessionSince = Date() }
            remoteSessionPresented = true
            showNotice("公网远控会话已建立")
        }
        if new.hostState == "active", prev.hostState != "active" {
            if remoteSessionSince == nil { remoteSessionSince = Date() }
            remoteSessionPresented = true
            showNotice("公网远控会话已建立，对方正在查看你的屏幕")
        }
        let controllerEnded = wasDialing
            && ["idle", "done"].contains(new.controllerState)
        if controllerEnded {
            if !publicLocalEnd {
                showNotice(
                    "公网远控未接通：对方拒绝、验证码不正确或对方不在线",
                    seconds: 7)
            }
            publicRequestSince = nil
            publicLocalEnd = false
            if remoteState.state == "idle" {
                remoteSessionPresented = false
                remoteSessionSince = nil
            }
        }
        if prev.controllerState == "active",
           new.controllerState != "active",
           remoteState.state == "idle" {
            remoteSessionPresented = false
            remoteSessionSince = nil
            if !publicLocalEnd {
                showNotice("公网远控会话已结束", seconds: 6)
            }
            publicLocalEnd = false
        }
        if prev.hostState == "active", new.hostState != "active",
           remoteState.state == "idle",
           new.controllerState != "active" {
            remoteSessionPresented = false
            remoteSessionSince = nil
        }
        publicRemote = new
        // 公网远控 facade 无 remote.webrtc* 信令通道
        // （webrtc 信令只绑已配对活动会话），公网会话
        // 继续 JPEG 画面 + publicSendInput，不假装 WebRTC。
        surfacePublicAlertIfNeeded()
        syncFramePolling()
        syncScreenCapture()
    }

    /// 远控会话是否进行中/申请中（独立界面与悬浮条口径）。
    public var remoteSessionLive: Bool {
        remoteState.state == "active" || remoteState.state == "requesting"
            || publicRemote.controllerState == "active"
            || ["dialing", "requesting"].contains(publicRemote.controllerState)
            || publicRemote.hostState == "active"
    }

    /// 1 秒轮询 call/remote/public 状态 + 超时看门狗 +
    /// 传输中文件状态重读。事件只是加速通道，轮询保证
    /// 来电/邀请/结束/文件完成最终一定驱动到 UI。
    func pollSessionStates() async {
        guard let engine, !sessionPolling else { return }
        sessionPolling = true
        defer { sessionPolling = false }
        if let pulled = try? await engine.callState() {
            applyCallState(pulled)
        }
        if let pulled = try? await engine.remoteState() {
            applyRemoteState(pulled)
        }
        if let pulled = try? await engine.remotePublicState() {
            applyPublicState(pulled)
        }
        await enforceSessionTimeouts(engine: engine)
    }

    private func enforceSessionTimeouts(engine: LittleLawEngine) async {
        let now = Date()
        // 呼叫 45 秒无应答：主动挂断并说明原因，不无限转圈。
        if ["outgoing", "connecting"].contains(callState.state),
           let since = callOutgoingSince,
           now.timeIntervalSince(since) > 45 {
            let name = peerName(callState.peerId ?? "")
            let label = routeInfo(peerId: callState.peerId ?? "").label
            callLocalEnd = true
            if let peerId = callState.peerId {
                _ = try? await engine.callEnd(peerId: peerId)
            }
            callState = .idle
            callOutgoingSince = nil
            callLocalEnd = false
            showNotice(
                "呼叫「\(name)」超时无应答（45 秒）：对方可能离线、未打开 LittleLaw 或没看到来电。当前连接：\(label)",
                seconds: 8)
        }
        // 协助申请 60 秒无人授权：撤回并说明，不假装还在等。
        if remoteState.state == "requesting",
           let since = remoteRequestSince,
           now.timeIntervalSince(since) > 60 {
            let name = peerName(remoteState.peerId ?? "")
            remoteLocalEnd = true
            _ = try? await engine.remoteEnd(
                peerId: remoteState.peerId ?? "")
            showNotice(
                "向「\(name)」的协助申请超时（60 秒无人授权），已撤回。对方可能离线或没看到邀请",
                seconds: 8)
            await refresh()
        }
        if ["dialing", "requesting"].contains(publicRemote.controllerState),
           let since = publicRequestSince,
           now.timeIntervalSince(since) > 60 {
            publicLocalEnd = true
            _ = try? await engine.remotePublicEnd()
            showNotice(
                "公网远控拨号超时（60 秒对方未确认），已取消。请核对设备 ID 与验证码、确认对方在线",
                seconds: 8)
            await refresh()
        }
    }

    private func surfacePairAlertIfNeeded() {
        let liveIds = Set(pendingPairRequests.map(\.requestId))
        shownPairIds.formIntersection(liveIds)
        if pairAlert == nil,
           let next = pendingPairRequests.first(where: { !shownPairIds.contains($0.requestId) }) {
            shownPairIds.insert(next.requestId)
            pairAlert = next
        }
    }

    private func surfaceRemoteAlertIfNeeded() {
        // 申请已被处理/过期时清掉残留弹窗，不让旧邀请挡屏。
        if remoteState.state != "incoming" {
            remoteAlert = nil
        }
        // 事件没赶上时靠 remote.state 回放待授权申请，弹窗不丢。
        guard remoteAlert == nil, remoteState.state == "incoming",
              let peerId = remoteState.peerId, !peerId.isEmpty else { return }
        remoteAlert = RemoteIncoming(
            peerId: peerId,
            peerName: remoteState.pendingPeerName ?? peerName(peerId),
            safetyCode: remoteState.pendingSafetyCode ?? "",
            reason: "")
    }

    // MARK: - 动作（发送/配对/附件/协助）

    /// 顶部 toast：约 4 秒自动消失；新 notice 重置计时，
    /// 不会被上一条的计时器提前关掉（按 id 核对）。
    public func showNotice(_ text: String, seconds: Double = 4) {
        let item = NoticeItem(text: text)
        notice = item
        noticeTask?.cancel()
        noticeTask = Task { [weak self] in
            try? await Task.sleep(
                nanoseconds: UInt64(max(1, seconds) * 1_000_000_000))
            guard let self, !Task.isCancelled else { return }
            if self.notice?.id == item.id {
                self.notice = nil
            }
        }
    }

    public func dismissNotice() {
        noticeTask?.cancel()
        noticeTask = nil
        notice = nil
    }

    private func failureText(_ label: String, _ error: Error) -> String {
        if let llError = error as? LlcoreError {
            return "\(label)失败：\(llError.userMessage)"
        }
        return "\(label)失败：\(error)"
    }

    /// 发文本：真落库投递。成功返回 (true, 链路说明)；
    /// 失败返回 (false, 原因)，调用方保留输入、不假装已发送。
    public func sendText(
        conversation: ConversationItem, text: String
    ) async -> (ok: Bool, message: String) {
        guard let engine else { return (false, "内核未连接，无法发送") }
        let (plain, entities) = RichText.parseMarkdown(text)
        do {
            if conversation.isGroup {
                guard let groupId = conversation.groupId, !groupId.isEmpty else {
                    return (false, "群会话缺少 groupId，无法发送")
                }
                _ = try await engine.sendGroupText(
                    groupId: groupId, text: plain, entities: entities)
                await refresh()
                return (true, "已发送给群成员（离线成员上线后补投）")
            }
            guard let peerId = conversation.peerId, !peerId.isEmpty else {
                return (false, "会话缺少对端 deviceId，无法发送")
            }
            let outcome = try await engine.sendText(
                peerId: peerId, text: plain, entities: entities)
            await refresh()
            switch outcome["linkKind"]?.stringValue {
            case "direct": return (true, "已直连发送")
            case "mailbox": return (true, "已发送（经中继）")
            default:
                let state = outcome["message"]?["sendState"]?.intValue ?? -1
                if state == 3 {
                    return (true, "对方离线，已排队，上线后自动补投")
                }
                return (true, "已发送（\(Self.sendStateText(state))）")
            }
        } catch {
            return (false, failureText("发送", error))
        }
    }

    static func sendStateText(_ state: Int) -> String {
        switch state {
        case 0: return "已送达"
        case 1: return "发送中"
        case 2: return "发送失败"
        case 3: return "已排队待投递"
        default: return "已落库"
        }
    }

    /// 读会话消息（store.listMessages）+ 打开即已读（sync.markRead）。
    public func loadMessages(
        conversation: ConversationItem
    ) async -> (messages: [ChatMessage], error: String?) {
        guard let engine else { return ([], "内核未连接，无法读取消息") }
        do {
            let messages = try await engine.listMessages(
                convId: conversation.convId, limit: 200)
            if conversation.unread > 0, !conversation.convKey.isEmpty {
                _ = try? await engine.markRead(convKey: conversation.convKey)
                await refresh()
            }
            return (messages, nil)
        } catch {
            return ([], failureText("读取消息", error))
        }
    }

    /// 发附件：文件选择器给的 URL 先拷进数据目录 staging
    /// （security-scoped 资源在选择器回调外可能失效，内核按路径读，
    /// 必须给它一个本机稳定路径），再 transfer.sendFile 真落库。
    public func sendFile(
        conversation: ConversationItem, pickedUrl: URL, caption: String,
        kind: Int? = nil, durationMs: Int64 = 0
    ) async -> (ok: Bool, message: String) {
        guard let engine else { return (false, "内核未连接，无法发送文件") }
        let staged: URL
        do {
            staged = try stagePickedFile(pickedUrl)
        } catch {
            return (false, "读取所选文件失败：\(error.localizedDescription)")
        }
        do {
            let outcome = try await engine.sendFile(
                peerId: conversation.peerId, groupId: conversation.groupId,
                path: staged.path, caption: caption,
                kind: kind, durationMs: durationMs)
            guard outcome["message"] != nil else {
                return (false, "发送 \(staged.lastPathComponent) 失败：内核未返回消息")
            }
            await refresh()
            return (true, conversation.isGroup
                ? "已发送文件给群成员（离线成员上线后拉取）"
                : "已发送文件（对方离线时上线后自动拉取）")
        } catch {
            return (false, failureText("发送 \(staged.lastPathComponent)", error))
        }
    }

    /// 发内存数据附件（相册/拍照/语音录制）：落 staging
    /// 文件后走同一条 transfer.sendFile。fileName 带扩展名
    /// 供内核识别 kind；语音传 kind=4 + durationMs。
    public func sendData(
        conversation: ConversationItem, data: Data, fileName: String,
        caption: String = "", kind: Int? = nil, durationMs: Int64 = 0
    ) async -> (ok: Bool, message: String) {
        guard engine != nil else { return (false, "内核未连接，无法发送") }
        let base = dataDirectory ?? FileManager.default.temporaryDirectory
        let staging = base.appendingPathComponent("outgoing", isDirectory: true)
        do {
            try FileManager.default.createDirectory(
                at: staging, withIntermediateDirectories: true)
            let stamp = Int64(Date().timeIntervalSince1970 * 1000)
            let target = staging.appendingPathComponent("\(stamp)-\(fileName)")
            try data.write(to: target)
            return await sendFile(
                conversation: conversation, pickedUrl: target,
                caption: caption, kind: kind, durationMs: durationMs)
        } catch {
            return (false, "保存附件失败：\(error.localizedDescription)")
        }
    }

    private func stagePickedFile(_ url: URL) throws -> URL {
        let scoped = url.startAccessingSecurityScopedResource()
        defer { if scoped { url.stopAccessingSecurityScopedResource() } }
        let base = dataDirectory ?? FileManager.default.temporaryDirectory
        let staging = base.appendingPathComponent("outgoing", isDirectory: true)
        try FileManager.default.createDirectory(
            at: staging, withIntermediateDirectories: true)
        // 同名加时间戳防覆盖正在传输的同名文件。
        let stamp = Int64(Date().timeIntervalSince1970 * 1000)
        let target = staging.appendingPathComponent(
            "\(stamp)-\(url.lastPathComponent)")
        try FileManager.default.copyItem(at: url, to: target)
        return target
    }

    /// 向发现到的未配对设备发起配对（pairing.requestPair 异步，
    /// 结果经 pairCompleted 事件 + 横幅回报）。
    public func requestPair(device: DiscoveredDevice) async {
        guard let engine else {
            showNotice("内核未连接，无法发起配对")
            return
        }
        do {
            _ = try await engine.requestPair(deviceId: device.deviceId)
            pairingInFlight.insert(device.deviceId)
            showNotice("已向「\(device.displayName)」发起配对，等对方确认安全码")
        } catch {
            showNotice(failureText("发起配对", error))
        }
    }

    /// 取消进行中的主动配对（pairing.cancelOutgoingRequest）。
    public func cancelPairRequest(device: DiscoveredDevice) async {
        guard let engine else { return }
        do {
            try await engine.cancelPairRequest(
                targetDeviceId: device.deviceId)
            pairingInFlight.remove(device.deviceId)
            showNotice("已取消向「\(device.displayName)」的配对请求")
        } catch {
            showNotice(failureText("取消配对请求", error))
        }
    }

    /// 立即建连/主动断开（engine.ensureSession/forceDisconnect）。
    public func ensureSession(peer: Peer) async {
        guard let engine else {
            showNotice("内核未连接")
            return
        }
        do {
            try await engine.ensureSession(peerId: peer.deviceId)
            showNotice("正在连接「\(peer.displayName)」，排队消息将补投")
            Task {
                try? await Task.sleep(nanoseconds: 1_500_000_000)
                await self.refresh()
            }
        } catch {
            showNotice(failureText("立即连接", error))
        }
    }

    public func forceDisconnect(peer: Peer) async {
        guard let engine else {
            showNotice("内核未连接")
            return
        }
        do {
            try await engine.forceDisconnect(peerId: peer.deviceId)
            await refresh()
            showNotice("已断开与「\(peer.displayName)」的直连（未解绑）")
        } catch {
            showNotice(failureText("断开连接", error))
        }
    }

    /// 接受/拒绝配对请求（弹窗与协助页待确认卡共用）。
    public func respondPair(request: PendingPairRequest, accept: Bool) async {
        guard let engine else {
            showNotice("内核未连接，无法回应配对请求")
            return
        }
        do {
            _ = try await engine.respondPair(
                requestId: request.requestId, accept: accept)
            if pairAlert?.requestId == request.requestId { pairAlert = nil }
            await refresh()
            showNotice(accept
                ? "已确认配对，正在建立加密连接"
                : "已拒绝本次配对请求")
        } catch {
            showNotice(failureText(accept ? "确认配对" : "拒绝配对", error))
        }
    }

    /// 解除配对（pairing.unpairLocal 异步，完成经 unpairCompleted）。
    public func unpair(peer: Peer) async {
        guard let engine else {
            showNotice("内核未连接，无法解除配对")
            return
        }
        do {
            _ = try await engine.unpairLocal(deviceId: peer.deviceId)
            showNotice("正在解除与「\(peer.displayName)」的配对并通知对方")
        } catch {
            showNotice(failureText("解除配对", error))
        }
    }

    // MARK: - 扫码/引导码配对（OOB）

    /// 本机局域网 IPv4 地址（getifaddrs 枚举，非回环/非链路
    /// 本地）。组装引导包 addresses 供对方直连回传应答；
    /// 取不到返回空，靠中转回传兜底，不编地址。
    public static func localIPv4Addresses() -> [String] {
        var addresses: [String] = []
        var interfaces: UnsafeMutablePointer<ifaddrs>?
        guard getifaddrs(&interfaces) == 0, let first = interfaces else {
            return addresses
        }
        defer { freeifaddrs(interfaces) }
        var cursor: UnsafeMutablePointer<ifaddrs>? = first
        while let current = cursor {
            let entry = current.pointee
            cursor = entry.ifa_next
            guard let addr = entry.ifa_addr,
                  addr.pointee.sa_family == sa_family_t(AF_INET) else {
                continue
            }
            let flags = Int32(entry.ifa_flags)
            guard flags & IFF_UP != 0, flags & IFF_LOOPBACK == 0 else {
                continue
            }
            var host = [CChar](repeating: 0, count: Int(NI_MAXHOST))
            let result = getnameinfo(
                addr, socklen_t(addr.pointee.sa_len),
                &host, socklen_t(host.count),
                nil, 0, NI_NUMERICHOST)
            guard result == 0 else { continue }
            let ip = String(cString: host)
            if !ip.isEmpty, !ip.hasPrefix("169.254."),
               !addresses.contains(ip) {
                addresses.append(ip)
            }
        }
        return addresses
    }

    /// 组装本机 OOB 引导包（offer 或 answer）。
    /// 无 WebRTC SDP：addresses（局域网直连回传）+
    /// rendezvousUrl（中转回传）即完整回传路径，与 Dart
    /// 纯局域网引导包口径一致。
    private func makeOobBlob(
        engine: LittleLawEngine, type: String, token: String
    ) async throws -> String {
        let info = try await engine.myInfo()
        let port = info["port"]?.intValue ?? TransportSettings.defaultGrpcPort
        let addresses = Self.localIPv4Addresses().map { "\($0):\(port)" }
        let relay = transportSettings.normalizedRendezvousUrl
        let apiJson: [String: JSONValue] = [
            "type": .string(type),
            "deviceId": .string(info["deviceId"]?.stringValue ?? ""),
            "deviceName": .string(info["deviceName"]?.stringValue ?? ""),
            "platform": .string(info["platform"]?.stringValue ?? ""),
            "fingerprint": .string(info["certFingerprint"]?.stringValue ?? ""),
            "deviceModel": .string(info["deviceModel"]?.stringValue ?? ""),
            "certDer": .string(info["certDerBase64"]?.stringValue ?? ""),
            "token": .string(token),
            "sdp": .null,
            "candidates": .array([]),
            "rendezvousUrl": relay.isEmpty ? .null : .string(relay),
            "addresses": .array(addresses.map { .string($0) }),
            "createdAtMs": .number(Double(Int64(Date().timeIntervalSince1970 * 1000))),
        ]
        return try LittleLawEngine.oobEncode(apiJson: apiJson)
    }

    /// 生成本机配对二维码引导码（beginRemoteOffer + myInfo
    /// 组装 offer）。10 分钟有效；重复生成会使上一份失效
    /// （内核只保留进行中的一份邀请）。
    public func makeOfferBlob() async throws -> String {
        guard let engine else {
            throw LlcoreError.engineClosed
        }
        let token = try await engine.beginRemoteOffer()
        return try await makeOobBlob(engine: engine, type: "offer", token: token)
    }

    /// 生成本机局域网配对二维码（LLT1.）：同一局域网扫码
    /// 直连配对，不走中转；2 分钟有效、只能用一次，重复
    /// 生成使上一份失效。地址传壳枚举的局域网 IP，端口
    /// 由内核补实际 gRPC 端口（缺省 47520）。
    /// 返回 (code, addresses) 供界面展示与标注。
    public func makeLanPairCode() async throws -> (code: String, addresses: [String]) {
        guard let engine else {
            throw LlcoreError.engineClosed
        }
        let outcome = try await engine.makeLanPairCode(
            addresses: Self.localIPv4Addresses())
        let addresses = (outcome["addresses"]?.arrayValue ?? [])
            .compactMap { $0.stringValue }
        return (outcome["code"]?.stringValue ?? "", addresses)
    }

    /// 撤销局域网配对码（关弹层/取消时调用，已展示码失效）。
    public func revokeLanPairCode() {
        guard let engine else { return }
        Task { _ = try? await engine.revokeLanPairCode() }
    }

    /// 处理扫到/粘贴的配对码：LLT1. 局域网码直连配对；
    /// LLB. 远程引导码按 type 分发入账。
    /// - offer：acceptRemoteOffer 入账 -> 组 answer ->
    ///   优先经中转推回（对方声明的中转与本机配置一致且
    ///   已连接时），否则直连回传其 addresses；自动回传
    ///   未确认成功时返回 answerBlob 供界面展示应答码兜底。
    /// - answer：acceptRemoteAnswer 入账（令牌回显校验）。
    /// 失败抛错带详细原因，界面内联展示，不关弹层。
    public func acceptScannedBlob(_ text: String) async throws -> ScanPairOutcome {
        guard let engine else {
            throw LlcoreError.engineClosed
        }
        // base45 字母表含空格，只剥换行类空白，不 trim 空格。
        let blob = text
            .replacingOccurrences(of: "\r", with: "")
            .replacingOccurrences(of: "\n", with: "")
            .replacingOccurrences(of: "\t", with: "")
        guard !blob.isEmpty else {
            throw LlcoreError.invalidFormat
        }
        // 局域网码（LLT1.）与远程引导码（LLB.）自动识别：
        // 局域网码直连对方 gRPC 配对，不经中转、无应答码。
        if blob.hasPrefix("LLT1.") {
            let outcome = try await engine.acceptLanPairCode(code: blob)
            await refresh()
            let peerName = outcome["peerInfo"]?["deviceName"]?.stringValue
                ?? "对方设备"
            let message = "已通过局域网与「\(peerName)」配对成功（直连，未走中转）"
            showNotice(message)
            return ScanPairOutcome(message: message, answerBlob: nil)
        }
        let decoded = try LittleLawEngine.oobDecode(blob: blob)
        let type = decoded["type"]?.stringValue ?? ""
        let peerName = decoded["deviceName"]?.stringValue ?? "对方设备"
        switch type {
        case "answer":
            _ = try await engine.acceptRemoteAnswer(blob: blob)
            await refresh()
            let message = "已与「\(peerName)」配对成功"
            showNotice(message)
            return ScanPairOutcome(message: message, answerBlob: nil)
        case "offer":
            _ = try await engine.acceptRemoteOffer(blob: blob)
            await refresh()
            let token = decoded["token"]?.stringValue ?? ""
            let answer = try await makeOobBlob(
                engine: engine, type: "answer", token: token)
            // 1) 中转回传：对方声明的中转与本机一致且已连接。
            let offerRelay = decoded["rendezvousUrl"]?.stringValue ?? ""
            let myRelay = transportSettings.normalizedRendezvousUrl
            if !offerRelay.isEmpty, offerRelay == myRelay,
               transportStatus.rendezvousConnected,
               let peerId = decoded["deviceId"]?.stringValue {
                do {
                    try await engine.sendPairAnswer(to: peerId, blob: answer)
                    let message = "已与「\(peerName)」配对，应答已通过中转回传"
                    showNotice(message)
                    return ScanPairOutcome(message: message, answerBlob: nil)
                } catch {
                    // 中转回传失败继续直连/人工，不吞原因：
                    // 最终文案会说明需对方扫应答码。
                }
            }
            // 2) 直连回传对方 addresses（异步，结果经
            // answerDeliveryResult 事件回报）；同时返回
            // 应答码兜底展示，不等拨号结果堵界面。
            let fingerprint = decoded["fingerprint"]?.stringValue ?? ""
            var directAttempts = 0
            for address in decoded["addresses"]?.arrayValue ?? [] {
                guard let text = address.stringValue,
                      let split = text.lastIndex(of: ":"),
                      let port = Int(text[text.index(after: split)...]) else {
                    continue
                }
                let host = String(text[..<split])
                if (try? await engine.deliverAnswerAt(
                    host: host, port: port,
                    answerBlob: answer, fingerprint: fingerprint)) != nil {
                    directAttempts += 1
                }
            }
            let message = directAttempts > 0
                ? "已与「\(peerName)」配对，正在自动回传应答；若对方未收到，让对方扫下面的应答码"
                : "已与「\(peerName)」配对，请让对方扫下面的应答码完成双向配对"
            showNotice(message)
            return ScanPairOutcome(message: message, answerBlob: answer)
        default:
            throw LlcoreError.malformedResult(
                "引导码类型未知（type=\(type.isEmpty ? "空" : type)），请确认扫的是 LittleLaw 配对码")
        }
    }

    /// 手动 IP 配对（发现不到时的兜底）：先单播探测触发
    /// 对方回执，再按 host:port 直连发起配对，对方弹窗
    /// 核对安全码后完成。结果经 pairCompleted 事件回报。
    public func requestPairAt(host: String, port: Int) async {
        guard let engine else {
            showNotice("内核未连接，无法发起配对")
            return
        }
        let trimmed = host.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, (1...65535).contains(port) else {
            showNotice("请输入对方的局域网 IP 和端口（默认 47520）")
            return
        }
        _ = try? await engine.probeDevice(host: trimmed)
        do {
            _ = try await engine.requestPairAt(host: trimmed, port: port)
            showNotice("已向 \(trimmed):\(port) 发起配对，等对方确认安全码")
        } catch {
            showNotice(failureText("手动 IP 配对", error)
                + "。请确认对方 LittleLaw 已打开、IP/端口正确、同一网络")
        }
    }

    /// 重新扫描局域网发现（engine.rescanDiscovery）。
    public func rescanDiscovery() async {
        guard let engine else {
            showNotice("内核未连接，无法发现设备")
            return
        }
        do {
            _ = try await engine.rescanDiscovery()
            showNotice("正在局域网发现设备（约需数秒），出现后点「配对」；扫不到可用扫码或手动 IP")
            // 发现结果经 deviceDiscovered 事件驱动刷新；稍后兜底拉一次。
            Task {
                try? await Task.sleep(nanoseconds: 1_500_000_000)
                await self.refresh()
            }
        } catch {
            showNotice(failureText("重新发现", error))
        }
    }

    /// 把本机剪贴板文本同步到对端（sync.sendClipboard）。
    public func sendClipboard(peer: Peer) async {
        guard let engine else {
            showNotice("内核未连接，无法同步剪贴板")
            return
        }
        #if os(iOS)
        let text = UIPasteboard.general.string ?? ""
        #elseif os(macOS)
        let text = NSPasteboard.general.string(forType: .string) ?? ""
        #else
        let text = ""
        #endif
        guard !text.isEmpty else {
            showNotice("本机剪贴板没有文本，未同步")
            return
        }
        do {
            _ = try await engine.sendClipboard(peerId: peer.deviceId, text: text)
            recordClipboard(text: text, peerName: peer.displayName, outgoing: true)
            showNotice("剪贴板已同步到「\(peer.displayName)」")
        } catch {
            showNotice(failureText("同步剪贴板", error))
        }
    }

    // MARK: - 消息动作 / 群 / 文件 / 搜索

    public func react(
        conversation: ConversationItem, message: ChatMessage, emoji: String
    ) async {
        guard let engine else {
            showNotice("内核未连接，无法发送反应")
            return
        }
        do {
            try await engine.setReaction(
                convKey: conversation.convKey, msgId: message.msgId, emoji: emoji)
            await refresh()
        } catch {
            showNotice(failureText("发送反应", error))
        }
    }

    public func editMessage(message: ChatMessage, newText: String) async -> Bool {
        guard let engine else {
            showNotice("内核未连接，无法编辑")
            return false
        }
        let (plain, entities) = RichText.parseMarkdown(newText)
        do {
            try await engine.editMessage(
                msgId: message.msgId, text: plain, entities: entities)
            await refresh()
            showNotice("已编辑")
            return true
        } catch {
            showNotice(failureText("编辑消息", error))
            return false
        }
    }

    public func deleteMessage(
        conversation: ConversationItem, message: ChatMessage
    ) async {
        guard let engine else {
            showNotice("内核未连接，无法删除")
            return
        }
        do {
            try await engine.deleteMessages(
                peerId: conversation.peerId, groupId: conversation.groupId,
                msgIds: [message.msgId])
            await refresh()
            showNotice("已删除（同步给对方）")
        } catch {
            showNotice(failureText("删除消息", error))
        }
    }

    public func resend(message: ChatMessage) async {
        guard let engine else {
            showNotice("内核未连接，无法重发")
            return
        }
        do {
            try await engine.resendMessage(msgId: message.msgId)
            await refresh()
            showNotice("已重新排队投递")
        } catch {
            showNotice(failureText("重发", error))
        }
    }

    public func searchMessages(query: String) async -> [ChatMessage] {
        guard let engine else { return [] }
        let trimmed = query.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return [] }
        do {
            return try await engine.searchMessages(query: trimmed)
        } catch {
            showNotice(failureText("搜索", error))
            return []
        }
    }

    /// 会话定位：由消息 convId 找会话项（搜索/收藏跳转用）。
    public func conversation(forConvId convId: String) -> ConversationItem? {
        conversations.first { $0.convId == convId }
    }

    public func createGroup(name: String, memberIds: [String]) async -> Bool {
        guard let engine else {
            showNotice("内核未连接，无法建群")
            return false
        }
        do {
            _ = try await engine.createGroup(name: name, memberIds: memberIds)
            await refresh()
            showNotice("群「\(name)」已创建")
            return true
        } catch {
            showNotice(failureText("建群", error))
            return false
        }
    }

    public func renameGroup(group: GroupInfo, name: String) async {
        guard let engine else { return }
        do {
            try await engine.renameGroup(groupId: group.id, name: name)
            await refresh()
            showNotice("群名已改为「\(name)」")
        } catch {
            showNotice(failureText("改群名", error))
        }
    }

    public func leaveGroup(group: GroupInfo) async {
        guard let engine else { return }
        do {
            try await engine.leaveGroup(groupId: group.id)
            await refresh()
            showNotice("已退出群「\(group.name)」")
        } catch {
            showNotice(failureText("退群", error))
        }
    }

    public func dissolveGroup(group: GroupInfo) async {
        guard let engine else { return }
        do {
            try await engine.dissolveGroup(groupId: group.id)
            await refresh()
            showNotice("群「\(group.name)」已解散")
        } catch {
            showNotice(failureText("解散群", error))
        }
    }

    /// 手动接收/重试文件（transfer.receiveFile）。
    public func receiveFile(message: ChatMessage) async {
        guard let engine else {
            showNotice("内核未连接，无法接收文件")
            return
        }
        do {
            try await engine.receiveFile(
                peerId: message.senderId, msgId: message.msgId)
            showNotice("正在接收 \(message.fileName ?? "文件")")
        } catch {
            showNotice(failureText("接收文件", error))
        }
    }

    public func cancelReceive(message: ChatMessage) async {
        guard let engine, let fileId = message.fileId else { return }
        do {
            try await engine.cancelReceive(fileId: fileId)
            await refresh()
            showNotice("已取消接收")
        } catch {
            showNotice(failureText("取消接收", error))
        }
    }

    /// 解密导出保险库文件：.llenc 经内核解密为明文原格式
    /// 原名，落 <dataDir>/exports/<原名>（同名加 (1)/(2)…），
    /// 返回可直接打开/分享的 URL；失败给详细原因不假装成功。
    /// 明文文件直接返回原文件 URL（无需导出）。
    public func decryptExport(message: ChatMessage) async -> URL? {
        guard let path = message.filePath, !path.isEmpty,
              FileManager.default.fileExists(atPath: path) else {
            showNotice("解密导出失败：文件本体不在本机，先接收完成再导出")
            return nil
        }
        if !message.isEncryptedAtRest {
            return URL(fileURLWithPath: path)
        }
        guard let engine else {
            showNotice("解密导出失败：内核未连接")
            return nil
        }
        do {
            let dest = try claimExportUrl(fileName: message.displayFileName)
            let exported = try await engine.decryptExport(
                path: path, destPath: dest.path)
            showNotice("已解密导出 \(URL(fileURLWithPath: exported).lastPathComponent)，可直接打开/分享")
            return URL(fileURLWithPath: exported)
        } catch {
            showNotice(failureText("解密导出", error))
            return nil
        }
    }

    /// exports 目录里领取不冲突的原名路径（name.ext ->
    /// name (1).ext …），导出文件保持原名原扩展名。
    private func claimExportUrl(fileName: String) throws -> URL {
        let base = dataDirectory ?? FileManager.default.temporaryDirectory
        let exports = base.appendingPathComponent("exports", isDirectory: true)
        try FileManager.default.createDirectory(
            at: exports, withIntermediateDirectories: true)
        let safeName = fileName
            .replacingOccurrences(of: "/", with: "_")
            .replacingOccurrences(of: ":", with: "_")
        let name = safeName.isEmpty ? "文件" : safeName
        var candidate = exports.appendingPathComponent(name)
        if !FileManager.default.fileExists(atPath: candidate.path) {
            return candidate
        }
        let stem = (name as NSString).deletingPathExtension
        let ext = (name as NSString).pathExtension
        for index in 1...999 {
            let renamed = ext.isEmpty
                ? "\(stem) (\(index))" : "\(stem) (\(index)).\(ext)"
            candidate = exports.appendingPathComponent(renamed)
            if !FileManager.default.fileExists(atPath: candidate.path) {
                return candidate
            }
        }
        return exports.appendingPathComponent(
            "\(Int64(Date().timeIntervalSince1970 * 1000))-\(name)")
    }

    /// 一键把已有保险库 .llenc 全部解密迁移为明文原名
    /// （transfer.vaultMigrate，保留密文原件不删）。
    public func migrateVaultFiles() async {
        guard let engine else {
            showNotice("迁移失败：内核未连接")
            return
        }
        do {
            let result = try await engine.vaultMigrate()
            await refresh()
            if result.migrated == 0 && result.failed == 0 {
                showNotice("没有需要迁移的加密文件，接收文件已是明文")
            } else if result.failed == 0 {
                showNotice("已把 \(result.migrated) 个加密文件解密为明文原名，可直接打开/分享")
            } else {
                showNotice("已迁移 \(result.migrated) 个，\(result.failed) 个失败（本体缺失或解密认证失败），可在文件详情逐个解密导出")
            }
        } catch {
            showNotice(failureText("迁移加密文件", error))
        }
    }

    /// 转发消息到其他会话/设备（sync.forwardMessage）：
    /// 文本保原文与富文本标注；文件/图片/视频/语音以明文
    /// 原格式原名重发，保险库 .llenc 内核先解密再发，
    /// 绝不把密文转发给对方。
    public func forward(
        message: ChatMessage, to target: ConversationItem
    ) async -> (ok: Bool, message: String) {
        guard let engine else { return (false, "内核未连接，无法转发") }
        if message.isSystem {
            return (false, "系统消息不能转发")
        }
        if message.isFileLike {
            guard let path = message.filePath, !path.isEmpty,
                  FileManager.default.fileExists(atPath: path),
                  (message.fileState ?? 0) == 3 || message.senderId == myId
            else {
                return (false, "文件本体不在本机或未接收完成，先接收完成再转发")
            }
        } else if (message.text ?? "").isEmpty {
            return (false, "这条消息没有可转发的文本")
        }
        do {
            let outcome = try await engine.forwardMessage(
                msgId: message.msgId,
                peerId: target.peerId, groupId: target.groupId)
            guard outcome["message"] != nil else {
                return (false, "转发失败：内核未返回消息")
            }
            await refresh()
            return (true, message.isFileLike
                ? "已转发 \(message.displayFileName) 到「\(target.name)」"
                : "已转发到「\(target.name)」")
        } catch {
            return (false, failureText("转发", error))
        }
    }

    // MARK: - 协助（remote.* 信令；画面媒体未接，不放假画面）

    private func appendRemoteLog(_ text: String) {
        let formatter = DateFormatter()
        formatter.dateFormat = "HH:mm:ss"
        remoteLog.append("\(formatter.string(from: Date()))  \(text)")
        if remoteLog.count > 50 {
            remoteLog.removeFirst(remoteLog.count - 50)
        }
    }

    /// 邀请控制（本机被控）：分享我的屏幕，邀请对方操作。
    /// 内核 remote 信令只有主控->被控的 remote.request，
    /// 没有反向邀请消息，所以邀请分两步走现有通道：
    /// 1) remote.configure 上报本机能力与被协助权限上限
    ///    （本机被控授权准备，授权弹窗时按此收紧）；
    /// 2) 给对方发一条邀请消息，写清请对方在设备详情/
    ///    协助页点「请求控制」，对方的 remote.request
    ///    到达后本机弹授权窗、点允许才真正开始共享。
    /// 邀请本身不共享屏幕、不绕过本机授权。
    public func remoteInvite(peer: Peer) async {
        guard let engine else {
            showNotice("内核未连接，无法发出邀请")
            return
        }
        if remoteState.state != "idle" {
            showNotice("已有协助会话进行中，先断开再邀请")
            return
        }
        if let waiting = remoteInvitePeer {
            showNotice(
                "已邀请 \(waiting.displayName) 控制本机，等待对方发起；先取消等待再邀请其他设备")
            return
        }
        await configureRemote()
        #if os(iOS)
        let capabilityNote =
            "本机是 iPhone/iPad，iOS 只允许共享屏幕看屏指导、不能远程注入操作"
        #else
        let capabilityNote = permInput
            ? "我已开启「允许对方操作」，授权后你可操作我的鼠标与键盘"
            : "我当前只开启了查看权限（操作权限未开），授权后你只能看我的屏幕"
        #endif
        let text = "【远程协助邀请】我邀请你控制我的屏幕（分享我的屏幕，邀请对方操作）。"
            + "请打开 LittleLaw，在「设备」里点我的设备 ->「请求控制」"
            + "（或协助页的「请求控制：请求操作对方屏幕」），"
            + "我会在这边点「允许」授权后才开始共享。\(capabilityNote)。"
        appendRemoteLog(
            "邀请 \(peer.displayName) 控制本机（\(linkText(peerId: peer.deviceId))）")
        do {
            let outcome = try await engine.sendText(
                peerId: peer.deviceId, text: text)
            remoteInvitePeer = peer
            await refresh()
            let queued = outcome["message"]?["sendState"]?.intValue == 3
            appendRemoteLog(queued
                ? "邀请消息已排队（对方离线，上线后补投），等待对方发起请求控制"
                : "邀请已发出，等待对方发起请求控制；对方发起后本机弹授权窗")
            showNotice(queued
                ? "邀请已排队：对方离线，上线收到后点「请求控制」，你再点允许授权"
                : "已邀请 \(peer.displayName) 控制本机：对方点「请求控制」后，你再点允许授权",
                seconds: 6)
        } catch {
            appendRemoteLog(failureText("邀请控制", error) + "；邀请未发出")
            await refresh()
            showNotice(failureText("邀请未发出", error))
        }
    }

    /// 取消等待邀请（邀请消息已发出的无法撤回，如实说明；
    /// 对方之后若仍发起请求控制，本机授权窗照常可拒绝）。
    public func cancelRemoteInvite() {
        guard let waiting = remoteInvitePeer else { return }
        remoteInvitePeer = nil
        appendRemoteLog("已取消等待 \(waiting.displayName) 的邀请（已发出的邀请消息无法撤回）")
        showNotice("已取消等待邀请；已发出的邀请消息无法撤回，对方发起时你可拒绝")
    }

    /// 请求控制（本机主控）：请求操作对方屏幕，向对方发
    /// 协助申请（remote.request），对方授权后才建立会话。
    /// transportRouted=false 表示中转未连、信令排队，
    /// 如实标注，不假装已发出。
    public func remoteRequest(peer: Peer, unattendedPassword: String = "") async {
        guard let engine else {
            showNotice("内核未连接，无法申请协助")
            return
        }
        if remoteState.state != "idle" {
            showNotice("已有协助会话进行中，先断开再申请")
            return
        }
        if let waiting = remoteInvitePeer {
            showNotice(
                "正在等待 \(waiting.displayName) 接受邀请控制本机，先取消等待再请求控制对方")
            return
        }
        remoteInputLogged = false
        appendRemoteLog("向 \(peer.displayName) 发起协助申请（\(linkText(peerId: peer.deviceId))）")
        do {
            let outcome = try await engine.remoteRequest(
                peerId: peer.deviceId, permissions: permissions,
                unattendedPassword: unattendedPassword)
            let routed = outcome["transportRouted"]?.boolValue ?? true
            let queued = outcome["queuedSignals"]?.intValue ?? 0
            appendRemoteLog(routed
                ? "申请已发出，等待对方授权"
                : "中转未连接，申请信令已排队（\(queued) 条），连上后自动发出")
            remoteSessionPresented = true
            await refresh()
            showNotice(routed
                ? "已向 \(peer.displayName) 发出协助申请，等待对方授权"
                : "协助申请已排队：中转未连接，连上后自动发出（对方现在收不到邀请）",
                seconds: routed ? 4 : 7)
        } catch {
            appendRemoteLog(failureText("协助申请", error) + "；信令未发出")
            await refresh()
            showNotice(failureText("协助申请未发出", error))
        }
    }

    /// 授权/拒绝协助申请（弹窗与协助页共用）。
    public func remoteRespond(peerId: String, accept: Bool) async {
        guard let engine else {
            showNotice("内核未连接，无法回应协助申请")
            return
        }
        if !accept { remoteLocalEnd = true }
        do {
            if accept {
                // 弹窗里勾选的权限同步为本机上限再授权，
                // 内核按交集收紧，不给超出勾选的权限。
                await configureRemote()
            }
            _ = try await engine.remoteRespond(
                peerId: peerId, accept: accept, permissions: permissions)
            remoteAlert = nil
            appendRemoteLog(accept
                ? "已接受 \(peerName(peerId)) 的协助请求"
                : "已拒绝 \(peerName(peerId)) 的协助请求")
            await refresh()
        } catch {
            appendRemoteLog(failureText(accept ? "接受协助" : "拒绝协助", error))
            showNotice(failureText("授权回应未发出", error))
        }
    }

    /// 断开/取消协助（remote.end 幂等；本地状态以 remote.state 为准）。
    public func remoteEnd() async {
        guard let engine else { return }
        remoteLocalEnd = true
        let peerId = remoteState.peerId ?? remoteAlert?.peerId ?? ""
        do {
            _ = try await engine.remoteEnd(peerId: peerId)
            appendRemoteLog("已断开协助会话")
        } catch {
            appendRemoteLog(failureText("断开信令", error) + "（本地状态以内核为准）")
        }
        remoteAlert = nil
        remoteSessionPresented = false
        webRtc.teardownRemote(sendBye: true)
        await refresh()
        showNotice("协助会话已结束")
    }

    // MARK: - 公网远控（remote.public*）

    private func surfacePublicAlertIfNeeded() {
        if publicRemote.hostState != "incoming" {
            publicAlert = nil
        }
        guard publicAlert == nil, publicRemote.hostState == "incoming" else {
            return
        }
        publicAlert = RemoteIncoming(
            peerId: "",
            peerName: publicRemote.pendingPeerName ?? "未配对设备",
            safetyCode: publicRemote.pendingSafetyCode ?? "",
            reason: "")
    }

    /// 开启公网远控被控（发码 + 别名注册）。验证码只在
    /// 本机展示，关闭/过期后清掉，不落盘。
    public func publicEnable() async {
        guard let engine else {
            showNotice("内核未连接，无法开启公网远控")
            return
        }
        do {
            let outcome = try await engine.remotePublicEnable(
                requireClickConfirm: publicRemote.requireClickConfirm,
                permissions: permissions)
            publicCode = outcome["code"]?.stringValue
            appendRemoteLog("公网远控已开启，等待对方拨入")
            await refresh()
            showNotice("公网远控已开启，把设备 ID 与验证码告诉对方")
        } catch {
            showNotice(failureText("开启公网远控", error))
        }
    }

    public func publicDisable() async {
        guard let engine else { return }
        do {
            _ = try await engine.remotePublicDisable()
            publicCode = nil
            publicAlert = nil
            appendRemoteLog("公网远控已关闭，验证码已撤销")
            await refresh()
            showNotice("公网远控已关闭")
        } catch {
            showNotice(failureText("关闭公网远控", error))
        }
    }

    public func publicIssueCode() async {
        guard let engine else { return }
        do {
            let outcome = try await engine.remotePublicIssueCode()
            publicCode = outcome["code"]?.stringValue
            await refresh()
            showNotice("验证码已刷新，旧码立即失效")
        } catch {
            showNotice(failureText("刷新验证码", error))
        }
    }

    public func publicSetClickConfirm(_ require: Bool) async {
        guard let engine else { return }
        do {
            try await engine.remotePublicSetClickConfirm(require)
            await refresh()
            if !require {
                showNotice("已关闭点按确认：仅凭验证码即可连入，请保管好验证码")
            }
        } catch {
            showNotice(failureText("切换点按确认", error))
        }
    }

    /// 拨号公网远控（9 位 ID + 验证码）。
    public func publicRequest(deviceId: String, code: String) async {
        guard let engine else {
            showNotice("内核未连接，无法拨号")
            return
        }
        let target = deviceId.trimmingCharacters(in: .whitespacesAndNewlines)
        let trimmedCode = code.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !target.isEmpty, !trimmedCode.isEmpty else {
            showNotice("请输入对方 9 位设备 ID 与验证码")
            return
        }
        do {
            _ = try await engine.remotePublicRequest(
                deviceId: target, code: trimmedCode,
                permissions: permissions)
            appendRemoteLog("已拨号公网远控 \(target)，等待对方确认")
            publicLocalEnd = false
            publicRequestSince = Date()
            remoteSessionPresented = true
            await refresh()
            showNotice("已发出拨号，等待对方确认")
        } catch {
            appendRemoteLog(failureText("公网远控拨号", error))
            showNotice(failureText("拨号未发出", error))
        }
    }

    public func publicRespond(accept: Bool) async {
        guard let engine else { return }
        if accept {
            await configureRemote()
        }
        do {
            _ = try await engine.remotePublicRespond(
                accept: accept, permissions: permissions)
            publicAlert = nil
            appendRemoteLog(accept ? "已接受公网远控请求" : "已拒绝公网远控请求")
            await refresh()
        } catch {
            showNotice(failureText("公网远控授权回应未发出", error))
        }
    }

    public func publicEnd() async {
        guard let engine else { return }
        publicLocalEnd = true
        do {
            _ = try await engine.remotePublicEnd()
            appendRemoteLog("公网远控会话已断开")
        } catch {
            appendRemoteLog(failureText("断开公网远控", error))
        }
        remoteSessionPresented = false
        await refresh()
        showNotice("公网远控会话已结束")
    }

    /// 拉公网远控审计记录（协助记录区展示）。
    public func loadPublicAudit() async {
        guard let engine else { return }
        do {
            let entries = try await engine.remotePublicAudit()
            publicAudit = entries.map { entry in
                let type = entry["type"]?.stringValue ?? "事件"
                let at = entry["atMs"]?.intValue.map { Int64($0) }
                let verdict = entry["verdict"]?.stringValue ?? ""
                return "\(Format.timeMs(at))  \(Self.auditText(type))"
                    + (verdict.isEmpty ? "" : "（\(verdict)）")
            }
        } catch {
            // 审计拉取失败不打断协助页，日志里留痕。
            appendRemoteLog(failureText("拉取协助审计", error))
        }
    }

    private static func auditText(_ type: String) -> String {
        switch type {
        case "codeIssued": return "发放验证码"
        case "attemptRejected": return "拨入尝试被拒绝"
        case "rateLimited": return "拨入限速"
        case "sessionAccepted": return "会话建立"
        case "sessionEnded": return "会话结束"
        default: return type
        }
    }

    // MARK: - 远控画面帧（约定 remote.frameLatest）+ 主控输入

    /// 会话 active 时轮询画面帧；非 active 停轮询清帧。
    /// 内核帧管线未上线时调用报错：标注原因并降频重试
    /// （5 秒），不刷屏、不放假画面。
    private func syncFramePolling() {
        remoteHostLiveFlag.value = webRtc.isRemoteHostLive
        // WebRTC 硬解帧已在走：停 JPEG 轮询但保留画面；
        // 回退时 onRemoteLiveChanged 会再调本函数恢复轮询。
        if webRtc.isRemoteControllerLive {
            stopFramePolling(clearImage: false)
            remoteFrameNote = nil
            return
        }
        let activePeer: String?
        if remoteState.state == "active", remoteState.role == "controller" {
            activePeer = remoteState.peerId
        } else if publicRemote.controllerState == "active" {
            activePeer = publicRemote.controllerTarget
        } else {
            activePeer = nil
        }
        guard let peerId = activePeer, !peerId.isEmpty else {
            stopFramePolling()
            return
        }
        guard framePeerId != peerId else { return }
        stopFramePolling()
        framePeerId = peerId
        frameTask = Task { [weak self] in
            var failures = 0
            var lastSeenAtMs: Int64?
            var lastNewFrameAt = Date()
            while !Task.isCancelled {
                guard let self, let engine = self.engine else { return }
                do {
                    if let frame = try await engine.remoteFrameLatest(
                        peerId: peerId) {
                        if frame.atMs == nil
                            || frame.atMs != lastSeenAtMs {
                            lastSeenAtMs = frame.atMs
                            lastNewFrameAt = Date()
                        }
                        await self.ingestRemoteFrame(frame)
                    }
                    // 长时间无新帧给主控可执行诊断，而不是
                    // 只显示「等待帧」：最常见是被控拒绝了
                    // 系统录制授权或切了后台，主控这边
                    // 无法直接得知，只能提示去核对被控界面。
                    if Date().timeIntervalSince(lastNewFrameAt) > 8 {
                        let hint = self.remoteFrameImage == nil
                            ? "等待对方画面帧已超过 8 秒：请让对方确认已在系统录制弹窗点「允许」、LittleLaw 在前台，且被控界面显示正在共享；若对方拒绝过授权，可在被控界面点「重新授权并开始共享」"
                            : "对方画面已暂停（8 秒无新帧）：对方可能切到后台/锁屏或停止共享，回前台后自动恢复"
                        if self.remoteFrameNote != hint {
                            self.remoteFrameNote = hint
                        }
                    }
                    failures = 0
                    // 轮询间隔跟随所选帧率（15fps->66ms），
                    // 下限 50ms 防引擎串行队列被帧请求占满、
                    // 饿死信令与输入。
                    let fps = max(5, min(30, self.remoteMediaFps))
                    let intervalMs = max(50, 1000 / fps)
                    try? await Task.sleep(
                        nanoseconds: UInt64(intervalMs) * 1_000_000)
                } catch {
                    failures += 1
                    if failures == 1 {
                        self.remoteFrameNote =
                            "画面帧拉取失败：\(self.failureText("remote.frameLatest", error))。信令与输入已通，正在重试"
                    }
                    try? await Task.sleep(nanoseconds: 2_000_000_000)
                }
            }
        }
    }

    /// 主控帧入站：atMs 未变不重复解码；JPEG/PNG 后台
    /// 降采样解码（上限 1920，显示足够）后发布。
    private func ingestRemoteFrame(_ frame: RemoteFrame) async {
        // WebRTC 硬解帧优先：迟到 JPEG 帧不覆盖新画面。
        if webRtc.isRemoteControllerLive { return }
        if let atMs = frame.atMs, atMs == lastRemoteFrameAtMs,
           remoteFrameImage != nil {
            return
        }
        guard frame.format == "jpeg" || frame.format == "jpg"
            || frame.format == "png" else {
            // vp8/raw 等编码帧需解码器，壳暂不能直显；
            // 如实标注格式，不放假画面。
            remoteFrameNote =
                "已收到画面帧（\(frame.format) \(frame.width)×\(frame.height)），本机解码未接"
            return
        }
        guard let data = Data(base64Encoded: frame.dataBase64) else {
            remoteFrameNote = "画面帧数据损坏（base64 解码失败）"
            return
        }
        let image = await ImageDownsampler.load(
            data: data, maxPixel: 1920)
        guard let image else {
            remoteFrameNote = "画面帧解码失败（\(frame.format)）"
            return
        }
        remoteFrameImage = image
        remoteFrameAtMs = frame.atMs
        lastRemoteFrameAtMs = frame.atMs
        remoteFrameNote = nil
    }

    private func stopFramePolling(clearImage: Bool = true) {
        frameTask?.cancel()
        frameTask = nil
        if framePeerId != nil, let engine {
            let peerId = framePeerId ?? ""
            Task { _ = try? await engine.remoteFrameStop(peerId: peerId) }
        }
        framePeerId = nil
        if clearImage {
            remoteFrameImage = nil
            remoteFrameAtMs = nil
            remoteFrameNote = nil
            lastRemoteFrameAtMs = nil
        }
    }

    // MARK: - 被控采集上行（截屏 -> remote.sendMediaFrame）

    /// 本机是否处于被控 active（已配对 host 或公网 host）。
    private var isScreenCaptureHost: Bool {
        (remoteState.state == "active"
            && remoteState.role != "controller")
            || publicRemote.hostState == "active"
    }

    /// 被控 active 时表达采集意图；离开 active 立即停。
    /// 主控侧不采集。start() 对同一意图幂等：每秒轮询
    /// 调用不会重弹系统授权，被拒绝后等用户点重试。
    /// 状态文案只来自引擎诊断回调，不在这里乐观宣称
    /// 「正在共享」——首帧真上行后引擎才报 capturing。
    private func syncScreenCapture() {
        guard isScreenCaptureHost else {
            if screenCapture?.isDesiredRunning == true {
                screenCapture?.stop()
                appendRemoteLog("被控采集已停止")
            }
            pendingScreenFrame = nil
            screenCaptureStatus = nil
            screenCaptureNote = nil
            screenFrameSendNote = nil
            screenFramesSent = 0
            screenFramesSentTotal = 0
            mediaSendFailures = 0
            return
        }
        let capture = ensureScreenCapture()
        capture.setTarget(
            width: remoteMediaWidth, fps: min(remoteMediaFps, 15))
        webRtc.remoteMaxWidth = remoteMediaWidth
        webRtc.remoteFps = min(remoteMediaFps, 15)
        if !capture.isDesiredRunning {
            screenFramesSent = 0
            screenFramesSentTotal = 0
            mediaSendFailures = 0
            screenFrameSendNote = nil
            capture.start()
            appendRemoteLog("被控采集已请求启动，等待系统授权与首帧")
        }
    }

    /// 远控界面「重新授权并开始共享」：用户明确点按后
    /// 才重新触发系统录制授权弹窗（拒绝后不自动重弹）。
    public func retryScreenCapture() {
        guard isScreenCaptureHost else {
            showNotice("当前不是被控会话，无需启动屏幕采集", seconds: 5)
            return
        }
        let capture = ensureScreenCapture()
        capture.setTarget(
            width: remoteMediaWidth, fps: min(remoteMediaFps, 15))
        appendRemoteLog("用户手动重试被控采集（重新请求系统授权）")
        capture.retry()
    }

    private func ensureScreenCapture() -> ScreenCaptureEngine {
        if let screenCapture { return screenCapture }
        let capture = ScreenCaptureEngine()
        capture.onFrame = { [weak self] data, width, height, sequence in
            Task { @MainActor [weak self] in
                self?.enqueueScreenFrame(
                    data: data, width: width,
                    height: height, sequence: sequence)
            }
        }
        capture.onVideoBuffer = { [weak self] pixelBuffer in
            Task { @MainActor [weak self] in
                self?.webRtc.sendScreenBuffer(pixelBuffer)
            }
        }
        capture.wantsJpegFrame = { [flag = remoteHostLiveFlag] in
            // WebRTC 接通后停 JPEG 编码/上行。采集队列
            // 回调只读跨线程镜像标志，不碰 MainActor 状态。
            !flag.value
        }
        capture.onStatus = { [weak self] status in
            Task { @MainActor [weak self] in
                guard let self else { return }
                if status.phase == .idle {
                    self.screenCaptureStatus = nil
                    self.screenCaptureNote = nil
                    return
                }
                let changed = self.screenCaptureStatus != status
                self.screenCaptureStatus = status
                self.screenCaptureNote = status.message
                if changed {
                    self.appendRemoteLog(status.message)
                }
            }
        }
        screenCapture = capture
        return capture
    }

    /// 单飞合并上行：上一帧还没发完时只保留最新帧，
    /// 中间帧直接丢弃（远控要最新画面，不要排队补发
    /// 过期帧把链路越拖越堵）。
    private func enqueueScreenFrame(
        data: Data, width: Int, height: Int, sequence: Int64
    ) {
        // WebRTC 已接通时 JPEG 帧不上行（采集层 wantsJpeg
        // 已省编码，这里防竞态漏帧双发）。
        if webRtc.isRemoteHostLive { return }
        pendingScreenFrame = (data, width, height, sequence)
        guard !screenFrameSending else { return }
        screenFrameSending = true
        Task { @MainActor [weak self] in
            guard let self else { return }
            while let frame = self.pendingScreenFrame {
                self.pendingScreenFrame = nil
                await self.sendScreenFrame(
                    data: frame.0, width: frame.1,
                    height: frame.2, sequence: frame.3)
            }
            self.screenFrameSending = false
        }
    }

    private func sendScreenFrame(
        data: Data, width: Int, height: Int, sequence: Int64
    ) async {
        guard let engine else {
            noteScreenFrameSendFailure("内核未连接，画面帧未发送")
            return
        }
        do {
            _ = try await engine.remoteSendMediaFrame(
                sequence: sequence, width: width, height: height,
                payloadBase64: data.base64EncodedString())
            // 节流发布帧数：证明真在发，又不每帧刷界面。
            screenFramesSentTotal += 1
            if screenFramesSentTotal == 1
                || screenFramesSentTotal % 15 == 0 {
                screenFramesSent = screenFramesSentTotal
            }
            if mediaSendFailures > 0 {
                appendRemoteLog(
                    "画面帧上行已恢复（此前连续失败 \(mediaSendFailures) 次）")
                mediaSendFailures = 0
                screenFrameSendNote = nil
            }
        } catch {
            noteScreenFrameSendFailure(failureText("画面帧上行", error))
        }
    }

    /// 帧发送失败必须被控可见（此前只在第 1/100 次
    /// 写进采集文案、还会被「正在共享」覆盖）。与采集
    /// 诊断分开存放：采集正常但发送失败时两条同显。
    private func noteScreenFrameSendFailure(_ reason: String) {
        mediaSendFailures += 1
        if mediaSendFailures == 1 || mediaSendFailures % 15 == 0 {
            let text = "画面帧发送失败（连续 \(mediaSendFailures) 次）：\(reason)。对方画面会停在最后一帧或一直等待；采集本身仍在运行"
            screenFrameSendNote = text
            appendRemoteLog(text)
        }
    }

    // MARK: - 通话媒体（采集/播放 <-> call.sendMediaFrame）

    /// 通话 active 时启动真实媒体（麦克风/摄像头/播放），
    /// 离开 active 立即停并清帧。呼叫/响铃阶段不开麦，
    /// 避免未接通先占设备与隐私指示灯误报。
    private func syncCallMedia() {
        guard callState.state == "active" else {
            if callMediaActive {
                callMedia?.stop()
                callMediaActive = false
                callRemoteVideoImage = nil
                callLocalVideoImage = nil
                callMediaNote = nil
            }
            return
        }
        guard !callMediaActive else { return }
        callMediaActive = true
        let media = ensureCallMedia()
        media.setMuted(callMuted)
        let video = callState.video && callCameraOn
        let speaker = callSpeaker
        Task { [weak self] in
            let failure = await media.start(
                video: video, speaker: speaker)
            guard let self, self.callMediaActive else {
                media.stop()
                return
            }
            if let failure {
                self.callMediaNote = failure
                self.showNotice(failure, seconds: 7)
            } else {
                self.callMediaNote = nil
            }
        }
    }

    private func ensureCallMedia() -> CallMediaEngine {
        if let callMedia { return callMedia }
        let media = CallMediaEngine()
        media.onAudioFrame = { [weak self] data in
            Task { @MainActor [weak self] in
                guard let self else { return }
                // WebRTC 接通走 RTP PCM，未接通/回退走信令帧。
                if self.webRtc.sendCallAudio(data) { return }
                await self.sendCallMedia(
                    kind: "audio", codec: "pcm16", data: data)
            }
        }
        media.onVideoFrame = { [weak self] data, width, height in
            Task { @MainActor [weak self] in
                guard let self else { return }
                // WebRTC 接通时视频走 H264 轨（onVideoBuffer），
                // JPEG 只作本地预览，不再上行双发。
                if self.webRtc.callLive { return }
                await self.sendCallMedia(
                    kind: "video", codec: "jpeg", data: data,
                    width: width, height: height)
            }
        }
        media.onVideoBuffer = { [weak self] pixelBuffer in
            Task { @MainActor [weak self] in
                _ = self?.webRtc.sendCallVideoBuffer(pixelBuffer)
            }
        }
        media.onLocalPreview = { [weak self] data in
            Task { @MainActor [weak self] in
                guard let self else { return }
                self.callLocalVideoImage = await ImageDownsampler.load(
                    data: data, maxPixel: 640)
            }
        }
        media.onError = { [weak self] text in
            Task { @MainActor [weak self] in
                self?.callMediaNote = text
                self?.showNotice(text, seconds: 7)
            }
        }
        callMedia = media
        return media
    }

    private func sendCallMedia(
        kind: String, codec: String, data: Data,
        width: Int = 0, height: Int = 0
    ) async {
        guard let engine, callState.state == "active" else { return }
        if kind == "audio", callMuted { return }
        if kind == "video", !callCameraOn { return }
        do {
            _ = try await engine.callSendMediaFrame(
                kind: kind, codec: codec,
                payloadBase64: data.base64EncodedString(),
                width: width, height: height)
        } catch {
            mediaSendFailures += 1
            if mediaSendFailures == 1 {
                callMediaNote = failureText("通话媒体上行", error)
            }
        }
    }

    /// 对端通话媒体帧（callMediaFrame 事件）：音频直接
    /// 播放，视频后台解码显示。非 pcm16/jpeg 如实标注。
    private func ingestCallMediaFrame(_ payload: JSONValue) {
        // WebRTC 媒体轨已接通：迟到信令帧不双播/覆盖。
        if webRtc.callLive { return }
        let kind = payload["kind"]?.stringValue ?? ""
        let codec = payload["codec"]?.stringValue ?? ""
        guard let encoded = payload["payloadBase64"]?.stringValue,
              let data = Data(base64Encoded: encoded) else {
            return
        }
        switch (kind, codec) {
        case ("audio", "pcm16"):
            callMedia?.playRemoteAudio(data)
        case ("video", "jpeg"), ("video", "jpg"):
            Task { [weak self] in
                let image = await ImageDownsampler.load(
                    data: data, maxPixel: 1280)
                guard let self, let image,
                      self.callState.state == "active" else { return }
                self.callRemoteVideoImage = image
            }
        default:
            callMediaNote =
                "收到通话媒体帧（\(kind)/\(codec)），本机解码未接"
        }
    }

    /// 主控输入（已配对走 remote.sendInput，公网走
    /// remote.publicSendInput）。ViewOnly/未授权时内核报错，
    /// 如实提示一次，不逐事件刷 toast。
    public func sendRemoteInput(event: [String: JSONValue]) async {
        // 输入优先 DataChannel（ll-input/ll-pointer，低延迟）；
        // 通道未开/发送失败回退 remote.sendInput 信令。
        // 对方只授查看权限时不走 DataChannel 绕门控，
        // 交内核报错如实提示（与既有口径一致）。
        if remoteState.grantedInput != false,
           webRtc.sendRemoteInput(event: event) {
            return
        }
        guard let engine else { return }
        do {
            if publicRemote.controllerState == "active" {
                _ = try await engine.remotePublicSendInput(event: event)
            } else if let peerId = remoteState.peerId {
                _ = try await engine.remoteSendInput(
                    peerId: peerId, event: event)
            }
        } catch {
            if !remoteInputLogged {
                remoteInputLogged = true
                appendRemoteLog(failureText("发送操作事件", error)
                    + "；对方可能只授予了查看权限")
                showNotice("操作未发出：对方可能只授予了查看权限")
            }
        }
    }

    public func flushRemoteInput() async {
        // DataChannel 输入即时送达，无节流合并可冲刷。
        if webRtc.isRemoteControllerLive { return }
        guard let engine else { return }
        _ = try? await engine.remoteFlushInput()
    }

    // MARK: - 通话（约定 call.*；内核未上线如实失败）

    /// 发起语音/视频通话（call.request 真 facade）。
    /// 离线先刷新再如实拦截并说明，不打开假装呼叫的界面；
    /// 内核报错/立即结束同样给明确原因；45 秒无应答由
    /// 轮询看门狗挂断提示（enforceSessionTimeouts）。
    public func startCall(peer: Peer, video: Bool) async {
        guard let engine else {
            showNotice("内核未连接，无法通话", seconds: 6)
            return
        }
        guard callState.state == "idle" else {
            showNotice("已有通话进行中", seconds: 5)
            return
        }
        await refresh()
        let route = routeInfo(peerId: peer.deviceId)
        if route.route == "offline" {
            showNotice(
                "无法呼叫「\(peer.displayName)」：对方当前离线（离线排队只适用于消息，通话需要对方在线并打开 LittleLaw）。等对方上线后再拨",
                seconds: 8)
            return
        }
        callMuted = false
        callSpeaker = video
        callCameraOn = video
        callLocalEnd = false
        callOutgoingSince = Date()
        callState = CallStateInfo(
            state: "outgoing", peerId: peer.deviceId,
            video: video, startedAtMs: nil)
        do {
            let outcome = try await engine.callRequest(
                peerId: peer.deviceId, video: video)
            // 内核立即回报已结束（对方忙/拒绝/不可达）：
            // 直接说明原因，不停在呼叫界面转圈。
            if let call = outcome["call"] {
                let pulled = CallStateInfo(raw: call)
                if pulled.state == "idle" || pulled.state == "ended" {
                    callOutgoingSince = nil
                    callState = .idle
                    let reason = pulled.reason
                        ?? outcome["reason"]?.stringValue
                        ?? outcome["message"]?.stringValue
                    showNotice(
                        reason.map {
                            "呼叫「\(peer.displayName)」失败：\($0)"
                        } ?? "呼叫「\(peer.displayName)」失败：对方不可达（当前连接：\(route.label)），请确认对方在线并打开了 LittleLaw",
                        seconds: 8)
                    return
                }
            }
            // 内核建连动作（createPeerConnection/createOffer）：
            // 立即执行并回报 localOffer，赶占位响铃宽限。
            webRtc.handleCallActions(
                outcome["actions"]?.arrayValue ?? [], video: video)
            if outcome["transportRouted"]?.boolValue == false {
                showNotice(
                    "呼叫信令未能直达「\(peer.displayName)」（当前连接：\(route.label)），正在经中继重试；对方长时间无提示请确认其在线",
                    seconds: 7)
            }
        } catch {
            callOutgoingSince = nil
            callState = .idle
            showNotice(failureText("呼叫", error)
                + "。当前连接：\(route.label)；请确认对方在线且已配对",
                seconds: 8)
        }
    }

    public func respondCall(accept: Bool) async {
        guard let engine, let peerId = callState.peerId else { return }
        if !accept { callLocalEnd = true }
        do {
            let outcome = try await engine.callRespond(
                peerId: peerId, accept: accept)
            if accept {
                // 先执行建连动作（setRemoteDescription/
                // createAnswer）再标 active，看门狗口径才准。
                webRtc.handleCallActions(
                    outcome["actions"]?.arrayValue ?? [],
                    video: callState.video)
                callState = CallStateInfo(
                    state: "active", peerId: peerId, video: callState.video,
                    startedAtMs: Int64(Date().timeIntervalSince1970 * 1000))
                syncCallMedia()
                webRtc.syncCall(
                    state: "active", peerId: peerId,
                    video: callState.video)
            } else {
                callState = .idle
                callLocalEnd = false
                webRtc.teardownCall()
            }
        } catch {
            callState = .idle
            callLocalEnd = false
            webRtc.teardownCall()
            showNotice(failureText(accept ? "接听失败" : "拒绝失败", error)
                + "。对方可能已挂断或连接已断开", seconds: 7)
        }
    }

    /// 静音/摄像头开关：本地状态 + 同步内核 call.setMuted/
    /// setCameraOff（内核据此丢弃上行帧）。
    public func setCallMuted(_ muted: Bool) async {
        callMuted = muted
        callMedia?.setMuted(muted)
        if let engine {
            _ = try? await engine.callSetMuted(muted)
        }
    }

    public func setCallCameraOn(_ on: Bool) async {
        callCameraOn = on
        if !on { callLocalVideoImage = nil }
        callMedia?.setCameraOn(on)
        if let engine {
            _ = try? await engine.callSetCameraOff(!on)
        }
    }

    /// 扬声器开关：iOS 切音频路由，macOS 系统输出设备
    /// 由系统决定（开关保留状态、不假装切换）。
    public func setCallSpeaker(_ on: Bool) {
        callSpeaker = on
        callMedia?.setSpeaker(on)
    }

    public func endCall() async {
        guard let peerId = callState.peerId else {
            callState = .idle
            return
        }
        let wasActive = callState.state == "active"
        callLocalEnd = true
        if let engine {
            _ = try? await engine.callEnd(peerId: peerId)
        }
        callState = .idle
        callOutgoingSince = nil
        callLocalEnd = false
        syncCallMedia()
        webRtc.teardownCall()
        showNotice(wasActive ? "通话已结束" : "已取消呼叫")
    }

    /// 远控画质/帧率（工具栏）：下发 remote.mediaConfigure，
    /// 失败如实提示且不改本地选择（不假装已生效）。
    public func applyRemoteMedia(
        width: Int, height: Int, fps: Int
    ) async {
        guard let engine else {
            showNotice("内核未连接，画质未生效", seconds: 6)
            return
        }
        do {
            try await engine.remoteMediaConfigure(
                width: width, height: height, maxFps: fps)
            remoteMediaWidth = width
            remoteMediaHeight = height
            remoteMediaFps = fps
            // 本机被控采集同步新档位（采集帧率上限 15，
            // 中继带宽优先；主控轮询按所选帧率拉帧）。
            screenCapture?.setTarget(
                width: width, fps: min(fps, 15))
            webRtc.remoteMaxWidth = width
            webRtc.remoteFps = min(fps, 15)
            appendRemoteLog("画质已切换 \(width)×\(height) · \(fps)fps")
            showNotice("画质已切换：\(height)p · \(fps)fps")
        } catch {
            showNotice(failureText("画质切换", error), seconds: 7)
        }
    }

    /// 把本机剪贴板文本同步到被控端（remote.sendInput
    /// clipboard 事件；对方未授予剪贴板权限时内核报错，
    /// sendRemoteInput 如实提示一次）。
    public func sendRemoteClipboard() async {
        let text: String?
        #if os(iOS)
        text = UIPasteboard.general.string
        #elseif os(macOS)
        text = NSPasteboard.general.string(forType: .string)
        #else
        text = nil
        #endif
        guard let text, !text.isEmpty else {
            showNotice("本机剪贴板没有文本，未同步", seconds: 6)
            return
        }
        await sendRemoteInput(event: [
            "kind": .string("clipboard"),
            "format": .string("text"),
            "text": .string(text),
        ])
        showNotice("剪贴板已同步到对方")
    }

    // MARK: - 备份 / 恢复（壳侧数据目录，含身份私钥）

    /// 导出备份：停引擎 -> 拷贝数据目录（不含 outgoing
    /// staging）到临时备份文件夹 -> 重启引擎，返回文件夹
    /// URL 供分享/保存。停引擎是为了 SQLite 落盘一致，
    /// 拷贝期间 App 短暂离线，完成后自动恢复。
    public func exportBackup() async -> URL? {
        guard let dataDirectory else {
            showNotice("数据目录未就绪，无法备份")
            return nil
        }
        stop()
        defer {
            Task { await self.restartEngine() }
        }
        let stamp = Int64(Date().timeIntervalSince1970)
        let target = FileManager.default.temporaryDirectory
            .appendingPathComponent(
                "LittleLaw-backup-\(stamp)", isDirectory: true)
        do {
            try FileManager.default.createDirectory(
                at: target, withIntermediateDirectories: true)
            for name in try FileManager.default.contentsOfDirectory(
                atPath: dataDirectory.path) where name != "outgoing" {
                try FileManager.default.copyItem(
                    at: dataDirectory.appendingPathComponent(name),
                    to: target.appendingPathComponent(name))
            }
            showNotice("备份已生成，引擎已重启")
            return target
        } catch {
            showNotice("备份失败：\(error.localizedDescription)")
            return nil
        }
    }

    /// 从备份文件夹恢复：校验身份文件 -> 停引擎 ->
    /// 现数据目录改名留底（.bak-时间戳）-> 拷入备份 ->
    /// 重启引擎。失败时尽量把留底改回，不丢现数据。
    public func restoreBackup(from folder: URL) async -> Bool {
        guard let dataDirectory else {
            showNotice("数据目录未就绪，无法恢复")
            return false
        }
        let scoped = folder.startAccessingSecurityScopedResource()
        defer { if scoped { folder.stopAccessingSecurityScopedResource() } }
        let hasIdentity = FileManager.default.fileExists(
            atPath: folder.appendingPathComponent("identity.json").path)
        let hasDb = FileManager.default.fileExists(
            atPath: folder.appendingPathComponent("littlelaw.db").path)
        guard hasIdentity || hasDb else {
            showNotice("所选文件夹不是 LittleLaw 备份（缺 identity.json / littlelaw.db）")
            return false
        }
        stop()
        let stamp = Int64(Date().timeIntervalSince1970)
        let stash = dataDirectory.deletingLastPathComponent()
            .appendingPathComponent("LittleLaw.bak-\(stamp)", isDirectory: true)
        do {
            if FileManager.default.fileExists(atPath: dataDirectory.path) {
                try FileManager.default.moveItem(
                    at: dataDirectory, to: stash)
            }
            try FileManager.default.createDirectory(
                at: dataDirectory, withIntermediateDirectories: true)
            for name in try FileManager.default.contentsOfDirectory(
                atPath: folder.path) where name != "outgoing" {
                try FileManager.default.copyItem(
                    at: folder.appendingPathComponent(name),
                    to: dataDirectory.appendingPathComponent(name))
            }
            await restartEngine()
            showNotice("已从备份恢复，旧数据留底在 \(stash.lastPathComponent)")
            return true
        } catch {
            // 回滚：删半成品，把留底改回。
            try? FileManager.default.removeItem(at: dataDirectory)
            if FileManager.default.fileExists(atPath: stash.path) {
                try? FileManager.default.moveItem(
                    at: stash, to: dataDirectory)
            }
            await restartEngine()
            showNotice("恢复失败已回滚：\(error.localizedDescription)")
            return false
        }
    }

    // MARK: - 事件循环

    /// 事件订阅：配对/协助弹窗、完成回报、数据刷新都从这里进。
    /// 发现宣告每 3 秒一份，只在集合变化时刷新，避免打断输入。
    private func startEventLoop(engine: LittleLawEngine) {
        eventTask = Task { [weak self] in
            for await event in engine.eventStream() {
                guard let self, !Task.isCancelled else { return }
                await self.handleEvent(event)
            }
        }
    }

    /// 本地通知（App 非前台时）：无远程推送服务，
    /// 运行期间靠本地通知提醒；被杀后靠中转离线邮箱补投。
    private func postLocalNotification(title: String, body: String) {
        guard !isForeground else { return }
        let content = UNMutableNotificationContent()
        content.title = title
        content.body = body
        content.sound = .default
        let request = UNNotificationRequest(
            identifier: UUID().uuidString, content: content, trigger: nil)
        UNUserNotificationCenter.current().add(request)
    }

    private func handleEvent(_ event: EngineEvent) async {
        switch event.type {
        case "pairRequested":
            postLocalNotification(
                title: "配对请求",
                body: "有设备请求与你配对，打开 LittleLaw 核对安全码")
            await refresh()
        case "messageAdded":
            postLocalNotification(
                title: "新消息", body: "打开 LittleLaw 查看")
            await refresh()
        case "pairCompleted":
            let accepted = event.payload["accepted"]?.boolValue ?? false
            let message = event.payload["message"]?.stringValue ?? ""
            if let peerId = event.payload["peerId"]?.stringValue {
                pairingInFlight.remove(peerId)
            } else {
                pairingInFlight.removeAll()
            }
            showNotice(accepted ? "配对成功，设备已在线" : "配对失败：\(message)")
            await refresh()
        case "unpairCompleted":
            let ok = event.payload["ok"]?.boolValue ?? false
            let message = event.payload["message"]?.stringValue ?? ""
            showNotice(ok ? "已解除配对" : "解除配对失败：\(message)")
            await refresh()
        case "answerDelivered":
            // 对方应答经中转/直连回传到达：入账完成双向配对。
            let blob = event.payload["answerBlob"]?.stringValue ?? ""
            guard !blob.isEmpty, !handledAnswerBlobs.contains(blob) else { break }
            handledAnswerBlobs.insert(blob)
            guard let engine else { break }
            do {
                let outcome = try await engine.acceptRemoteAnswer(blob: blob)
                let name = outcome["peer"]?["deviceName"]?.stringValue ?? "对方设备"
                showNotice("已与「\(name)」配对成功")
            } catch {
                showNotice(failureText("应答入账", error)
                    + "。可让对方重新生成二维码再扫")
            }
            await refresh()
        case "answerDeliveryResult":
            if event.payload["ok"]?.boolValue == true {
                showNotice("应答已直连回传对方，双向配对完成")
                await refresh()
            }
            // 失败不弹 toast 打断：应答码已在界面展示兜底。
        case "remoteRequested":
            let peerId = event.payload["peerId"]?.stringValue ?? ""
            let name = event.payload["peerName"]?.stringValue ?? peerName(peerId)
            appendRemoteLog("收到 \(name) 的协助请求，等待你授权")
            remoteAlert = RemoteIncoming(
                peerId: peerId, peerName: name,
                safetyCode: event.payload["safetyCode"]?.stringValue ?? "",
                reason: event.payload["reason"]?.stringValue ?? "")
            await refresh()
        case "remoteAccepted":
            appendRemoteLog("对方已接受协助，会话进行中")
            await refresh()
        case "remoteRejected":
            appendRemoteLog("对方拒绝了协助请求")
            await refresh()
        case "remoteEnded", "remoteRequestExpired", "remoteRequestRejected":
            let message = event.payload["message"]?.stringValue ?? ""
            appendRemoteLog("协助会话已结束\(message.isEmpty ? "" : "：\(message)")")
            remoteAlert = nil
            await refresh()
        case "remoteWebRtcOffer", "remoteWebRtcAnswer",
             "remoteWebRtcIce", "remoteWebRtcIceComplete",
             "remoteWebRtcBye", "remoteWebRtcDropped":
            webRtc.handleRemoteEvent(
                type: event.type, payload: event.payload)
        case "remoteMediaFrame":
            // 内核若以事件推帧（与 frameLatest 二选一），
            // 同形状入站解码；轮询去重靠 atMs。
            let frame = RemoteFrame(raw: event.payload)
            if let frame {
                await ingestRemoteFrame(frame)
            }
        case "remoteInput":
            // 门控通过的键鼠事件交平台注入层：macOS 走
            // CGEvent 真注入（需辅助功能权限，未授权如实
            // 标注）；iOS 系统禁止注入，只记日志不假装。
            injectRemoteInput(event.payload["event"] ?? .null)
        case "remoteClipboard":
            // 远控会话内对方同步的剪贴板（format=text 时
            // dataBase64 为 UTF-8 文本）：真写入本机剪贴板。
            let format = event.payload["format"]?.stringValue ?? ""
            if format == "text" || format == "plain",
               let encoded = event.payload["dataBase64"]?.stringValue,
               let data = Data(base64Encoded: encoded),
               let text = String(data: data, encoding: .utf8),
               !text.isEmpty {
                #if os(iOS)
                UIPasteboard.general.string = text
                #elseif os(macOS)
                NSPasteboard.general.clearContents()
                NSPasteboard.general.setString(text, forType: .string)
                #endif
                appendRemoteLog("已收到对方同步的剪贴板")
            }
        case "publicRequested":
            let name = event.payload["peerName"]?.stringValue ?? "未配对设备"
            appendRemoteLog("收到 \(name) 的公网远控请求，等待你确认")
            publicAlert = RemoteIncoming(
                peerId: event.payload["peerId"]?.stringValue ?? "",
                peerName: name,
                safetyCode: event.payload["safetyCode"]?.stringValue ?? "",
                reason: "")
            postLocalNotification(
                title: "公网远控请求",
                body: "有设备凭验证码请求协助，打开 LittleLaw 确认")
            await refresh()
        case "publicCodeRejected":
            let verdict = event.payload["verdict"]?.stringValue ?? ""
            appendRemoteLog("验证码被拒绝（\(verdict)），请核对后重试")
            showNotice("验证码被拒绝（\(verdict)）")
            await refresh()
        case "publicRejected", "publicRateLimited",
             "publicMessageDropped", "publicHostVerified",
             "publicRendezvous":
            appendRemoteLog("公网远控事件：\(event.type)")
            await refresh()
        case "callRequested", "callOfferReceived":
            // 约定 call 事件 + sync 层既有 callOfferReceived；
            // 与轮询共用 applyCallState，重复到达不重复弹窗。
            let peerId = event.payload["peerId"]?.stringValue ?? ""
            let video = event.payload["video"]?.boolValue ?? false
            applyCallState(CallStateInfo(
                state: "incoming", peerId: peerId,
                video: video, startedAtMs: nil))
        case "callAccepted", "callAnswerReceived":
            if callState.state == "outgoing" || callState.state == "incoming" {
                applyCallState(CallStateInfo(
                    state: "active", peerId: callState.peerId,
                    video: callState.video,
                    startedAtMs: Int64(Date().timeIntervalSince1970 * 1000)))
            }
        case "callStateChanged":
            // 内核 call 状态机事件（module=call）。
            let stateText = event.payload["state"]?.stringValue ?? "idle"
            let peerId = event.payload["peerId"]?.stringValue
                ?? callState.peerId
            let video = event.payload["video"]?.boolValue ?? callState.video
            let reason = event.payload["reason"]?.stringValue
                ?? event.payload["message"]?.stringValue
            switch stateText {
            case "incoming", "outgoing", "connecting", "active":
                // connecting 是真实阶段（对方已接、媒体
                // 建连中），不并入 outgoing，界面如实显示。
                applyCallState(CallStateInfo(
                    state: stateText,
                    peerId: peerId, video: video,
                    startedAtMs: stateText == "active"
                        ? callState.startedAtMs : nil))
            default:
                applyCallState(CallStateInfo(
                    state: "idle", peerId: peerId, video: video,
                    startedAtMs: nil, reason: reason))
            }
        case "callActions":
            webRtc.handleCallActions(
                event.payload["actions"]?.arrayValue ?? [],
                video: callState.video)
        case "callMediaFrame":
            ingestCallMediaFrame(event.payload)
        case "callRejected", "callEnded", "callEndReceived":
            let message = event.payload["message"]?.stringValue
                ?? event.payload["reason"]?.stringValue
            applyCallState(CallStateInfo(
                state: "idle", peerId: callState.peerId,
                video: callState.video, startedAtMs: nil,
                reason: (message?.isEmpty == false) ? message : nil))
        case "messagesDeleted":
            // 只记录删了哪几条并刷新摘要；聊天页增量
            // 移除对应 msgId 后再重拉核对。绝不在此
            // 清空任何消息列表（删一条全清的来源之一
            // 就是事件后全量替换到瞬时空结果）。
            deletedNotice = DeletedNotice(
                peerId: event.payload["peerId"]?.stringValue ?? "",
                msgIds: (event.payload["msgIds"]?.arrayValue ?? [])
                    .compactMap { $0.stringValue },
                clearAll: event.payload["clearAll"]?.boolValue ?? false)
            await refresh()
        case "progress":
            if let fileId = event.payload["fileId"]?.stringValue {
                let done = event.payload["doneBytes"]?.intValue ?? 0
                let total = event.payload["totalBytes"]?.intValue ?? 0
                transferProgress[fileId] = [Int64(done), Int64(total)]
                // 传完必须重读 transfer 状态：此前只更新
                // 百分比字典，fileState 停在「传输中」，
                // 最后一个文件对方收完也显示 0%/传输中，
                // 发下一个文件触发会话刷新才变。完成即
                // refresh 拉 fileMessages，聊天页随之重读。
                if total > 0, done >= total {
                    await refresh()
                }
            }
        case "deviceDiscovered":
            let deviceId = event.payload["device"]?["info"]?["deviceId"]?.stringValue
            if let deviceId, !discovered.contains(where: { $0.deviceId == deviceId }) {
                await refresh()
            }
        case "peersChanged", "peerPaired", "peerRemoved",
             "receiptsUpdated",
             "reactionsChanged", "messageStateChanged", "profileReceived",
             "groupSynced", "groupAvatarReceived", "unpairNoticeReceived",
             "fileMessageArrived", "fileCancelled", "fileStateChanged",
             "receiveFinished", "receiveFailed", "deviceExpired",
             "connected", "disconnected", "peerOnline", "peerOffline",
             "peerStatusChanged":
            await refresh()
        case "clipboardReceived":
            // 对方同步来的剪贴板：真写入本机剪贴板 + 历史 +
            // 提示（此前只 refresh，等于没收到）。
            let text = event.payload["text"]?.stringValue ?? ""
            let fromId = event.payload["peerId"]?.stringValue ?? ""
            if !text.isEmpty {
                #if os(iOS)
                UIPasteboard.general.string = text
                #elseif os(macOS)
                NSPasteboard.general.clearContents()
                NSPasteboard.general.setString(text, forType: .string)
                #endif
                recordClipboard(
                    text: text, peerName: peerName(fromId), outgoing: false)
                showNotice("已收到「\(peerName(fromId))」同步的剪贴板")
            }
            await refresh()
        default:
            break
        }
    }

    /// DataChannel 输入入站（ll-input/ll-pointer）。
    /// 这条通道绕过内核 remote.sendInput 的权限门控，
    /// 必须本地复核：会话须 active 且本机被控，操作类
    /// 事件须已授予 input（grantedInput/permInput），
    /// 剪贴板须已授予 clipboard；不符丢弃并记日志，
    /// 不因对方发了就执行。iOS 注入层本身只记日志。
    private func handleWebRtcRemoteInput(_ event: JSONValue) {
        guard remoteState.state == "active",
              remoteState.role != "controller" else {
            appendRemoteLog("收到 DataChannel 输入但本机不在被控会话，已丢弃")
            return
        }
        let kind = event["kind"]?.stringValue ?? ""
        if kind == "clipboard" {
            let allowed = remoteState.grantedClipboard ?? permClipboard
            guard allowed else {
                appendRemoteLog("对方经 DataChannel 同步剪贴板，但本机未授予剪贴板权限，已丢弃")
                return
            }
            if let text = event["text"]?.stringValue, !text.isEmpty {
                #if os(iOS)
                UIPasteboard.general.string = text
                #elseif os(macOS)
                NSPasteboard.general.clearContents()
                NSPasteboard.general.setString(text, forType: .string)
                #endif
                appendRemoteLog("已收到对方同步的剪贴板（DataChannel）")
            }
            return
        }
        let allowed = remoteState.grantedInput ?? permInput
        guard allowed else {
            if !remoteInputLogged {
                remoteInputLogged = true
                appendRemoteLog("对方经 DataChannel 发送操作事件，但本机只授予了查看权限，未执行")
            }
            return
        }
        injectRemoteInput(event)
    }

    /// 被控注入层：macOS 用 CGEvent 真注入指针/滚轮/文本
    /// （需辅助功能权限，未授权时事件被系统丢弃——先查
    /// AXIsProcessTrusted 并如实标注）；iOS 系统禁止向
    /// 其他 App 注入，只记一次日志。坐标 x/y 为 0..1
    /// 归一化（主屏）。按键 HID 码到 CGKeyCode 的完整
    /// 映射未做：textInput 走 Unicode 上屏，特殊键标注未执行。
    private func injectRemoteInput(_ event: JSONValue) {
        #if os(macOS)
        guard AXIsProcessTrusted() else {
            if !remoteInputLogged {
                remoteInputLogged = true
                appendRemoteLog(
                    "收到对方操作事件，但本机未授予辅助功能权限，未执行（系统设置 > 隐私与安全性 > 辅助功能）")
            }
            return
        }
        let kind = event["kind"]?.stringValue ?? ""
        let screen = NSScreen.main?.frame ?? .zero
        let point = CGPoint(
            x: screen.minX + (event["x"]?.doubleValue ?? 0) * screen.width,
            y: screen.minY + (event["y"]?.doubleValue ?? 0) * screen.height)
        func post(_ type: CGEventType, _ button: CGMouseButton = .left) {
            CGEvent(
                mouseEventSource: nil, mouseType: type,
                mouseCursorPosition: point, mouseButton: button)?
                .post(tap: .cghidEventTap)
        }
        switch kind {
        case "pointerMove", "mouseMove", "move":
            post(.mouseMoved)
        case "pointerDown", "mouseDown", "buttonDown",
             "pointerUp", "mouseUp", "buttonUp":
            let pressed = kind.hasSuffix("Down")
            // button: Qt::MouseButton（1 左 2 右 4 中）。
            switch event["button"]?.intValue ?? 1 {
            case 2: post(pressed ? .rightMouseDown : .rightMouseUp, .right)
            case 4: post(pressed ? .otherMouseDown : .otherMouseUp, .center)
            default: post(pressed ? .leftMouseDown : .leftMouseUp)
            }
        case "wheel", "scroll":
            let deltaY = Int32(event["deltaYMilli"]?.intValue ?? 0) / 1000
            let deltaX = Int32(event["deltaXMilli"]?.intValue ?? 0) / 1000
            CGEvent(
                scrollWheelEvent2Source: nil, units: .line,
                wheelCount: 2, wheel1: -deltaY, wheel2: -deltaX,
                wheel3: 0)?.post(tap: .cghidEventTap)
        case "textInput", "text":
            if let text = event["text"]?.stringValue, !text.isEmpty {
                let utf16 = Array(text.utf16)
                if let keyEvent = CGEvent(
                    keyboardEventSource: nil, virtualKey: 0, keyDown: true) {
                    keyEvent.keyboardSetUnicodeString(
                        stringLength: utf16.count, unicodeString: utf16)
                    keyEvent.post(tap: .cghidEventTap)
                }
            }
        case "annotation":
            appendRemoteLog("对方在画面上做了标注指引")
        default:
            if !remoteInputLogged {
                remoteInputLogged = true
                appendRemoteLog("收到对方按键事件（特殊键映射未接，未执行）")
            }
        }
        #else
        if !remoteInputLogged {
            remoteInputLogged = true
            appendRemoteLog("收到对方操作事件（iOS 系统禁止注入，未执行）")
        }
        #endif
    }

    /// 定时 drain 内核事件。transport 模式推进在内核维护线程，
    /// tick 只收割事件；每 10 轮（约 5 秒）刷新一次 engine.info，
    /// 在线/中继状态不靠事件猜。
    private func startTickLoop(engine: LittleLawEngine) {
        tickTask?.cancel()
        tickTask = Task { [weak self] in
            var rounds = 0
            while !Task.isCancelled {
                try? await engine.tick()
                rounds += 1
                if let self {
                    // 每秒轮询通话/远控状态：事件丢了来电/
                    // 邀请/结束也一定驱动 UI（断点修复）。
                    if rounds % 2 == 0 {
                        await self.pollSessionStates()
                    }
                    // 有文件在传时每 2 秒重读 transfer 状态：
                    // 完成事件没赶上时 fileState 也能从
                    // 「传输中」翻到已完成，不等下一个文件。
                    if rounds % 4 == 0,
                       self.fileMessages.contains(where: {
                           ($0.fileState ?? 0) == 1
                               || ($0.fileState ?? 0) == 2
                       }) {
                        await self.refresh()
                    }
                    if rounds % 10 == 0,
                       let info = try? await engine.info() {
                        self.info = info
                    }
                }
                try? await Task.sleep(nanoseconds: 500_000_000)
            }
        }
    }
}

// MARK: - 展示格式化（与 Qt 壳口径一致）

enum Format {
    static func timeMs(_ ms: Int64?) -> String {
        guard let ms, ms > 0 else { return "" }
        let date = Date(timeIntervalSince1970: Double(ms) / 1000)
        let calendar = Calendar.current
        let formatter = DateFormatter()
        if calendar.isDateInToday(date) {
            formatter.dateFormat = "HH:mm"
        } else if calendar.isDateInYesterday(date) {
            formatter.dateFormat = "'昨天' HH:mm"
        } else if calendar.component(.year, from: date)
            == calendar.component(.year, from: Date()) {
            formatter.dateFormat = "M月d日"
        } else {
            formatter.dateFormat = "yyyy-MM-dd"
        }
        return formatter.string(from: date)
    }

    static func relativeMs(_ ms: Int64?) -> String {
        guard let ms, ms > 0 else { return "从未" }
        let diffMin = (Int64(Date().timeIntervalSince1970 * 1000) - ms) / 60000
        if diffMin < 1 { return "刚刚" }
        if diffMin < 60 { return "\(diffMin) 分钟前" }
        if diffMin < 60 * 24 { return "\(diffMin / 60) 小时前" }
        return timeMs(ms)
    }

    static func size(_ bytes: Int64?) -> String {
        guard let bytes, bytes >= 0 else { return "未知大小" }
        if bytes < 1024 { return "\(bytes) B" }
        if bytes < 1024 * 1024 {
            return String(format: "%.1f KB", Double(bytes) / 1024)
        }
        if bytes < 1024 * 1024 * 1024 {
            return String(format: "%.1f MB", Double(bytes) / 1048576)
        }
        return String(format: "%.2f GB", Double(bytes) / 1073741824)
    }

    static func pin(_ pin: String?) -> String {
        guard let pin, !pin.isEmpty else { return "—" }
        if pin.count == 6 {
            return "\(pin.prefix(3)) \(pin.suffix(3))"
        }
        return pin
    }

    static func shortFingerprint(_ fingerprint: String?) -> String {
        guard let fingerprint, !fingerprint.isEmpty else { return "—" }
        if fingerprint.count <= 12 { return fingerprint }
        return "\(fingerprint.prefix(6))…\(fingerprint.suffix(4))"
    }

    static func kindTag(_ kind: Int?) -> String {
        switch kind {
        case 1: return "[图片]"
        case 2: return "[文件]"
        case 3: return "[视频]"
        case 4: return "[语音]"
        default: return ""
        }
    }

    static func fileStateText(_ state: Int?) -> String {
        switch state {
        case 1: return "待传输"
        case 2: return "传输中"
        case 3: return "已完成"
        case 4: return "传输失败"
        default: return "待传输"
        }
    }
}
