import Foundation
import LittleLawCore
import SwiftUI
#if os(iOS)
import UIKit
#elseif os(macOS)
import AppKit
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

/// 待授权的协助申请（remoteRequested 事件 / remote.state 回放）。
public struct RemoteIncoming: Identifiable, Equatable, Sendable {
    public var peerId: String
    public var peerName: String
    public var safetyCode: String
    public var reason: String

    public var id: String { peerId }
}

/// 一次性提示（配对结果/发送结果/失败原因），RootView 顶部横幅展示。
public struct NoticeItem: Identifiable, Equatable, Sendable {
    public var id = UUID()
    public var text: String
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
    @Published public var skin: Skin = .plain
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
    @Published public var notice: NoticeItem?
    @Published public private(set) var lastError: String?
    /// 当前生效的 transport 配置（启动时从 UserDefaults 读）。
    @Published public private(set) var transportSettings = TransportSettings.load()
    /// 协助权限开关（随 remote.request/respond 的 permissions 发出，
    /// 与 Qt 壳默认一致：操作关、剪贴板/文件开）。
    @Published public var permInput = false
    @Published public var permClipboard = true
    @Published public var permFile = true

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

    public init() {}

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

    public func linkText(peerId: String) -> String {
        switch linkKinds[peerId] {
        case "direct": return "在线 · 直连"
        case "mailbox": return "在线 · 中继"
        default: return "离线"
        }
    }

    public func isOnline(peerId: String) -> Bool {
        let kind = linkKinds[peerId]
        return kind == "direct" || kind == "mailbox"
    }

    private var permissions: RemotePermissions {
        RemotePermissions(view: true, input: permInput,
                          clipboard: permClipboard, file: permFile)
    }

    // MARK: - 引擎生命周期

