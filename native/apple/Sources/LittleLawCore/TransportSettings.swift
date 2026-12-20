import Foundation

/// 内核 transport（真节点）配置，字段与 llcore.h
/// `llcore_engine_create` 的 `transport{...}` 一一对应：
/// enabled / grpcPort / bindIp / discoveryPort / discoveryEnabled /
/// discoveryTargets / includeLoopbackScan / announceIntervalMs /
/// scanIntervalMs / heartbeatIntervalMs / autoAcceptFiles /
/// encryptFilesAtRest / rendezvousUrl / rendezvousEndpoint。
///
/// 壳只暴露用户真正要改的三项（enabled、discoveryEnabled、
/// rendezvousUrl），其余取头文件缺省值并在 config 里显式写出，
/// 避免内核缺省变更时壳行为悄悄漂移。注意头文件约束：
/// transport.enabled=true 须给 dataDir、身份走 dataDir 三文件，
/// 不接受显式 identity——本壳本来就走 dataDir，天然满足。
///
/// 未编译验证（无 Xcode/Swift 环境），见 README 未验证项。
public struct TransportSettings: Equatable, Sendable {
    /// 是否真启动内核节点（TLS/gRPC 服务端 + UDP 发现 + 连出会话 +
    /// 维护线程）。默认开：不开则设备不在线、消息不投递。
    public var enabled: Bool
    /// 是否做局域网 UDP 发现宣告/监听。默认开；iOS 需本地网络权限
    /// 与组播 entitlement（见 Support/LittleLaw.entitlements）。
    public var discoveryEnabled: Bool
    /// 中转（rendezvous）WebSocket URL，如 wss://relay.example.com/ws。
    /// 空 = 不连中转，只走局域网直连；config 里省略该字段，
    /// 不传空字符串（内核对空串的语义未在头文件定义）。
    public var rendezvousUrl: String

    // 以下为头文件缺省值，壳不暴露给用户改。
    public static let defaultGrpcPort = 47520
    public static let defaultDiscoveryPort = 47521
    public static let defaultBindIp = "0.0.0.0"

    public init(
        enabled: Bool = true,
        discoveryEnabled: Bool = true,
        rendezvousUrl: String = ""
    ) {
        self.enabled = enabled
        self.discoveryEnabled = discoveryEnabled
        self.rendezvousUrl = rendezvousUrl
    }

    /// 去掉首尾空白后的中转 URL（持久化与传内核都用这个形态）。
    public var normalizedRendezvousUrl: String {
        rendezvousUrl.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    /// 校验用户输入。返回 nil 表示可用；否则返回可直接展示的原因。
    /// 只做壳侧能确定的检查（scheme/主机），连通性由内核连接状态
    /// （engine.info.rendezvousConnected）如实反映，不假装预检通过。
    public func validationError() -> String? {
        let url = normalizedRendezvousUrl
        if url.isEmpty { return nil }
        guard let parsed = URL(string: url),
              let scheme = parsed.scheme?.lowercased(),
              scheme == "ws" || scheme == "wss" else {
            return "中转 URL 须以 ws:// 或 wss:// 开头"
        }
        guard let host = parsed.host, !host.isEmpty else {
            return "中转 URL 缺少主机名"
        }
        return nil
    }

    /// 生成 engine create config 的 transport 对象。
    /// 字段名逐字对 llcore.h；空 rendezvousUrl 省略不传。
    public func configObject() -> [String: JSONValue] {
        var transport: [String: JSONValue] = [
            "enabled": .bool(enabled),
            "grpcPort": .number(Double(Self.defaultGrpcPort)),
            "bindIp": .string(Self.defaultBindIp),
            "discoveryPort": .number(Double(Self.defaultDiscoveryPort)),
            "discoveryEnabled": .bool(discoveryEnabled),
            "announceIntervalMs": .number(3000),
            "scanIntervalMs": .number(15000),
            "heartbeatIntervalMs": .number(15000),
            "autoAcceptFiles": .bool(true),
        ]
        let url = normalizedRendezvousUrl
        if !url.isEmpty {
            transport["rendezvousUrl"] = .string(url)
        }
        return transport
    }

    // MARK: - 持久化（UserDefaults）

    private enum Keys {
        static let enabled = "transport.enabled"
        static let discoveryEnabled = "transport.discoveryEnabled"
        static let rendezvousUrl = "transport.rendezvousUrl"
    }

    /// 从 UserDefaults 读；从未写过时取默认值（enabled/discovery 开、
    /// 无中转）。用 object(forKey:) 区分「未写过」与「写了 false」，
    /// 不能用 bool(forKey:)——它把两者都读成 false，会把默认开读没。
    public static func load(from defaults: UserDefaults = .standard) -> TransportSettings {
        TransportSettings(
            enabled: defaults.object(forKey: Keys.enabled) as? Bool ?? true,
            discoveryEnabled: defaults.object(forKey: Keys.discoveryEnabled) as? Bool ?? true,
            rendezvousUrl: defaults.string(forKey: Keys.rendezvousUrl) ?? "")
    }

    public func save(to defaults: UserDefaults = .standard) {
        defaults.set(enabled, forKey: Keys.enabled)
        defaults.set(discoveryEnabled, forKey: Keys.discoveryEnabled)
        defaults.set(normalizedRendezvousUrl, forKey: Keys.rendezvousUrl)
    }
}

/// transport 运行状态（engine.info 的 transport 模式具名字段：
/// transportRunning / discoveryPort / discoveryEnabled /
/// rendezvousConnected / onlinePeerIds）。sans-IO 模式下这些字段
/// 缺失，全部按「未运行」处理，不拿配置值冒充运行状态。
public struct TransportStatus: Equatable, Sendable {
    public var running: Bool
    public var discoveryEnabled: Bool?
    public var discoveryPort: Int?
    public var rendezvousConnected: Bool
    public var onlinePeerIds: [String]

    public init(info: EngineInfo?) {
        running = info?.transportRunning ?? false
        discoveryEnabled = info?.discoveryEnabled
        discoveryPort = info?.discoveryPort
        rendezvousConnected = info?.rendezvousConnected ?? false
        onlinePeerIds = info?.onlinePeerIds ?? []
    }
}
