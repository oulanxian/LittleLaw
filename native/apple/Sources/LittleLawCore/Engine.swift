import CLlcore
import Foundation

/// llcore 门面引擎（llcore_engine_*）的 Swift 包装。
///
/// 线程模型：
/// - C 句柄本身可跨线程共享调用且内部分发串行化（头文件注释），
///   但探长重试约定要求「逐字节相同 request 连续重试、期间不插入
///   其他请求」，否则副作用缓存被丢弃、可能重复执行。
///   因此包装层用一条串行 DispatchQueue 把每次 call（含探长重试）
///   整体串行化，async/await 只是把结果桥回调用方。
/// - call 是同步阻塞的 C 调用（可能做 SQLite / 加密），绝不在主线程跑。
///
/// 事件模型（ABI v5 无 C 回调，见 EngineEvent 注释）：
/// 每次 call 的 outcome.events 被解析后分发给订阅者。
/// transport 启用时真节点在内核维护线程推进，壳只需定时
/// engine.tick / engine.pollEvents drain 事件（见 tick 注释）；
/// 未启用时内核是 sans-IO，outcome.outgoing / frames / actions
/// 需壳层自备传输发出，本壳不实现那条路（默认启用 transport）。
/// 未编译验证（无 Xcode/Swift 环境），见 README 未验证项。
public final class LittleLawEngine: @unchecked Sendable {
    /// 包装层期望的 ABI 版本（llcore.h 当前为 5）。
    public static let expectedABIVersion: UInt32 = 5

    private let queue = DispatchQueue(label: "cc.joywiki.littlelaw.engine")
    private var handle: OpaquePointer?
    private var subscribers: [UUID: AsyncStream<EngineEvent>.Continuation] = [:]
    private var eventHandler: (@Sendable (EngineEvent) -> Void)?
    private let lock = NSLock()

    /// 内核 ABI 版本（llcore_abi_version）。
    public static var abiVersion: UInt32 {
        llcore_abi_version()
    }

    /// 创建引擎。config 字段见 llcore.h llcore_engine_create 注释：
    /// dataDir 与 identity 至少给一个；缺省从 dataDir 加载或创建身份。
    /// - Throws: LlcoreError。创建失败时句柄为空，无需 close。
    public init(config: [String: JSONValue]) throws {
        let actual = Self.abiVersion
        guard actual == Self.expectedABIVersion else {
            throw LlcoreError.abiMismatch(
                expected: Self.expectedABIVersion, actual: actual)
        }
        let configData = try JSONEncoder().encode(JSONValue.object(config))
        var created: OpaquePointer?
        let code: Int32 = configData.withUnsafeBytes { raw in
            let base = raw.bindMemory(to: UInt8.self).baseAddress
            return llcore_engine_create(base, configData.count, &created)
        }
        if let error = LlcoreError(code: code) {
            throw error
        }
        guard let created else {
            // 返回 0 却没给句柄：内核 bug，按参数错误上报并保留线索。
            throw LlcoreError.malformedResult("llcore_engine_create 返回成功但句柄为空")
        }
        self.handle = created
    }

    /// 便捷构造：以数据目录创建（身份与 littlelaw.db 都在目录内），
    /// 并带 transport 配置真启动内核节点。transport 默认启用
    /// （TransportSettings 默认值）；设置页改过的值由 AppState
    /// 从 UserDefaults 读出后传入，改配置需重建引擎才生效
    /// （llcore.h 无运行时改 transport 的方法）。
    /// platform 传 "ios" / "macos"，供 pairing 宣告用。
    public convenience init(
        dataDirectory: URL,
        deviceName: String? = nil,
        deviceModel: String? = nil,
        transport: TransportSettings = TransportSettings()
    ) throws {
        #if os(iOS)
        let platform = "ios"
        #elseif os(macOS)
        let platform = "macos"
        #else
        let platform = "unknown"
        #endif
        var config: [String: JSONValue] = [
            "dataDir": .string(dataDirectory.path),
            "platform": .string(platform),
            "grpcPort": .number(Double(TransportSettings.defaultGrpcPort)),
            // 门面 transfer 的保险库与 transport 落盘加密同开关：
            // 默认 false 明文原格式原名，只有用户显式开启才加密。
            // 显式写出，避免 transport 关闭时内核缺省又把
            // 手动接收文件存成访达打不开的 .llenc。
            "useVault": .bool(transport.encryptReceivedFiles),
            "transport": .object(transport.configObject()),
        ]
        if let deviceName, !deviceName.isEmpty {
            config["deviceName"] = .string(deviceName)
        }
        if let deviceModel, !deviceModel.isEmpty {
            config["deviceModel"] = .string(deviceModel)
        }
        try self.init(config: config)
    }

