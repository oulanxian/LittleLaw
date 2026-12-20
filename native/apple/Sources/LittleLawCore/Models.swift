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
    /// 当前连接模式（内核契约）：lan（局域网直连）/ p2p /
    /// relay（中继）/ offline（离线排队）；旧内核缺失为 nil，
    /// 壳回退 sync.linkKind 口径。routeLabel 为内核给的中文名。
    public var route: String?
    public var routeLabel: String?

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
    /// deviceId -> emoji（sync.setReaction 真状态）。
    public var reactions: [String: String]?
    /// 富文本标注 JSON（紧凑格式 [[type,offset,length,data?]]，
    /// offset/length 为 UTF-16 code unit，与 Dart 一致）。
    public var entities: String?

    public var id: String { msgId }
    public var isSystem: Bool { kind == 5 }
    public var isFileLike: Bool { (kind ?? 0) >= 1 && (kind ?? 0) <= 4 }

    /// 本机存放是否为保险库密文（.llenc 后缀）。默认明文
    /// 保存时为 false，可直接打开/分享；只有用户显式开启
    /// 文件保险库后新接收文件才为 true，须解密导出才可打开。
    public var isEncryptedAtRest: Bool {
        filePath?.hasSuffix(".llenc") == true
    }

    /// 展示/导出用的原文件名：优先 fileName，缺失时取
    /// 本机路径基名并剥掉 .llenc，不把密文后缀带给用户。
    public var displayFileName: String {
        if let fileName, !fileName.isEmpty {
            return fileName.hasSuffix(".llenc")
                ? String(fileName.dropLast(".llenc".count)) : fileName
        }
        guard let filePath, !filePath.isEmpty else { return "文件" }
        let base = (filePath as NSString).lastPathComponent
        return base.hasSuffix(".llenc")
            ? String(base.dropLast(".llenc".count)) : base
    }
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
    /// 本会话实际授予/获得的权限（内核 permissions 子对象，
    /// 缺失为 nil，界面退回本机开关口径，不假装知道对方授予）。
    public var grantedInput: Bool? = nil
    public var grantedClipboard: Bool? = nil
    public var grantedFile: Bool? = nil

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
        let granted = raw["permissions"] ?? raw["grantedPermissions"] ?? .null
        grantedInput = granted["input"]?.boolValue
        grantedClipboard = granted["clipboard"]?.boolValue
        grantedFile = granted["file"]?.boolValue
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

    /// 本机配对信息（pairing.myInfo -> {info{deviceId,deviceName,
    /// platform,certFingerprint,port,deviceModel,certDerBase64}}）。
    /// 组装 OOB 引导包用；certDerBase64 可直接填引导包 certDer
    /// （内核 base64 解码兼容标准/url 字母表）。
    public func myInfo() async throws -> JSONValue {
        let outcome = try await call(method: "pairing.myInfo")
        guard let info = outcome["info"], info["deviceId"]?.stringValue != nil else {
            throw LlcoreError.malformedResult("pairing.myInfo 未返回 info")
        }
        return info
    }

    /// 开始远程邀请（pairing.beginRemoteOffer -> {offerToken}）。
    /// 令牌 10 分钟有效；受邀方 answer 须原样回显此令牌。
    public func beginRemoteOffer() async throws -> String {
        let outcome = try await call(method: "pairing.beginRemoteOffer")
        guard let token = outcome["offerToken"]?.stringValue, !token.isEmpty else {
            throw LlcoreError.malformedResult("pairing.beginRemoteOffer 未返回 offerToken")
        }
        return token
    }

    /// 本机局域网地址候选（pairing.localAddresses
    /// -> {addresses:["IP:端口"],grpcPort}，多网卡列全）。
    /// 设备页/二维码页展示供手动配对核对。
    public func localAddresses() async throws -> (addresses: [String], grpcPort: Int) {
        let outcome = try await call(method: "pairing.localAddresses")
        let addresses = (outcome["addresses"]?.arrayValue ?? [])
            .compactMap { $0.stringValue }
        return (addresses, outcome["grpcPort"]?.intValue ?? 47520)
    }

    /// 生成局域网配对二维码（pairing.makeLanPairCode{addresses?}
    /// -> {kind:"lan",code,addresses,expiresAtMs,ttlSec}）。
    /// 码内含本机局域网 IP:端口（缺省 47520）+ 指纹 +
    /// 一次性令牌，2 分钟有效；addresses 传壳枚举的裸 IP
    /// 或 host:port，空则内核枚举。对方扫码直连本机
    /// gRPC 配对，不经中转。
    public func makeLanPairCode(addresses: [String]) async throws -> JSONValue {
        var params: [String: JSONValue] = [:]
        if !addresses.isEmpty {
            params["addresses"] = .array(addresses.map { .string($0) })
        }
        let outcome = try await call(
            method: "pairing.makeLanPairCode", params: params)
        guard outcome["code"]?.stringValue?.isEmpty == false else {
            throw LlcoreError.malformedResult("pairing.makeLanPairCode 未返回 code")
        }
        return outcome
    }

    /// 撤销局域网配对码（pairing.revokeLanPairCode），
    /// 已展示的码立即失效。
    public func revokeLanPairCode() async throws {
        _ = try await call(method: "pairing.revokeLanPairCode")
    }

    /// 扫到局域网码后直连配对（pairing.acceptLanPairCode{code}
    /// -> {kind:"lan",accepted,message,peerId,peerInfo}）。
    /// 内核并行探测码内地址再串行 PairWithTap（pin 指纹），
    /// 不经中转；同步阻塞约数秒，在引擎队列执行不堵 UI。
    @discardableResult
    public func acceptLanPairCode(code: String) async throws -> JSONValue {
        try await call(
            method: "pairing.acceptLanPairCode",
            params: ["code": .string(code)])
    }

    /// 识别配对码种类（pairing.classifyPairCode{code}
    /// -> {kind:"lan"|"remote"|"unknown"}），扫码自动分流。
    public func classifyPairCode(code: String) async throws -> String {
        let outcome = try await call(
            method: "pairing.classifyPairCode",
            params: ["code": .string(code)])
        return outcome["kind"]?.stringValue ?? "unknown"
    }

    /// 放弃进行中的邀请（pairing.cancelRemoteOffer）。
    public func cancelRemoteOffer() async throws {
        _ = try await call(method: "pairing.cancelRemoteOffer")
    }

    /// 应用对方 offer 引导包入账（pairing.acceptRemoteOffer{blob}
    /// -> {peer}）。带外信任锚，无需 PIN；过期/自配对/指纹
    /// 不符由内核拒绝并抛错。
    @discardableResult
    public func acceptRemoteOffer(blob: String) async throws -> JSONValue {
        try await call(
            method: "pairing.acceptRemoteOffer",
            params: ["blob": .string(blob)])
    }

    /// 应用对方 answer 引导包入账（pairing.acceptRemoteAnswer{blob}
    /// -> {peer}）。须有进行中的邀请且令牌回显匹配。
    @discardableResult
    public func acceptRemoteAnswer(blob: String) async throws -> JSONValue {
        try await call(
            method: "pairing.acceptRemoteAnswer",
            params: ["blob": .string(blob)])
    }

    /// 应答经中转推回邀请方（rendezvous.sendPairAnswer{to,blob}）。
    /// 加密用 offer 原始令牌；未连中转抛错，调用方改直连/人工。
    public func sendPairAnswer(to deviceId: String, blob: String) async throws {
        _ = try await call(
            method: "rendezvous.sendPairAnswer",
            params: ["to": .string(deviceId), "blob": .string(blob)])
    }

    /// 应答直连回传邀请方（pairing.deliverAnswerAt，异步：
    /// outcome {status:"started"}，完成经 answerDeliveryResult
    /// 事件回报；连接 pin 邀请方指纹）。
    @discardableResult
    public func deliverAnswerAt(
        host: String, port: Int, answerBlob: String, fingerprint: String
    ) async throws -> JSONValue {
        try await call(
            method: "pairing.deliverAnswerAt",
            params: [
                "host": .string(host),
                "port": .number(Double(port)),
                "answerBlob": .string(answerBlob),
                "expectedFingerprint": .string(fingerprint),
            ])
    }

    /// 手动 IP 配对：按 host:port 直连发起配对
    /// （pairing.requestPair{host,port}，异步，完成经
    /// pairCompleted 事件；对方弹窗核对安全码）。
    /// 发现不到设备时的兜底入口，不依赖 UDP 发现。
    @discardableResult
    public func requestPairAt(host: String, port: Int) async throws -> JSONValue {
        try await call(
            method: "pairing.requestPair",
            params: [
                "host": .string(host),
                "port": .number(Double(port)),
            ])
    }

    /// 向指定主机单播宣告探测（engine.probeDevice{host}，
    /// 触发对方回执，手动 IP 场景先探后配）。
    public func probeDevice(host: String) async throws {
        _ = try await call(
            method: "engine.probeDevice",
            params: ["host": .string(host)])
    }

    /// 发私聊文本（sync.sendText{peerId,text}）。transport 模式真投递：
    /// outcome {message,ok,linkKind,online}，离线落库排队补投。
    @discardableResult
    public func sendText(
        peerId: String, text: String, entities: String = ""
    ) async throws -> JSONValue {
        var params: [String: JSONValue] = [
            "peerId": .string(peerId), "text": .string(text),
        ]
        if !entities.isEmpty { params["entities"] = .string(entities) }
        return try await call(method: "sync.sendText", params: params)
    }

    /// 发群文本（sync.sendGroupText{groupId,text} -> {message,ok}）。
    @discardableResult
    public func sendGroupText(
        groupId: String, text: String, entities: String = ""
    ) async throws -> JSONValue {
        var params: [String: JSONValue] = [
            "groupId": .string(groupId), "text": .string(text),
        ]
        if !entities.isEmpty { params["entities"] = .string(entities) }
        return try await call(method: "sync.sendGroupText", params: params)
    }

    /// 表情反应（sync.setReaction{convKey,msgId,emoji}；
    /// emoji 空串 = 取消自己的反应，内核口径）。
    public func setReaction(convKey: String, msgId: String, emoji: String) async throws {
        _ = try await call(
            method: "sync.setReaction",
            params: [
                "convKey": .string(convKey),
                "msgId": .string(msgId),
                "emoji": .string(emoji),
            ])
    }

    /// 编辑自己发的文本（sync.editMessage{msgId,text,entities}）。
    public func editMessage(msgId: String, text: String, entities: String) async throws {
        _ = try await call(
            method: "sync.editMessage",
            params: [
                "msgId": .string(msgId),
                "text": .string(text),
                "entities": .string(entities),
            ])
    }

    /// 删除消息（sync.deleteMessages/deleteGroupMessages，
    /// 同步给对方，非仅本地删除）。
    public func deleteMessages(
        peerId: String?, groupId: String?, msgIds: [String]
    ) async throws {
        let ids = JSONValue.array(msgIds.map { .string($0) })
        if let groupId, !groupId.isEmpty {
            _ = try await call(
                method: "sync.deleteGroupMessages",
                params: ["groupId": .string(groupId), "msgIds": ids])
        } else if let peerId, !peerId.isEmpty {
            _ = try await call(
                method: "sync.deleteMessages",
                params: ["peerId": .string(peerId), "msgIds": ids])
        } else {
            throw LlcoreError.invalidArgument
        }
    }

    /// 全局搜索消息（store.searchMessages{query,limit} -> message[]）。
    public func searchMessages(query: String, limit: Int = 100) async throws -> [ChatMessage] {
        try await call(
            method: "store.searchMessages",
            params: [
                "query": .string(query),
                "limit": .number(Double(limit)),
            ],
            as: [ChatMessage].self)
    }

    /// 建群（engine.createGroup{name,memberDeviceIds} -> {group}）。
    @discardableResult
    public func createGroup(name: String, memberIds: [String]) async throws -> JSONValue {
        try await call(
            method: "engine.createGroup",
            params: [
                "name": .string(name),
                "memberDeviceIds": .array(memberIds.map { .string($0) }),
            ])
    }

    public func renameGroup(groupId: String, name: String) async throws {
        _ = try await call(
            method: "engine.renameGroup",
            params: ["groupId": .string(groupId), "name": .string(name)])
    }

    public func leaveGroup(groupId: String) async throws {
        _ = try await call(
            method: "engine.leaveGroup",
            params: ["groupId": .string(groupId)])
    }

    public func dissolveGroup(groupId: String) async throws {
        _ = try await call(
            method: "engine.dissolveGroup",
            params: ["groupId": .string(groupId)])
    }

    /// 接收文件（transfer.receiveFile{peerId,msgId}，
    /// autoAccept 关闭/失败重试时手动拉取）。
    public func receiveFile(peerId: String, msgId: String) async throws {
        _ = try await call(
            method: "transfer.receiveFile",
            params: ["peerId": .string(peerId), "msgId": .string(msgId)])
    }

    /// 解密导出保险库文件（transfer.vaultDecryptExport
    /// {path,outPath} -> {ok,path,bytes}）：把 .llenc 解密为
    /// 明文原格式原名写到 outPath，返回实际落盘路径。
    /// 明文文件不走此入口，直接打开/分享原文件。
    public func decryptExport(
        path: String, destPath: String
    ) async throws -> String {
        let outcome = try await call(
            method: "transfer.vaultDecryptExport",
            params: [
                "path": .string(path),
                "outPath": .string(destPath),
            ])
        if let exported = outcome["path"]?.stringValue, !exported.isEmpty {
            return exported
        }
        if FileManager.default.fileExists(atPath: destPath) {
            return destPath
        }
        throw LlcoreError.malformedResult(
            "transfer.vaultDecryptExport 未返回导出路径")
    }

    /// 一键迁移旧保险库文件（transfer.vaultMigrate
    /// {deleteEncrypted} -> {ok,migratedCount,failedCount,…}）：
    /// 全部 .llenc 解密为明文原名并更新消息 filePath。
    /// 壳传 deleteEncrypted=false 保留密文原件，不擅自删。
    public func vaultMigrate() async throws -> (migrated: Int, failed: Int) {
        let outcome = try await call(
            method: "transfer.vaultMigrate",
            params: ["deleteEncrypted": .bool(false)])
        return (
            migrated: outcome["migratedCount"]?.intValue ?? 0,
            failed: outcome["failedCount"]?.intValue ?? 0)
    }

    /// 转发消息到其他会话（sync.forwardMessage
    /// {msgId,peerId?|groupId?} -> {ok,message,…}）：文本保
    /// entities，文件以明文副本重发（.llenc 内核先解密），
    /// 新 msgId/fileId。文件本体不在本机时内核报错。
    @discardableResult
    public func forwardMessage(
        msgId: String, peerId: String?, groupId: String?
    ) async throws -> JSONValue {
        var params: [String: JSONValue] = ["msgId": .string(msgId)]
        if let groupId, !groupId.isEmpty {
            params["groupId"] = .string(groupId)
        } else if let peerId, !peerId.isEmpty {
            params["peerId"] = .string(peerId)
        } else {
            throw LlcoreError.invalidArgument
        }
        return try await call(
            method: "sync.forwardMessage", params: params)
    }

    /// 取消接收（transfer.cancelReceive{fileId}）。
    public func cancelReceive(fileId: String) async throws {
        _ = try await call(
            method: "transfer.cancelReceive",
            params: ["fileId": .string(fileId)])
    }

    /// 重发失败/排队消息（sync.resendMessage{msgId}）。
    public func resendMessage(msgId: String) async throws {
        _ = try await call(
            method: "sync.resendMessage",
            params: ["msgId": .string(msgId)])
    }

    /// 群剪贴板同步（sync.sendGroupClipboard{groupId,text}）。
    public func sendGroupClipboard(groupId: String, text: String) async throws {
        _ = try await call(
            method: "sync.sendGroupClipboard",
            params: ["groupId": .string(groupId), "text": .string(text)])
    }

    /// 发附件（transfer.sendFile{peerId|groupId,path,caption?,
    /// kind?,durationMs?} -> {message}）。
    /// path 必须是本机可读普通文件；内核算 SHA-256 并落库，
    /// 对方在线直传、离线待上线拉取。transport 未启用时内核报错。
    /// kind 缺省内核按扩展名识别（图片/视频/文件）；语音消息
    /// 必须显式传 kind=4 + durationMs，否则对方只看到普通文件。
    @discardableResult
    public func sendFile(peerId: String?, groupId: String?,
                         path: String, caption: String,
                         kind: Int? = nil,
                         durationMs: Int64 = 0) async throws -> JSONValue {
        var params: [String: JSONValue] = ["path": .string(path)]
        if let groupId, !groupId.isEmpty {
            params["groupId"] = .string(groupId)
        } else if let peerId, !peerId.isEmpty {
            params["peerId"] = .string(peerId)
        }
        if !caption.isEmpty {
            params["caption"] = .string(caption)
        }
        if let kind {
            params["kind"] = .number(Double(kind))
        }
        if durationMs > 0 {
            params["durationMs"] = .number(Double(durationMs))
        }
        return try await call(method: "transfer.sendFile", params: params)
    }

    /// 立即与对端建连（engine.ensureSession{peerId}，transport
    /// 模式；离线排队消息随 Hello 重放补投）。
    public func ensureSession(peerId: String) async throws {
        _ = try await call(
            method: "engine.ensureSession",
            params: ["peerId": .string(peerId)])
    }

    /// 主动断开与对端的直连会话（engine.forceDisconnect{peerId}；
    /// 不解绑，消息改走中继/离线邮箱）。
    public func forceDisconnect(peerId: String) async throws {
        _ = try await call(
            method: "engine.forceDisconnect",
            params: ["peerId": .string(peerId)])
    }

    /// 取消进行中的主动配对请求
    /// （pairing.cancelOutgoingRequest{targetDeviceId}，异步）。
    public func cancelPairRequest(targetDeviceId: String) async throws {
        _ = try await call(
            method: "pairing.cancelOutgoingRequest",
            params: ["targetDeviceId": .string(targetDeviceId)])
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

    /// 申请协助（remote.request{peerId,permissions,mode?,password?,
    /// reason?}）。outcome 带 transportRouted/queuedSignals：
    /// 中转未连时信令排队，调用方必须如实标注，不得假装已发出。
    /// unattendedPassword 非空时走 mode=unattended（对方预先
    /// 设了无人值守密码才通过；本机被控侧设密码的 facade
    /// 入口内核尚未提供，见协助页标注）。
    @discardableResult
    public func remoteRequest(peerId: String,
                              permissions: RemotePermissions,
                              unattendedPassword: String = "",
                              reason: String = "") async throws -> JSONValue {
        var params: [String: JSONValue] = [
            "peerId": .string(peerId),
            "permissions": permissions.jsonObject,
        ]
        if !unattendedPassword.isEmpty {
            params["mode"] = .string("unattended")
            params["password"] = .string(unattendedPassword)
        }
        if !reason.isEmpty {
            params["reason"] = .string(reason)
        }
        return try await call(method: "remote.request", params: params)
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

// MARK: - 远控配置 / 输入 / 公网远控（facade 已有，壳此前未接）

/// 本机显示器（remote.configure 的 displays 项：
/// {id,width,height,scaleMilli,primary}，像素尺寸）。
public struct RemoteDisplay: Equatable, Sendable {
    public var id: Int
    public var width: Int
    public var height: Int
    public var scaleMilli: Int
    public var primary: Bool

    public init(id: Int, width: Int, height: Int,
                scaleMilli: Int, primary: Bool) {
        self.id = id
        self.width = width
        self.height = height
        self.scaleMilli = scaleMilli
        self.primary = primary
    }

    var jsonObject: JSONValue {
        .object([
            "id": .number(Double(id)),
            "width": .number(Double(width)),
            "height": .number(Double(height)),
            "scaleMilli": .number(Double(scaleMilli)),
            "primary": .bool(primary),
        ])
    }
}

/// 公网远控状态（remote.publicState -> {public{...}}，
/// remote.state 亦含 public 子对象）。
/// hostState: idle|waiting|incoming|active；
/// controllerState: idle|dialing|requesting|active|done。
public struct PublicRemoteState: Equatable, Sendable {
    public var publicId: String
    public var relayUrl: String?
    public var aliasStarted: Bool
    public var aliasConnected: Bool
    public var codeIssued: Bool
    public var codeExpiresMs: Int64?
    public var requireClickConfirm: Bool
    public var hostState: String
    public var pendingPeerName: String?
    public var pendingSafetyCode: String?
    public var controllerState: String
    public var controllerTarget: String?
    public var auditCount: Int

    public static let idle = PublicRemoteState(
        publicId: "", relayUrl: nil, aliasStarted: false,
        aliasConnected: false, codeIssued: false, codeExpiresMs: nil,
        requireClickConfirm: true, hostState: "idle",
        pendingPeerName: nil, pendingSafetyCode: nil,
        controllerState: "idle", controllerTarget: nil, auditCount: 0)

    public init(publicId: String, relayUrl: String?,
                aliasStarted: Bool, aliasConnected: Bool,
                codeIssued: Bool, codeExpiresMs: Int64?,
                requireClickConfirm: Bool, hostState: String,
                pendingPeerName: String?, pendingSafetyCode: String?,
                controllerState: String, controllerTarget: String?,
                auditCount: Int) {
        self.publicId = publicId
        self.relayUrl = relayUrl
        self.aliasStarted = aliasStarted
        self.aliasConnected = aliasConnected
        self.codeIssued = codeIssued
        self.codeExpiresMs = codeExpiresMs
        self.requireClickConfirm = requireClickConfirm
        self.hostState = hostState
        self.pendingPeerName = pendingPeerName
        self.pendingSafetyCode = pendingSafetyCode
        self.controllerState = controllerState
        self.controllerTarget = controllerTarget
        self.auditCount = auditCount
    }

    public init(raw: JSONValue) {
        publicId = raw["publicId"]?.stringValue ?? ""
        relayUrl = raw["relayUrl"]?.stringValue
        aliasStarted = raw["aliasStarted"]?.boolValue ?? false
        aliasConnected = raw["aliasConnected"]?.boolValue ?? false
        codeIssued = raw["codeIssued"]?.boolValue ?? false
        codeExpiresMs = raw["codeExpiresMs"]?.intValue.map { Int64($0) }
        requireClickConfirm = raw["requireClickConfirm"]?.boolValue ?? true
        hostState = raw["hostState"]?.stringValue ?? "idle"
        let pending = raw["pendingRequest"] ?? .null
        pendingPeerName = pending["peerName"]?.stringValue
        pendingSafetyCode = pending["safetyCode"]?.stringValue
        controllerState = raw["controllerState"]?.stringValue ?? "idle"
        controllerTarget = raw["controllerTarget"]?.stringValue
        auditCount = raw["auditCount"]?.intValue ?? 0
    }
}

extension LittleLawEngine {
    /// 上报本机能力/显示器/权限上限（remote.configure）。
    /// 引擎启动后必须调一次：不调则内核 displays 为空，
    /// 对方申请时拿不到本机屏幕信息、授权弹窗能力口径
    /// 也只是 platform 缺省推断。capability:
    /// "viewOnly"（iOS）/ "fullControl"（macOS）。
    public func remoteConfigure(
        capability: String, displays: [RemoteDisplay],
        allowedPermissions: RemotePermissions
    ) async throws {
        _ = try await call(
            method: "remote.configure",
            params: [
                "capability": .string(capability),
                "displays": .array(displays.map { $0.jsonObject }),
                "allowedPermissions": allowedPermissions.jsonObject,
            ])
    }

    /// 主控输入事件（remote.sendInput{peerId,event}；event 形状
    /// 见 llcore.h：kind=pointerDown/pointerUp/pointerMove/
    /// wheel/keyDown/keyUp/textInput/clipboard/annotation，
    /// x/y 0..1 归一化）。未授权/ViewOnly 时内核报错、
    /// 零字节上线，调用方如实提示。
    @discardableResult
    public func remoteSendInput(
        peerId: String, event: [String: JSONValue]
    ) async throws -> JSONValue {
        try await call(
            method: "remote.sendInput",
            params: ["peerId": .string(peerId), "event": .object(event)])
    }

    /// 冲刷被节流合并的移动/滚轮输入（remote.flushInput）。
    public func remoteFlushInput() async throws {
        _ = try await call(method: "remote.flushInput")
    }

    /// 公网远控状态（remote.publicState -> {public}）。
    public func remotePublicState() async throws -> PublicRemoteState {
        let outcome = try await call(method: "remote.publicState")
        return PublicRemoteState(raw: outcome["public"] ?? .null)
    }

    /// 开启公网远控被控：发一次性验证码 + 以 9 位 ID 别名
    /// 注册中继（remote.publicEnable）。返回 outcome，
    /// 含 publicId/code/codeExpiresMs/aliasConnected/public。
    /// requireClickConfirm=false 是纯验证码单因子，UI 须明示风险。
    @discardableResult
    public func remotePublicEnable(
        requireClickConfirm: Bool,
        permissions: RemotePermissions
    ) async throws -> JSONValue {
        try await call(
            method: "remote.publicEnable",
            params: [
                "requireClickConfirm": .bool(requireClickConfirm),
                "permissions": permissions.jsonObject,
            ])
    }

    /// 关闭公网远控被控：断会话 + 撤销验证码 + 停别名
    /// （remote.publicDisable）。
    @discardableResult
    public func remotePublicDisable() async throws -> JSONValue {
        try await call(method: "remote.publicDisable")
    }

    /// 刷新验证码，旧码立即失效（remote.publicIssueCode
    /// -> {code,codeExpiresMs,public}）。
    @discardableResult
    public func remotePublicIssueCode() async throws -> JSONValue {
        try await call(method: "remote.publicIssueCode")
    }

    /// 切换是否需要本机点按确认（remote.publicSetClickConfirm）。
    public func remotePublicSetClickConfirm(_ require: Bool) async throws {
        _ = try await call(
            method: "remote.publicSetClickConfirm",
            params: ["requireClickConfirm": .bool(require)])
    }

    /// 订阅 9 位 ID 查在线（remote.publicResolve{deviceId}；
    /// transport 模式 online 为 null，presence 经事件回报）。
    @discardableResult
    public func remotePublicResolve(deviceId: String) async throws -> JSONValue {
        try await call(
            method: "remote.publicResolve",
            params: ["deviceId": .string(deviceId)])
    }

    /// 拨号公网远控（remote.publicRequest{deviceId,code,
    /// permissions}；deviceId 可带空格 "XXX XXX XXX"）。
    @discardableResult
    public func remotePublicRequest(
        deviceId: String, code: String,
        permissions: RemotePermissions
    ) async throws -> JSONValue {
        try await call(
            method: "remote.publicRequest",
            params: [
                "deviceId": .string(deviceId),
                "code": .string(code),
                "permissions": permissions.jsonObject,
            ])
    }

    /// 被控弹窗确认/拒绝公网远控申请
    /// （remote.publicRespond{accept,permissions}）。
    @discardableResult
    public func remotePublicRespond(
        accept: Bool, permissions: RemotePermissions
    ) async throws -> JSONValue {
        try await call(
            method: "remote.publicRespond",
            params: [
                "accept": .bool(accept),
                "permissions": permissions.jsonObject,
            ])
    }

    /// 公网远控主控输入（remote.publicSendInput{event}，
    /// event 形状同 remote.sendInput）。
    @discardableResult
    public func remotePublicSendInput(
        event: [String: JSONValue]
    ) async throws -> JSONValue {
        try await call(
            method: "remote.publicSendInput",
            params: ["event": .object(event)])
    }

    /// 断开公网远控（remote.publicEnd：主控取消/断开或
    /// 被控熔断，幂等）。
    @discardableResult
    public func remotePublicEnd() async throws -> JSONValue {
        try await call(method: "remote.publicEnd")
    }

    /// 公网远控审计记录（remote.publicAudit -> {audit[]}）。
    public func remotePublicAudit() async throws -> [JSONValue] {
        let outcome = try await call(method: "remote.publicAudit")
        return outcome["audit"]?.arrayValue ?? []
    }
}

// MARK: - 通话 / 远控画面帧（与内核侧并行开发的约定方法名）
//
// 约定名与内核并行实现已对齐（facade_ffi.rs dispatch_call /
// dispatch_remote_media 同名同形，含 dataBase64/startedAtMs
// 别名）；以下包装按约定形状解析：
//   call.request{peerId,video} -> {call{...},transportRouted?}
//   call.respond{peerId,accept} / call.end{peerId}
//   call.state -> {call{state,peerId,video,startedAtMs}}
//   事件（module=call）：callRequested{peerId,peerName,video}/
//     callAccepted/callRejected/callEnded{message}
//     （另兼容 sync 层已有的 callOfferReceived/
//     callAnswerReceived/callEndReceived 事件名）
//   remote.frameLatest{peerId} -> {frame{width,height,
//     format:"jpeg"|"png",dataBase64,atMs}|null}
//   remote.frameStop{peerId}
// 调用失败时 UI 必须如实报错并保留完整界面，
// 不得假装已接通/有画面。

/// 通话状态（call.state 的 call 子对象；state:
/// idle|outgoing|incoming|active）。
public struct CallStateInfo: Equatable, Sendable {
    public var state: String
    public var peerId: String?
    public var video: Bool
    public var startedAtMs: Int64?
    /// 结束/失败原因（内核 reason/message，idle 时可能带；
    /// 拨打失败/被拒/超时靠它给用户明确提示，不猜）。
    public var reason: String?

    public static let idle = CallStateInfo(
        state: "idle", peerId: nil, video: false, startedAtMs: nil)

    public init(state: String, peerId: String?,
                video: Bool, startedAtMs: Int64?,
                reason: String? = nil) {
        self.state = state
        self.peerId = peerId
        self.video = video
        self.startedAtMs = startedAtMs
        self.reason = reason
    }

    public init(raw: JSONValue) {
        state = raw["state"]?.stringValue ?? "idle"
        peerId = raw["peerId"]?.stringValue
        video = raw["video"]?.boolValue ?? false
        startedAtMs = raw["startedAtMs"]?.intValue.map { Int64($0) }
        reason = raw["reason"]?.stringValue
            ?? raw["message"]?.stringValue
    }
}

/// 一帧远控画面（remote.frameLatest 的 frame 子对象）。
public struct RemoteFrame: Equatable, Sendable {
    public var width: Int
    public var height: Int
    public var format: String
    public var dataBase64: String
    public var atMs: Int64?

    public init?(raw: JSONValue) {
        // frameLatest 用 dataBase64，媒体帧事件用
        // payloadBase64，同义都认。
        guard let data = raw["dataBase64"]?.stringValue
                ?? raw["payloadBase64"]?.stringValue,
              !data.isEmpty else {
            return nil
        }
        width = raw["width"]?.intValue ?? 0
        height = raw["height"]?.intValue ?? 0
        // frameLatest 形状 format:"jpeg"；媒体帧事件侧
        // 同义字段叫 codec，两边都认，避免格式漂移误判。
        format = raw["format"]?.stringValue
            ?? raw["codec"]?.stringValue ?? "jpeg"
        dataBase64 = data
        atMs = raw["atMs"]?.intValue.map { Int64($0) }
            ?? raw["timestampMs"]?.intValue.map { Int64($0) }
    }
}

extension LittleLawEngine {
    /// 发起通话（约定 call.request{peerId,video}）。
    @discardableResult
    public func callRequest(peerId: String, video: Bool) async throws -> JSONValue {
        try await call(
            method: "call.request",
            params: ["peerId": .string(peerId), "video": .bool(video)])
    }

    /// 接听/拒绝通话（约定 call.respond{peerId,accept}）。
    @discardableResult
    public func callRespond(peerId: String, accept: Bool) async throws -> JSONValue {
        try await call(
            method: "call.respond",
            params: ["peerId": .string(peerId), "accept": .bool(accept)])
    }

    /// 挂断/取消通话（约定 call.end{peerId}，幂等）。
    @discardableResult
    public func callEnd(peerId: String) async throws -> JSONValue {
        try await call(
            method: "call.end", params: ["peerId": .string(peerId)])
    }

    /// 通话状态（约定 call.state -> {call{...}}）。
    public func callState() async throws -> CallStateInfo {
        let outcome = try await call(method: "call.state")
        return CallStateInfo(raw: outcome["call"] ?? .null)
    }

    /// 静音开关同步内核（call.setMuted{muted}；内核据此
    /// 丢弃上行音频帧，壳本地开关与内核状态一致）。
    public func callSetMuted(_ muted: Bool) async throws {
        _ = try await call(
            method: "call.setMuted", params: ["muted": .bool(muted)])
    }

    /// 摄像头开关同步内核（call.setCameraOff{cameraOff}）。
    public func callSetCameraOff(_ cameraOff: Bool) async throws {
        _ = try await call(
            method: "call.setCameraOff",
            params: ["cameraOff": .bool(cameraOff)])
    }

    /// 拉取最新一帧远控画面（约定 remote.frameLatest{peerId}
    /// -> {frame|null}；无新帧返回 nil，不是错误）。
    public func remoteFrameLatest(peerId: String) async throws -> RemoteFrame? {
        let outcome = try await call(
            method: "remote.frameLatest",
            params: ["peerId": .string(peerId)])
        guard let frame = outcome["frame"], frame != .null else {
            return nil
        }
        return RemoteFrame(raw: frame)
    }

    /// 停止画面帧推送（约定 remote.frameStop{peerId}）。
    public func remoteFrameStop(peerId: String) async throws {
        _ = try await call(
            method: "remote.frameStop",
            params: ["peerId": .string(peerId)])
    }

    /// 通话媒体帧上行（call.sendMediaFrame{kind,codec,
    /// payloadBase64}）：音频 kind="audio" codec="pcm16"
    /// （16kHz 单声道小端 PCM16 分片）；视频 kind="video"
    /// codec="jpeg"（前摄 JPEG 帧，带 width/height）。
    /// 内核封 LLCM 信封投递对端并做静音/关摄像头门控；
    /// 对端以 callMediaFrame 事件收到同形状字段。
    /// 高频调用（音频约 50/s）：失败由调用方计数节流
    /// 提示，不得逐帧刷 toast；dropped（未在通话/静音）
    /// 内核以 accepted=false 回报，不是错误。
    @discardableResult
    public func callSendMediaFrame(
        kind: String, codec: String, payloadBase64: String,
        width: Int = 0, height: Int = 0
    ) async throws -> JSONValue {
        var params: [String: JSONValue] = [
            "kind": .string(kind),
            "codec": .string(codec),
            "payloadBase64": .string(payloadBase64),
        ]
        if width > 0 { params["width"] = .number(Double(width)) }
        if height > 0 { params["height"] = .number(Double(height)) }
        if kind == "video" { params["keyframe"] = .bool(true) }
        return try await call(method: "call.sendMediaFrame", params: params)
    }

    /// 被控画面帧上行（remote.sendMediaFrame{codec:"jpeg",
    /// keyframe:true,sequence,width,height,payloadBase64}）：
    /// 壳截屏缩放编码 JPEG 后逐帧注入，内核自动投递
    /// 主控端，主控以 remote.frameLatest 拉到 format="jpeg"
    /// 最新帧。sequence 必须 >=1 且单调递增（壳侧计数）。
    @discardableResult
    public func remoteSendMediaFrame(
        codec: String = "jpeg", keyframe: Bool = true,
        sequence: Int64, width: Int, height: Int,
        payloadBase64: String
    ) async throws -> JSONValue {
        try await call(
            method: "remote.sendMediaFrame",
            params: [
                "codec": .string(codec),
                "keyframe": .bool(keyframe),
                "sequence": .number(Double(sequence)),
                "width": .number(Double(width)),
                "height": .number(Double(height)),
                "payloadBase64": .string(payloadBase64),
            ])
    }

    /// 远控画面画质/帧率（remote.mediaConfigure{width,height,
    /// maxFps}，内核媒体管线据此编码/限帧）。旧内核无此方法
    /// 时抛错，调用方如实提示，不假装已生效。
    public func remoteMediaConfigure(
        width: Int, height: Int, maxFps: Int
    ) async throws {
        _ = try await call(
            method: "remote.mediaConfigure",
            params: [
                "width": .number(Double(width)),
                "height": .number(Double(height)),
                "maxFps": .number(Double(maxFps)),
            ])
    }
}
