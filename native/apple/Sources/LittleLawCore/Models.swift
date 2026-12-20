import Foundation

/// 形状稳定的高频结果结构体，字段名与 llcore.h 方法表一致（camelCase）。
/// 骨架只覆盖 UI 首屏需要的几项；其余方法先走 JSONValue 透传，
/// 接真实数据时逐个补强类型，不要一次性猜全字段。

/// engine.info 结果。transport 五字段只在 transport 模式出现
/// （llcore.h：transportRunning / discoveryPort / discoveryEnabled /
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
    /// 是否「我的设备」（同账号多设备），区别于好友设备。
    public var isMine: Bool { isSelfDevice ?? false }
}

/// store.conversationSummaries 结果项。
public struct ConversationSummary: Codable, Equatable, Identifiable, Sendable {
    public var convId: String
    public var kind: String?
    public var text: String?
    public var fileName: String?
    public var atMs: Int64?
    public var senderId: String?
    public var unread: Int?

    public var id: String { convId }
}

/// pairing.pendingRequests 的挂起配对请求（pending 项）。
/// 字段按头文件 pairRequested 事件 pending{requestId,requester,pin,
/// host,deadlineMs} 推定，requester 内部形状未在头文件展开，
/// 骨架只取能确定的标量，其余保留在 raw 里待真机联调时对齐。
public struct PendingPairRequest: Equatable, Identifiable, Sendable {
    public var requestId: String
    public var pin: String?
    public var host: String?
    public var deadlineMs: Int64?
    public var raw: JSONValue

    public var id: String { requestId }

    public init(raw: JSONValue) {
        self.raw = raw
        // requestId 可能是字符串或数字，两种都容忍。
        if let value = raw["requestId"]?.stringValue {
            self.requestId = value
        } else if let value = raw["requestId"]?.intValue {
            self.requestId = String(value)
        } else {
            self.requestId = UUID().uuidString
        }
        self.pin = raw["pin"]?.stringValue
        self.host = raw["host"]?.stringValue
        self.deadlineMs = raw["deadlineMs"]?.intValue.map { Int64($0) }
    }
}

extension LittleLawEngine {
    /// engine.info 强类型版。
    public func info() async throws -> EngineInfo {
        try await call(method: "engine.info", as: EngineInfo.self)
    }

    /// 已配对对端全表（store.allPeers，裸数组结果）。
    public func allPeers() async throws -> [Peer] {
        try await call(method: "store.allPeers", as: [Peer].self)
    }

    /// 会话摘要（store.conversationSummaries）。
    public func conversationSummaries(myDeviceId: String) async throws -> [ConversationSummary] {
        try await call(
            method: "store.conversationSummaries",
            params: ["myDeviceId": .string(myDeviceId)],
            as: [ConversationSummary].self)
    }

    /// 拉取挂起配对请求（回放语义：App 启动/回前台/订阅建立后调用，
    /// 避免重演「配对请求不弹窗」类丢事件问题）。
    public func pendingPairRequests() async throws -> [PendingPairRequest] {
        let outcome = try await call(method: "pairing.pendingRequests")
        return (outcome["pending"]?.arrayValue ?? [])
            .map { PendingPairRequest(raw: $0) }
    }

    /// 链路类型：direct（直连）/ mailbox（离线邮箱）/ offline。
    public func linkKind(peerId: String) async throws -> String {
        let outcome = try await call(
            method: "sync.linkKind", params: ["peerId": .string(peerId)])
        return outcome["kind"]?.stringValue ?? "offline"
    }
}