    deinit {
        close()
    }

    /// 关闭引擎并释放句柄；可重复调用，之后 call 抛 .engineClosed。
    /// 同步等待队列上在途 call 完成，避免句柄在调用中途被释放。
    public func close() {
        queue.sync {
            if let handle {
                llcore_engine_close(handle)
                self.handle = nil
            }
        }
        lock.lock()
        let continuations = Array(subscribers.values)
        subscribers.removeAll()
        eventHandler = nil
        lock.unlock()
        continuations.forEach { $0.finish() }
    }

    // MARK: - 事件订阅

    /// 闭包式事件回调（在引擎串行队列上调用，订阅者自行切主线程）。
    /// 只有一个槽位，后设覆盖先设；多订阅者请用 eventStream()。
    public func setEventHandler(_ handler: (@Sendable (EngineEvent) -> Void)?) {
        lock.lock()
        eventHandler = handler
        lock.unlock()
    }

    /// AsyncStream 式事件订阅，可多个并发订阅者。
    /// 注意：事件只来自 call 的 outcome，订阅前已发生的事件不回放
    /// （配对请求例外：调 pairing.pendingRequests 可回放挂起项，
    /// App 启动/回前台时应主动拉一次，见 AppState.refresh）。
    public func eventStream() -> AsyncStream<EngineEvent> {
        let id = UUID()
        return AsyncStream { continuation in
            self.lock.lock()
            self.subscribers[id] = continuation
            self.lock.unlock()
            continuation.onTermination = { [weak self] _ in
                guard let self else { return }
                self.lock.lock()
                self.subscribers[id] = nil
                self.lock.unlock()
            }
        }
    }

    private func dispatch(events: [EngineEvent]) {
        guard !events.isEmpty else { return }
        lock.lock()
        let continuations = Array(subscribers.values)
        let handler = eventHandler
        lock.unlock()
        for event in events {
            handler?(event)
            continuations.forEach { $0.yield(event) }
        }
    }

    // MARK: - 方法分发

    /// 通用分发：method 形如 "engine.info" / "store.allPeers" /
    /// "sync.sendText" / "pairing.pendingRequests"，
    /// params 为该方法其余字段。返回 outcome 原始 JSON。
    ///
    /// outcome 形状（头文件）：{"outgoing":[...],"events":[...],
    /// ...具名字段}；store./sync. 转发结果形状与各自方法表一致。
    /// 本方法在返回前先把 outcome.events 分发给订阅者。
    public func call(
        method: String,
        params: [String: JSONValue] = [:]
    ) async throws -> JSONValue {
        var request = params
        request["method"] = .string(method)
        let requestData = try JSONEncoder().encode(JSONValue.object(request))
        let resultData = try await rawCall(requestData: requestData)
        let outcome: JSONValue
        do {
            outcome = try JSONDecoder().decode(JSONValue.self, from: resultData)
        } catch {
            throw LlcoreError.malformedResult(
                "\(method) 结果非 JSON：\(String(decoding: resultData, as: UTF8.self).prefix(200))")
        }
        dispatch(events: (outcome["events"]?.arrayValue ?? [])
            .map { EngineEvent(payload: $0) })
        return outcome
    }

    /// 强类型分发：把 outcome 解码为 Decodable。
    /// 注意 store./sync. 转发结果可能是裸数组/裸值（如 allPeers -> peer[]），
    /// 解码类型须与头文件方法表的结果形状一致。
    public func call<T: Decodable>(
        method: String,
        params: [String: JSONValue] = [:],
        as type: T.Type
    ) async throws -> T {
        var request = params
        request["method"] = .string(method)
        let requestData = try JSONEncoder().encode(JSONValue.object(request))
        let resultData = try await rawCall(requestData: requestData)
        // 事件分发与无类型版一致：先尽力解析 events，再解码目标类型。
        if let outcome = try? JSONDecoder().decode(JSONValue.self, from: resultData) {
            dispatch(events: (outcome["events"]?.arrayValue ?? [])
                .map { EngineEvent(payload: $0) })
        }
        do {
            return try JSONDecoder().decode(T.self, from: resultData)
        } catch {
            throw LlcoreError.malformedResult("\(method) 结果形状不符：\(error)")
        }
    }

