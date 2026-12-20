import Foundation

/// 形状稳定的高频结果结构体，字段名与 llcore.h 方法表逐字一致
/// （camelCase）。真数据批：六页（工作台/设备/消息/文件/协助/设置）
/// 全部从 facade 拉，不再有骨架占位数据；空库就是真实空状态。

/// engine.info 结果。transport 五字段只在 transport 模式出现
/// （transportRunning / discoveryPort / discoveryEnabled /
/// rendezvousConnected / onlinePeerIds），sans-IO 时缺失为 nil。
public struct EngineInfo: Codable, Equatable, Sendable {
    public var abiVersion: Int
    public var deviceId: String
    public var deviceName: String
    public var deviceModel: String?
    public var fingerprint: String
    public var certPem: String?
    public var grpcPort: Int
    public var dataDir: String?
    public var vaultEnabled: Bool
    public var transportRunning: Bool?
    public var discoveryPort: Int?
    public var discoveryEnabled: Bool?
    public var rendezvousConnected: Bool?
    public var onlinePeerIds: [String]?
}

/// store peer 字段（头文件 peer 字段表）。可选字段给足容错：
/// 旧库直读时个别字段可能缺失，解码失败会整表空白，比缺字段更糟。
/// 不解码 token / certDerBase64：壳 UI 不需要，也不该把令牌带进界面层。
public struct Peer: Codable, Equatable, Identifiable, Sendable {
    public var deviceId: String
    public var deviceName: String
    public var platform: String?
    public var certFingerprint: String?
    public var deviceModel: String?
    public var isSelfDevice: Bool?
    public var lastHost: String?
    public var lastPort: Int?
    public var pairedAtMs: Int64?
    public var lastSeenMs: Int64?

    public var id: String { deviceId }
    public var isMine: Bool { isSelfDevice ?? false }
    /// 显示名：库里名字为空时退化为短 ID，不编名字。
    public var displayName: String {
        deviceName.isEmpty ? String(deviceId.prefix(8)) + "…" : deviceName
    }
}

/// store group 字段（id/name/createdAtMs/memberIds）。
public struct GroupInfo: Codable, Equatable, Identifiable, Sendable {
    public var id: String
    public var name: String
    public var createdAtMs: Int64?
    public var memberIds: [String]?
}

/// store.conversationSummaries 结果项。kind 是 message.kind 整数
/// （0 文本 1 图片 2 文件 3 视频 4 语音 5 系统），不是字符串。
public struct ConversationSummary: Codable, Equatable, Identifiable, Sendable {
    public var convId: String
    public var kind: Int?
    public var text: String?
    public var fileName: String?
    public var atMs: Int64?
    public var senderId: String?
    public var unread: Int?

    public var id: String { convId }
}

/// store message 字段（头文件 message 字段表）。
/// kind：0 文本 1 图片 2 文件 3 视频 4 语音 5 系统；
/// sendState：0 已送达 1 发送中 2 失败 3 已入队待投递；
/// fileState：0 无 1 待传输 2 传输中 3 已完成 4 失败。
public struct ChatMessage: Codable, Equatable, Identifiable, Sendable {
    public var msgId: String
    public var convId: String
    public var senderId: String
    public var lamport: Int64?
    public var createdAtMs: Int64?
    public var kind: Int?
    public var text: String?
    public var fileId: String?
    public var fileName: String?
    public var fileSize: Int64?
    public var fileSha256: String?
    public var filePath: String?
    public var fileState: Int?
    public var durationMs: Int64?
    public var read: Bool?
    public var sendState: Int?
    public var edited: Bool?

    public var id: String { msgId }
    public var isSystem: Bool { kind == 5 }
    public var isFileLike: Bool { (kind ?? 0) >= 1 && (kind ?? 0) <= 4 }
}

/// store.fileStorageStats 结果 {count, bytes}。
public struct FileStorageStats: Codable, Equatable, Sendable {
    public var count: Int64
    public var bytes: Int64
}

/// discovery.current 的 device 项：{info{...}, host, port, lastSeenMs}。
public struct DiscoveredDevice: Equatable, Identifiable, Sendable {
    public var deviceId: String
    public var deviceName: String
    public var platform: String?
    public var deviceModel: String?
    public var certFingerprint: String?
    public var host: String
    public var port: Int
    public var lastSeenMs: Int64?

