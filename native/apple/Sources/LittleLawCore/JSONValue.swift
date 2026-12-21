import Foundation

/// 任意 JSON 值的 Swift 表示。
///
/// llcore 门面是 JSON 方法分发（{"method":"模块.方法", ...字段} ->
/// outcome JSON），字段形状随方法变化。包装层不为每个方法都建强类型，
/// 骨架阶段用 JSONValue 透传；形状稳定的高频方法（engine.info、
/// store.allPeers 等）在 Models.swift 里另有 Codable 结构体，
/// 后续逐个把透传调用收紧为强类型。
public enum JSONValue: Equatable, Sendable {
    case null
    case bool(Bool)
    case number(Double)
    case string(String)
    case array([JSONValue])
    case object([String: JSONValue])

    public subscript(key: String) -> JSONValue? {
        guard case .object(let dict) = self else { return nil }
        return dict[key]
    }

    public var stringValue: String? {
        guard case .string(let value) = self else { return nil }
        return value
    }

    public var boolValue: Bool? {
        guard case .bool(let value) = self else { return nil }
        return value
    }

    public var intValue: Int? {
        guard case .number(let value) = self else { return nil }
        return Int(exactly: value.rounded(.towardZero))
    }

    /// 浮点值（remoteInput 事件 x/y 是 0..1 归一化小数，
    /// intValue 会截成 0，必须走这里）。
    public var doubleValue: Double? {
        guard case .number(let value) = self else { return nil }
        return value
    }

    public var arrayValue: [JSONValue] {
        guard case .array(let value) = self else { return [] }
        return value
    }

    public var objectValue: [String: JSONValue] {
        guard case .object(let value) = self else { return [:] }
        return value
    }
}

extension JSONValue: Codable {
    public init(from decoder: Decoder) throws {
        let container = try decoder.singleValueContainer()
        if container.decodeNil() {
            self = .null
        } else if let value = try? container.decode(Bool.self) {
            self = .bool(value)
        } else if let value = try? container.decode(Double.self) {
            self = .number(value)
        } else if let value = try? container.decode(String.self) {
            self = .string(value)
        } else if let value = try? container.decode([JSONValue].self) {
            self = .array(value)
        } else if let value = try? container.decode([String: JSONValue].self) {
            self = .object(value)
        } else {
            throw DecodingError.dataCorruptedError(
                in: container, debugDescription: "无法识别的 JSON 值")
        }
    }

    public func encode(to encoder: Encoder) throws {
        var container = encoder.singleValueContainer()
        switch self {
        case .null: try container.encodeNil()
        case .bool(let value): try container.encode(value)
        case .number(let value): try container.encode(value)
        case .string(let value): try container.encode(value)
        case .array(let value): try container.encode(value)
        case .object(let value): try container.encode(value)
        }
    }
}

/// 内核事件：outcome JSON 里 events 数组的一项。
///
/// 重要事实（ABI v5）：llcore.h 没有 C 事件回调函数。事件是嵌在每次
/// llcore_engine_call 的 outcome.events 里同步返回的，另有
/// pairing.pendingRequests 的回放语义（订阅晚到不丢配对请求）。
/// 因此 Swift 侧的「事件回调」是包装层在每次 call 后把 events
/// 分发给订阅者（AsyncStream + 闭包回调两种），不是 C 回调。
/// 若将来内核加 llcore_engine_set_event_callback，再在这里接真回调，
/// 上层订阅接口不用变。
public struct EngineEvent: Equatable, Sendable {
    /// 事件类型，如 pairRequested / messageAdded / progress。
    /// engine.tick 的事件另带 module 字段标记来源模块。
    public let type: String
    /// 来源模块（tick 事件才有，如 "pairing" / "transfer"），可空。
    public let module: String?
    /// 事件原始 JSON（含 type/module 之外的全部字段）。
    public let payload: JSONValue

    public init(payload: JSONValue) {
        self.payload = payload
        self.type = payload["type"]?.stringValue ?? "unknown"
        self.module = payload["module"]?.stringValue
    }
}