    public func start(dataDirectory: URL, deviceName: String? = nil) async {
        self.dataDirectory = dataDirectory
        self.deviceName = deviceName
        transportSettings = TransportSettings.load()
        await restartEngine()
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

    public func handleScenePhase(isActive: Bool) async {
        isForeground = isActive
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
        do {
            remoteState = try await engine.remoteState()
            surfaceRemoteAlertIfNeeded()
        } catch { note("remote.state", error) }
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

    public func showNotice(_ text: String) {
        notice = NoticeItem(text: text)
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
        do {
            if conversation.isGroup {
                guard let groupId = conversation.groupId, !groupId.isEmpty else {
                    return (false, "群会话缺少 groupId，无法发送")
                }
                _ = try await engine.sendGroupText(groupId: groupId, text: text)
                await refresh()
                return (true, "已发送给群成员（离线成员上线后补投）")
            }
            guard let peerId = conversation.peerId, !peerId.isEmpty else {
                return (false, "会话缺少对端 deviceId，无法发送")
            }
            let outcome = try await engine.sendText(peerId: peerId, text: text)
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
        conversation: ConversationItem, pickedUrl: URL, caption: String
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
                path: staged.path, caption: caption)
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
            showNotice("已向「\(device.displayName)」发起配对，等对方确认安全码")
        } catch {
            showNotice(failureText("发起配对", error))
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

    /// 重新扫描局域网发现（engine.rescanDiscovery）。
    public func rescanDiscovery() async {
        guard let engine else {
            showNotice("内核未连接，无法发现设备")
            return
        }
        do {
            _ = try await engine.rescanDiscovery()
            showNotice("正在局域网发现设备，出现后点「配对」")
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
            showNotice("剪贴板已同步到「\(peer.displayName)」")
        } catch {
            showNotice(failureText("同步剪贴板", error))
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

    /// 申请协助。transportRouted=false 表示中转未连、信令排队，
    /// 如实标注，不假装已发出。
    public func remoteRequest(peer: Peer) async {
        guard let engine else {
            showNotice("内核未连接，无法申请协助")
            return
        }
        if remoteState.state != "idle" {
            showNotice("已有协助会话进行中，先断开再申请")
            return
        }
        remoteInputLogged = false
        appendRemoteLog("向 \(peer.displayName) 发起协助申请（\(linkText(peerId: peer.deviceId))）")
        do {
            let outcome = try await engine.remoteRequest(
                peerId: peer.deviceId, permissions: permissions)
            let routed = outcome["transportRouted"]?.boolValue ?? true
            let queued = outcome["queuedSignals"]?.intValue ?? 0
            appendRemoteLog(routed
                ? "申请已发出，等待对方授权"
                : "中转未连接，申请信令已排队（\(queued) 条），连上后自动发出")
            await refresh()
            showNotice(routed
                ? "已向 \(peer.displayName) 发出协助申请，等待对方授权"
                : "协助申请已排队：中转未连接，连上后自动发出")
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
        do {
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
        let peerId = remoteState.peerId ?? remoteAlert?.peerId ?? ""
        do {
            _ = try await engine.remoteEnd(peerId: peerId)
            appendRemoteLog("已断开协助会话")
        } catch {
            appendRemoteLog(failureText("断开信令", error) + "（本地状态以内核为准）")
        }
        remoteAlert = nil
        await refresh()
        showNotice("协助会话已结束")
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

    private func handleEvent(_ event: EngineEvent) async {
        switch event.type {
        case "pairRequested":
            await refresh()
        case "pairCompleted":
            let accepted = event.payload["accepted"]?.boolValue ?? false
            let message = event.payload["message"]?.stringValue ?? ""
            showNotice(accepted ? "配对成功，设备已在线" : "配对失败：\(message)")
            await refresh()
        case "unpairCompleted":
            let ok = event.payload["ok"]?.boolValue ?? false
            let message = event.payload["message"]?.stringValue ?? ""
            showNotice(ok ? "已解除配对" : "解除配对失败：\(message)")
            await refresh()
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
            appendRemoteLog("对方已接受协助，会话进行中（画面媒体未接）")
            showNotice("协助会话已建立")
            await refresh()
        case "remoteRejected":
            appendRemoteLog("对方拒绝了协助请求")
            showNotice("对方拒绝了协助请求")
            await refresh()
        case "remoteEnded", "remoteRequestExpired", "remoteRequestRejected":
            let message = event.payload["message"]?.stringValue ?? ""
            appendRemoteLog("协助会话已结束\(message.isEmpty ? "" : "：\(message)")")
            remoteAlert = nil
            await refresh()
        case "remoteInput":
            // 门控通过的键鼠事件交平台注入层；本壳注入未接，
            // 只记一次日志如实标注，不假装已操作。
            if !remoteInputLogged {
                remoteInputLogged = true
                appendRemoteLog("收到对方操作事件（本机注入未接，未执行）")
            }
        case "progress":
            if let fileId = event.payload["fileId"]?.stringValue {
                let done = event.payload["doneBytes"]?.intValue ?? 0
                let total = event.payload["totalBytes"]?.intValue ?? 0
                transferProgress[fileId] = [Int64(done), Int64(total)]
            }
        case "deviceDiscovered":
            let deviceId = event.payload["device"]?["info"]?["deviceId"]?.stringValue
            if let deviceId, !discovered.contains(where: { $0.deviceId == deviceId }) {
                await refresh()
            }
        case "peersChanged", "peerPaired", "peerRemoved",
             "messageAdded", "messagesDeleted", "receiptsUpdated",
             "reactionsChanged", "messageStateChanged", "profileReceived",
             "groupSynced", "groupAvatarReceived", "unpairNoticeReceived",
             "fileMessageArrived", "fileCancelled", "fileStateChanged",
             "receiveFinished", "receiveFailed", "deviceExpired",
             "connected", "disconnected", "peerOnline", "peerOffline",
             "peerStatusChanged", "clipboardReceived":
            await refresh()
        default:
            break
        }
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