    public var id: String { deviceId }
    public var displayName: String {
        deviceName.isEmpty ? String(deviceId.prefix(8)) + "…" : deviceName
    }

    public init(raw: JSONValue) {
        let info = raw["info"] ?? .null
        deviceId = info["deviceId"]?.stringValue ?? ""
        deviceName = info["deviceName"]?.stringValue ?? ""
        platform = info["platform"]?.stringValue
        deviceModel = info["deviceModel"]?.stringValue
        certFingerprint = info["certFingerprint"]?.stringValue
        host = raw["host"]?.stringValue ?? ""
        port = raw["port"]?.intValue ?? info["port"]?.intValue ?? 0
        lastSeenMs = raw["lastSeenMs"]?.intValue.map { Int64($0) }
    }
}

/// pairing.pendingRequests 的挂起配对请求（pending 项）：
/// {requestId, requester{deviceId,deviceName,platform,certFingerprint,
/// port,protocolVersion,deviceModel}, pin, host, deadlineMs}。
public struct PendingPairRequest: Equatable, Identifiable, Sendable {
    public var requestId: String
    public var requesterId: String
    public var requesterName: String
    public var requesterPlatform: String?
    public var requesterModel: String?
    public var requesterFingerprint: String?
    public var pin: String?
    public var host: String?
    public var deadlineMs: Int64?

    public var id: String { requestId }
    public var displayName: String {
        requesterName.isEmpty ? "未知设备" : requesterName
    }

    public init(raw: JSONValue) {
        if let value = raw["requestId"]?.stringValue {
            requestId = value
        } else if let value = raw["requestId"]?.intValue {
            requestId = String(value)
        } else {
            requestId = ""
        }
        let requester = raw["requester"] ?? .null
        requesterId = requester["deviceId"]?.stringValue ?? ""
        requesterName = requester["deviceName"]?.stringValue ?? ""
        requesterPlatform = requester["platform"]?.stringValue
        requesterModel = requester["deviceModel"]?.stringValue
        requesterFingerprint = requester["certFingerprint"]?.stringValue
        pin = raw["pin"]?.stringValue
        host = raw["host"]?.stringValue
        deadlineMs = raw["deadlineMs"]?.intValue.map { Int64($0) }
    }
}

/// remote 权限四件套（remote.request/respond 的 permissions）：
/// {view, input, clipboard, file}。input=false 申请/授予 viewOnly。
public struct RemotePermissions: Equatable, Sendable {
    public var view: Bool
    public var input: Bool
    public var clipboard: Bool
    public var file: Bool

    public init(view: Bool = true, input: Bool = false,
                clipboard: Bool = true, file: Bool = true) {
        self.view = view
        self.input = input
        self.clipboard = clipboard
        self.file = file
    }

    var jsonObject: JSONValue {
        .object([
            "view": .bool(view),
            "input": .bool(input),
            "clipboard": .bool(clipboard),
            "file": .bool(file),
        ])
    }
}

/// remote.state 结果的 remote 对象子集：
/// {state:idle|requesting|incoming|active, role, peerId, capability,
/// pendingRequest{peerName,safetyCode,deadlineMs}, queuedSignals,
/// transportRouted}。
public struct RemoteStateInfo: Equatable, Sendable {
    public var state: String
    public var role: String?
    public var peerId: String?
    public var capability: String?
    public var pendingPeerName: String?
    public var pendingSafetyCode: String?
    public var pendingDeadlineMs: Int64?
    public var queuedSignals: Int
    public var transportRouted: Bool

    public static let idle = RemoteStateInfo(
        state: "idle", role: nil, peerId: nil, capability: nil,
        pendingPeerName: nil, pendingSafetyCode: nil,
        pendingDeadlineMs: nil, queuedSignals: 0, transportRouted: true)

    public init(state: String, role: String?, peerId: String?,
                capability: String?, pendingPeerName: String?,
                pendingSafetyCode: String?, pendingDeadlineMs: Int64?,
                queuedSignals: Int, transportRouted: Bool) {
        self.state = state
        self.role = role
        self.peerId = peerId
        self.capability = capability
        self.pendingPeerName = pendingPeerName
        self.pendingSafetyCode = pendingSafetyCode
        self.pendingDeadlineMs = pendingDeadlineMs
        self.queuedSignals = queuedSignals
        self.transportRouted = transportRouted
    }