    /// 推进四状态机一次（discovery/pairing/transfer/rendezvous）。
    /// transport 模式下推进在内核维护线程，tick 只 drain 真节点
    /// 事件；sans-IO 模式下 tick outcome 的 outgoing/frames/actions
    /// 需壳层传输层执行（本壳默认启用 transport，不走那条路）。
    /// 壳层应以约 250ms~1s 间隔在 App 前台时调用收割事件。
    @discardableResult
    public func tick(nowMs: Int64? = nil) async throws -> JSONValue {
        var params: [String: JSONValue] = [:]
        if let nowMs {
            params["nowMs"] = .number(Double(nowMs))
        }
        return try await call(method: "engine.tick", params: params)
    }

    /// drain 真节点事件（transport 模式，llcore.h engine.pollEvents）。
    /// 回前台时调用一次，把后台期间积压的事件收割掉；
    /// 事件经 call 的统一分发进订阅者，返回值只供调用方看具名字段。
    @discardableResult
    public func pollEvents() async throws -> JSONValue {
        try await call(method: "engine.pollEvents")
    }

    /// 立即重扫局域网发现（回前台/网络切换后调用，
    /// 不必等 scanIntervalMs 周期）。
    @discardableResult
    public func rescanDiscovery() async throws -> JSONValue {
        try await call(method: "engine.rescanDiscovery")
    }

    // MARK: - C ABI 原始调用（探长重试）

    /// 在串行队列上执行一次 llcore_engine_call，处理变长输出三元组。
    ///
    /// 先给 64KiB 缓冲，大多数结果一次成功、副作用只执行一次；
    /// 若返回 ERR_BUFFER，按 *out_len 分配后以逐字节相同 request
    /// 立即重试——内核此时只回放缓存结果、不重复执行副作用
    /// （头文件约定）。整个过程在串行队列内完成，期间不插入其他请求，
    /// 满足缓存不被丢弃的前提。重试上限 4 次防内核异常时死循环。
    private func rawCall(requestData: Data) async throws -> Data {
        try await withCheckedThrowingContinuation { continuation in
            queue.async { [self] in
                guard let handle else {
                    continuation.resume(throwing: LlcoreError.engineClosed)
                    return
                }
                var capacity = 64 * 1024
                for _ in 0..<4 {
                    var out = [UInt8](repeating: 0, count: capacity)
                    var outLen = 0
                    let code: Int32 = requestData.withUnsafeBytes { raw in
                        let base = raw.bindMemory(to: UInt8.self).baseAddress
                        return out.withUnsafeMutableBufferPointer { buffer in
                            llcore_engine_call(
                                handle, base, requestData.count,
                                buffer.baseAddress, capacity, &outLen)
                        }
                    }
                    if code == 0 {
                        continuation.resume(returning: Data(out.prefix(outLen)))
                        return
                    }
                    if code == -6, outLen > capacity {
                        // ERR_BUFFER：扩容后同 request 立即重试（回放缓存）。
                        capacity = outLen
                        continue
                    }
                    continuation.resume(
                        throwing: LlcoreError(code: code, needed: outLen)
                            ?? LlcoreError.unknown(code: code))
                    return
                }
                continuation.resume(
                    throwing: LlcoreError.bufferTooSmall(needed: capacity))
            }
        }
    }
}

// MARK: - OOB 引导包 / QR 分片（llcore.h OOB 段，纯函数 C ABI）

/// QR 分片单帧解析结果（llcore_qr_parse_frame）。
public struct QrFrameInfo: Equatable, Sendable {
    public var total: Int
    public var seq: Int
    public var payload: String
    public var batch: String?
    public var digest: String?
}