    public init(raw: JSONValue) {
        state = raw["state"]?.stringValue ?? "idle"
        role = raw["role"]?.stringValue
        peerId = raw["peerId"]?.stringValue
        capability = raw["capability"]?.stringValue
        let pending = raw["pendingRequest"] ?? .null
        pendingPeerName = pending["peerName"]?.stringValue
        pendingSafetyCode = pending["safetyCode"]?.stringValue
        pendingDeadlineMs = pending["deadlineMs"]?.intValue.map { Int64($0) }
        queuedSignals = raw["queuedSignals"]?.intValue ?? 0
        transportRouted = raw["transportRouted"]?.boolValue ?? true
    }
}

extension LittleLawEngine {
    public func info() async throws -> EngineInfo {
        try await call(method: "engine.info", as: EngineInfo.self)
    }

    /// 已配对对端全表（store.allPeers，裸数组结果）。
    public func allPeers() async throws -> [Peer] {
        try await call(method: "store.allPeers", as: [Peer].self)
    }

    /// 群组全表（store.allGroups，裸数组结果）。
    public func allGroups() async throws -> [GroupInfo] {
        try await call(method: "store.allGroups", as: [GroupInfo].self)
    }

    /// 会话摘要（store.conversationSummaries，裸数组结果）。
    public func conversationSummaries(myDeviceId: String) async throws -> [ConversationSummary] {
        try await call(
            method: "store.conversationSummaries",
            params: ["myDeviceId": .string(myDeviceId)],
            as: [ConversationSummary].self)
    }

    /// 某会话消息（store.listMessages，旧->新，裸数组结果）。
    public func listMessages(convId: String, limit: Int = 200) async throws -> [ChatMessage] {
        try await call(
            method: "store.listMessages",
            params: ["convId": .string(convId), "limit": .number(Double(limit))],
            as: [ChatMessage].self)
    }

    /// 文件消息全表（store.listFileMessages，新->旧，裸数组结果）。
    public func listFileMessages(limit: Int = 200) async throws -> [ChatMessage] {
        try await call(
            method: "store.listFileMessages",
            params: ["limit": .number(Double(limit))],
            as: [ChatMessage].self)
    }

    /// 已收文件占用（store.fileStorageStats）。
    public func fileStorageStats() async throws -> FileStorageStats {
        try await call(method: "store.fileStorageStats", as: FileStorageStats.self)
    }

    /// 挂起配对请求（回放语义：启动/回前台都要拉，订阅晚到不丢弹窗）。
    public func pendingPairRequests() async throws -> [PendingPairRequest] {
        let outcome = try await call(method: "pairing.pendingRequests")
        return (outcome["pending"]?.arrayValue ?? [])
            .map { PendingPairRequest(raw: $0) }
            .filter { !$0.requestId.isEmpty }
    }

    /// 局域网发现表（discovery.current -> {devices[]}）。
    /// transport 未启用时是 sans-IO 空表，真实为空、不是错误。
    public func discoveredDevices() async throws -> [DiscoveredDevice] {
        let outcome = try await call(method: "discovery.current")
        return (outcome["devices"]?.arrayValue ?? [])
            .map { DiscoveredDevice(raw: $0) }
            .filter { !$0.deviceId.isEmpty }
    }

    /// 链路类型：direct（直连）/ mailbox（离线邮箱）/ offline。
    public func linkKind(peerId: String) async throws -> String {
        let outcome = try await call(
            method: "sync.linkKind", params: ["peerId": .string(peerId)])
        return outcome["kind"]?.stringValue ?? "offline"
    }

    /// 与某对端的安全码（pairing.pinFor{peerFingerprint} -> {pin}）。
    public func pinFor(peerFingerprint: String) async throws -> String {
        let outcome = try await call(
            method: "pairing.pinFor",
            params: ["peerFingerprint": .string(peerFingerprint)])
        return outcome["pin"]?.stringValue ?? ""
    }

    /// 向已发现设备发起配对（pairing.requestPair{deviceId}，异步：
    /// outcome {status:"started"}，完成经 pairCompleted 事件回报）。
    @discardableResult
    public func requestPair(deviceId: String) async throws -> JSONValue {
        try await call(
            method: "pairing.requestPair",
            params: ["deviceId": .string(deviceId)])
    }

    /// 接受/拒绝挂起配对请求（pairing.respond{requestId,accept}）。
    @discardableResult
    public func respondPair(requestId: String, accept: Bool) async throws -> JSONValue {
        try await call(
            method: "pairing.respond",
            params: ["requestId": .string(requestId), "accept": .bool(accept)])
    }

    /// 解除配对（pairing.unpairLocal{deviceId}，异步，完成经
    /// unpairCompleted 事件）。
    @discardableResult
    public func unpairLocal(deviceId: String) async throws -> JSONValue {
        try await call(
            method: "pairing.unpairLocal",
            params: ["deviceId": .string(deviceId)])
    }

    /// 发私聊文本（sync.sendText{peerId,text}）。transport 模式真投递：
    /// outcome {message,ok,linkKind,online}，离线落库排队补投。
    @discardableResult
    public func sendText(peerId: String, text: String) async throws -> JSONValue {
        try await call(
            method: "sync.sendText",
            params: ["peerId": .string(peerId), "text": .string(text)])
    }

    /// 发群文本（sync.sendGroupText{groupId,text} -> {message,ok}）。
    @discardableResult
    public func sendGroupText(groupId: String, text: String) async throws -> JSONValue {
        try await call(
            method: "sync.sendGroupText",
            params: ["groupId": .string(groupId), "text": .string(text)])
    }

    /// 发附件（transfer.sendFile{peerId|groupId,path,caption?} -> {message}）。
    /// path 必须是本机可读普通文件；内核算 SHA-256 并落库，
    /// 对方在线直传、离线待上线拉取。transport 未启用时内核报错。
    @discardableResult
    public func sendFile(peerId: String?, groupId: String?,
                         path: String, caption: String) async throws -> JSONValue {
        var params: [String: JSONValue] = ["path": .string(path)]
        if let groupId, !groupId.isEmpty {
            params["groupId"] = .string(groupId)
        } else if let peerId, !peerId.isEmpty {
            params["peerId"] = .string(peerId)
        }
        if !caption.isEmpty {
            params["caption"] = .string(caption)
        }
        return try await call(method: "transfer.sendFile", params: params)
    }

    /// 打开会话清未读（sync.markRead{convKey}，convKey 为 peerId 或 groupId）。
    @discardableResult
    public func markRead(convKey: String) async throws -> JSONValue {
        try await call(
            method: "sync.markRead", params: ["convKey": .string(convKey)])
    }

    /// 同步剪贴板文本到对端（sync.sendClipboard{peerId,text}）。
    @discardableResult
    public func sendClipboard(peerId: String, text: String) async throws -> JSONValue {
        try await call(
            method: "sync.sendClipboard",
            params: ["peerId": .string(peerId), "text": .string(text)])
    }

    /// 申请协助（remote.request{peerId,permissions}）。outcome 带
    /// transportRouted/queuedSignals：中转未连时信令排队，
    /// 调用方必须如实标注，不得假装已发出。
    @discardableResult
    public func remoteRequest(peerId: String,
                              permissions: RemotePermissions) async throws -> JSONValue {
        try await call(
            method: "remote.request",
            params: ["peerId": .string(peerId),
                     "permissions": permissions.jsonObject])
    }

    /// 授权/拒绝协助申请（remote.respond{peerId,accept,permissions}，
    /// accept 时按 permissions 收紧授予，input=false 降 viewOnly）。
    @discardableResult
    public func remoteRespond(peerId: String, accept: Bool,
                              permissions: RemotePermissions) async throws -> JSONValue {
        try await call(
            method: "remote.respond",
            params: ["peerId": .string(peerId), "accept": .bool(accept),
                     "permissions": permissions.jsonObject])
    }

    /// 断开/取消协助（remote.end{peerId}，幂等）。
    @discardableResult
    public func remoteEnd(peerId: String) async throws -> JSONValue {
        try await call(
            method: "remote.end", params: ["peerId": .string(peerId)])
    }

    /// 远控双状态机当前状态（remote.state -> {remote{...}}）。
    public func remoteState() async throws -> RemoteStateInfo {
        let outcome = try await call(method: "remote.state")
        return RemoteStateInfo(raw: outcome["remote"] ?? .null)
    }
}