extension LittleLawEngine {
    /// 变长输出三元组的通用探长重试：先给 8KiB，ERR_BUFFER
    /// 时按 *out_len 扩容重试。OOB/QR 是纯函数、无副作用，
    /// 重试不涉及引擎 call 的副作用缓存约定，可直接重跑。
    private static func variableLength(
        input: Data,
        invoke: (UnsafePointer<UInt8>?, Int,
                 UnsafeMutablePointer<UInt8>?, Int,
                 UnsafeMutablePointer<Int>) -> Int32
    ) throws -> Data {
        var capacity = 8 * 1024
        for _ in 0..<4 {
            var out = [UInt8](repeating: 0, count: capacity)
            var outLen = 0
            let code: Int32 = input.withUnsafeBytes { raw in
                let base = raw.bindMemory(to: UInt8.self).baseAddress
                return out.withUnsafeMutableBufferPointer { buffer in
                    invoke(base, input.count, buffer.baseAddress,
                           capacity, &outLen)
                }
            }
            if code == 0 {
                return Data(out.prefix(outLen))
            }
            if code == -6, outLen > capacity {
                capacity = outLen
                continue
            }
            throw LlcoreError(code: code, needed: outLen)
                ?? LlcoreError.unknown(code: code)
        }
        throw LlcoreError.bufferTooSmall(needed: capacity)
    }

    /// OOB 结构化 JSON -> LLB3. 引导码文本（llcore_oob_encode）。
    /// apiJson 字段见 llcore.h：type/deviceId/deviceName/
    /// platform/fingerprint/deviceModel/certDer(base64url)/
    /// token/sdp/candidates/rendezvousUrl/addresses/createdAtMs。
    public static func oobEncode(apiJson: [String: JSONValue]) throws -> String {
        let input = try JSONEncoder().encode(JSONValue.object(apiJson))
        let data = try variableLength(input: input) { inputPtr, inputLen, out, cap, outLen in
            llcore_oob_encode(inputPtr, inputLen, out, cap, outLen)
        }
        return String(decoding: data, as: UTF8.self)
    }

    /// LLB1/2/3 引导码文本 -> OOB 结构化 JSON（llcore_oob_decode）。
    public static func oobDecode(blob: String) throws -> JSONValue {
        let data = try variableLength(input: Data(blob.utf8)) { inputPtr, inputLen, out, cap, outLen in
            llcore_oob_decode(inputPtr, inputLen, out, cap, outLen)
        }
        do {
            return try JSONDecoder().decode(JSONValue.self, from: data)
        } catch {
            throw LlcoreError.malformedResult("oob_decode 结果非 JSON")
        }
    }

    /// 引导码分片为 LLQ3 帧序列（llcore_qr_split，
    /// chunkSize=0 取内核默认 200，与 Dart QrChunker 一致）。
    public static func qrSplit(payload: String, chunkSize: UInt32 = 0) throws -> [String] {
        let data = try variableLength(input: Data(payload.utf8)) { inputPtr, inputLen, out, cap, outLen in
            llcore_qr_split(inputPtr, inputLen, chunkSize, out, cap, outLen)
        }
        do {
            return try JSONDecoder().decode([String].self, from: data)
        } catch {
            throw LlcoreError.malformedResult("qr_split 结果非字符串数组")
        }
    }

    /// 解析单帧（llcore_qr_parse_frame，兼容 LLQ3/LLQ2）。
    /// 非分片帧抛 LlcoreError.invalidFormat，调用方据此把
    /// 原文当完整引导码处理。
    public static func qrParseFrame(frame: String) throws -> QrFrameInfo {
        let data = try variableLength(input: Data(frame.utf8)) { inputPtr, inputLen, out, cap, outLen in
            llcore_qr_parse_frame(inputPtr, inputLen, out, cap, outLen)
        }
        let json: JSONValue
        do {
            json = try JSONDecoder().decode(JSONValue.self, from: data)
        } catch {
            throw LlcoreError.malformedResult("qr_parse_frame 结果非 JSON")
        }
        guard let total = json["total"]?.intValue,
              let seq = json["seq"]?.intValue,
              let payload = json["payload"]?.stringValue else {
            throw LlcoreError.malformedResult("qr_parse_frame 结果缺 total/seq/payload")
        }
        return QrFrameInfo(
            total: total, seq: seq, payload: payload,
            batch: json["batch"]?.stringValue,
            digest: json["digest"]?.stringValue)
    }

    /// 分片帧批量重组为原引导码（llcore_qr_reassemble，
    /// 任意顺序；不齐套/digest 终检失败抛 invalidFormat）。
    public static func qrReassemble(frames: [String]) throws -> String {
        let input = try JSONEncoder().encode(frames)
        let data = try variableLength(input: input) { inputPtr, inputLen, out, cap, outLen in
            llcore_qr_reassemble(inputPtr, inputLen, out, cap, outLen)
        }
        return String(decoding: data, as: UTF8.self)
    }
}
