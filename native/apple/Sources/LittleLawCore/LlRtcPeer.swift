import CLlwebrtc
import Foundation

/// llwebrtc PeerConnection（llrtc_* C ABI）的 Swift 封装。
///
/// 契约（3.1.0 定版，头文件 native/llwebrtc/include/llrtc.h）：
/// - llrtc_peer_create(config_json, event_cb, media_cb, userdata, &out)
///   config: {"iceServers":[...],"sendVideoCodec":"h264",
///   "recvVideo":bool,"sendAudio":bool,"recvAudio":bool,
///   "dataChannels":bool,"decodeVp8":false}
/// - llrtc_peer_create_offer/answer(peer, &sdp)（sdp 用
///   llrtc_string_free 释放）
/// - llrtc_peer_set_remote_description(peer, sdp, is_offer)
/// - llrtc_peer_add_ice_candidate(peer, cand, mid, mline)
/// - llrtc_peer_send_video(peer, codec 0=h264, data, len, duration_ms)
/// - llrtc_peer_send_audio_pcm16(peer, samples, count, 16000)
/// - llrtc_peer_send_data(peer, label, data, len)
/// - llrtc_peer_close / llrtc_peer_free / llrtc_string_free /
///   llrtc_last_error
/// - event_cb 回 JSON：iceCandidate / iceComplete /
///   connectionState / dataChannel{label,dataBase64} / track
/// - media_cb：kind 0=视频编码样本（codec 0=h264）、
///   1=音频 PCM16 16k、2=I420；带 keyframe/width/height/ts。
///
/// 签名口径：编写时 llrtc.h 尚由并行任务产出、未落树，
/// 本文件按契约 + llwebrtc/src/ffi.rs 实现取类型（int
/// 返回码 0 成功、字符串入参 NUL 结尾 C 字符串、event_cb
/// 为 (userdata, const char* NUL 结尾 JSON)、media_cb 为
/// (userdata, kind, codec, keyframe, width, height,
/// timestamp_ms i64, data, len)、is_offer/keyframe/codec/
/// kind 为 int、duration_ms 为 uint32、sample_rate 为 int、
/// llrtc_last_error 为线程局部 const char* 不释放）。
/// llrtc.h 落地后须逐项对照本文件（所有 C 调用都收在
/// 本文件内，改动面单点）；在此之前未经 swiftc 编译验证。
///
/// 线程模型：C 句柄的全部调用用锁串行化，可从任意线程调；
/// event/media 回调在 llwebrtc 内部线程上触发，回调里只做
/// 数据拷贝 + JSON 解析后交给 handler，handler 自行切线程
/// （上层 WebRtcCoordinator 切 MainActor）。userdata 用
/// Unmanaged.passRetained 保活 self 到 close/free 完成，
/// 避免回调打到已释放对象；close 幂等，deinit 兜底 close。

/// PeerConnection 配置（与 config_json 字段一一对应）。
public struct LlRtcConfig: Sendable {
    /// ICE 服务器数组（facade webrtc.iceServers 原样透传；
    /// 空数组 = 仅 host candidate，局域网直连可用、公网大概率不通）。
    public var iceServers: JSONValue
    /// 发送视频编码，定版 "h264"（Apple 硬编/硬解）。
    public var sendVideoCodec: String
    public var recvVideo: Bool
    public var sendAudio: Bool
    public var recvAudio: Bool
    public var dataChannels: Bool
    /// 定版 false：VP8 不在本壳解码（对端须协商 H264）。
    public var decodeVp8: Bool

    public init(
        iceServers: JSONValue = .array([]),
        sendVideoCodec: String = "h264",
        recvVideo: Bool = false,
        sendAudio: Bool = false,
        recvAudio: Bool = false,
        dataChannels: Bool = false,
        decodeVp8: Bool = false
    ) {
        self.iceServers = iceServers
        self.sendVideoCodec = sendVideoCodec
        self.recvVideo = recvVideo
        self.sendAudio = sendAudio
        self.recvAudio = recvAudio
        self.dataChannels = dataChannels
        self.decodeVp8 = decodeVp8
    }

    var jsonObject: JSONValue {
        .object([
            "iceServers": iceServers,
            "sendVideoCodec": .string(sendVideoCodec),
            "recvVideo": .bool(recvVideo),
            "sendAudio": .bool(sendAudio),
            "recvAudio": .bool(recvAudio),
            "dataChannels": .bool(dataChannels),
            "decodeVp8": .bool(decodeVp8),
        ])
    }
}

/// event_cb JSON 的强类型形态。未知 type 原样保留，
/// 不丢弃（前向兼容：新事件类型先记日志再补处理）。
public enum LlRtcEvent: Sendable {
    case iceCandidate(candidate: String, sdpMid: String?,
                      sdpMLineIndex: Int?)
    case iceComplete
    /// state 原文：new/checking/connecting/connected/completed/
    /// disconnected/failed/closed（以 llwebrtc 实际产出为准）。
    case connectionState(String)
    case dataChannel(label: String, data: Data)
    case track(kind: String?)
    /// llwebrtc 内部错误事件（type=error，如 decodeVp8
    /// 缺 libvpx 只交编码样本时的说明）。
    case error(String)
    case unknown(JSONValue)
}

/// media_cb 一帧。kind 0 视频编码样本（codec 0=h264，
/// data 为 Annex-B）、1 音频 PCM16 16k 单声道小端、
/// 2 I420 平面（width/height 有效，data = Y+U+V）。
public struct LlRtcMediaFrame: Sendable {
    public var kind: Int32
    public var codec: Int32
    public var keyframe: Bool
    public var width: Int
    public var height: Int
    public var timestampMs: Int64
    public var data: Data
}

/// llrtc_* 非 0 返回码 + llrtc_last_error 明细。
public struct LlRtcError: Error, Equatable, Sendable {
    public var code: Int32
    public var message: String

    public init(code: Int32, message: String) {
        self.code = code
        self.message = message
    }

    public var userMessage: String {
        message.isEmpty
            ? "WebRTC 内部错误（码 \(code)）"
            : "WebRTC 错误（码 \(code)）：\(message)"
    }
}

public final class LlRtcPeer: @unchecked Sendable {
    public typealias EventHandler = @Sendable (LlRtcEvent) -> Void
    public typealias MediaHandler = @Sendable (LlRtcMediaFrame) -> Void

    private let lock = NSLock()
    private var handle: OpaquePointer?
    private var retainedSelf: Unmanaged<LlRtcPeer>?
    private let onEvent: EventHandler
    private let onMedia: MediaHandler

    /// 建 PeerConnection。handler 在 llwebrtc 内部线程回调，
    /// 调用方自行切线程；handler 闭包不要强捕获 peer 本身
    /// （userdata 已保活 peer，强捕获成环、close 后才解）。
    public init(
        config: LlRtcConfig,
        onEvent: @escaping EventHandler,
        onMedia: @escaping MediaHandler
    ) throws {
        self.onEvent = onEvent
        self.onMedia = onMedia
        let configData = try JSONEncoder().encode(config.jsonObject)
        let configJson = String(decoding: configData, as: UTF8.self)
        // 先保活再 create：create 内部可能同步回调事件，
        // userdata 必须在回调到达前就有效。
        let retained = Unmanaged.passRetained(self)
        retainedSelf = retained
        var created: OpaquePointer?
        let code: Int32 = configJson.withCString { configPtr in
            llrtc_peer_create(
                configPtr,
                llRtcEventTrampoline,
                llRtcMediaTrampoline,
                retained.toOpaque(),
                &created)
        }
        if code != 0 {
            retainedSelf = nil
            retained.release()
            throw Self.lastError(code: code)
        }
        guard let created else {
            retainedSelf = nil
            retained.release()
            throw LlRtcError(
                code: code,
                message: "llrtc_peer_create 返回成功但句柄为空")
        }
        handle = created
    }

    deinit {
        close()
    }

    /// 是否已 close（句柄已释放）。
    public var isClosed: Bool {
        lock.lock(); defer { lock.unlock() }
        return handle == nil
    }

    // MARK: - SDP / ICE

    public func createOffer() throws -> String {
        try createSdp(offer: true)
    }

    public func createAnswer() throws -> String {
        try createSdp(offer: false)
    }

    private func createSdp(offer: Bool) throws -> String {
        lock.lock(); defer { lock.unlock() }
        guard let handle else { throw Self.closedError }
        var sdpPtr: UnsafeMutablePointer<CChar>?
        let code = offer
            ? llrtc_peer_create_offer(handle, &sdpPtr)
            : llrtc_peer_create_answer(handle, &sdpPtr)
        guard code == 0 else { throw Self.lastError(code: code) }
        guard let sdpPtr else {
            throw LlRtcError(
                code: code, message: "llrtc 创建 SDP 成功但返回空指针")
        }
        defer { llrtc_string_free(sdpPtr) }
        return String(cString: sdpPtr)
    }

    public func setRemoteDescription(sdp: String, isOffer: Bool) throws {
        lock.lock(); defer { lock.unlock() }
        guard let handle else { throw Self.closedError }
        let code: Int32 = sdp.withCString { sdpPtr in
            llrtc_peer_set_remote_description(
                handle, sdpPtr, isOffer ? 1 : 0)
        }
        guard code == 0 else { throw Self.lastError(code: code) }
    }

    public func addIceCandidate(
        candidate: String, sdpMid: String?, sdpMLineIndex: Int?
    ) throws {
        lock.lock(); defer { lock.unlock() }
        guard let handle else { throw Self.closedError }
        let mline = Int32(sdpMLineIndex ?? -1)
        let code: Int32 = candidate.withCString { candPtr in
            if let sdpMid, !sdpMid.isEmpty {
                return sdpMid.withCString { midPtr in
                    llrtc_peer_add_ice_candidate(
                        handle, candPtr, midPtr, mline)
                }
            }
            return llrtc_peer_add_ice_candidate(
                handle, candPtr, nil, mline)
        }
        guard code == 0 else { throw Self.lastError(code: code) }
    }

    // MARK: - 媒体 / 数据发送

    /// 发送一帧编码视频（codec 0=h264 Annex-B）。
    /// durationMs 为本帧时长（1000/fps），供 RTP 时间戳推进。
    public func sendVideo(
        codec: Int32 = 0, data: Data, durationMs: UInt32
    ) throws {
        lock.lock(); defer { lock.unlock() }
        guard let handle else { throw Self.closedError }
        let code: Int32 = data.withUnsafeBytes { raw in
            llrtc_peer_send_video(
                handle, codec,
                raw.bindMemory(to: UInt8.self).baseAddress,
                data.count, durationMs)
        }
        guard code == 0 else { throw Self.lastError(code: code) }
    }

    /// 发送 PCM16 采样（16kHz 单声道，samples 为 Int16 数组）。
    public func sendAudioPcm16(samples: [Int16], sampleRate: UInt32 = 16_000) throws {
        lock.lock(); defer { lock.unlock() }
        guard let handle else { throw Self.closedError }
        let code: Int32 = samples.withUnsafeBufferPointer { buffer in
            llrtc_peer_send_audio_pcm16(
                handle, buffer.baseAddress, samples.count,
                Int32(clamping: sampleRate))
        }
        guard code == 0 else { throw Self.lastError(code: code) }
    }

    /// Data 版（麦克风分片的原始字节，小端 Int16）。
    public func sendAudioPcm16(data: Data, sampleRate: UInt32 = 16_000) throws {
        let count = data.count / 2
        guard count > 0 else { return }
        var samples = [Int16](repeating: 0, count: count)
        _ = samples.withUnsafeMutableBytes { dst in
            data.copyBytes(to: dst, count: count * 2)
        }
        try sendAudioPcm16(samples: samples, sampleRate: sampleRate)
    }

    /// 经 DataChannel 发送（label 如 "ll-input"/"ll-pointer"）。
    /// 通道未打开/未协商时抛错，调用方据此回退信令通道，
    /// 不要把抛错当成功。
    public func sendData(label: String, data: Data) throws {
        lock.lock(); defer { lock.unlock() }
        guard let handle else { throw Self.closedError }
        let code: Int32 = label.withCString { labelPtr in
            data.withUnsafeBytes { raw in
                llrtc_peer_send_data(
                    handle, labelPtr,
                    raw.bindMemory(to: UInt8.self).baseAddress,
                    data.count)
            }
        }
        guard code == 0 else { throw Self.lastError(code: code) }
    }

    /// sendData 的 Bool 版：远控输入优先走 DataChannel、
    /// 失败回退 remote.sendInput 的判定点。
    public func trySendData(label: String, data: Data) -> Bool {
        (try? sendData(label: label, data: data)) != nil
    }

    // MARK: - 关闭

    /// 关闭并释放句柄（幂等）。close 后回调不再到达
    /// （llrtc_peer_close 语义）；free 后释放 userdata 保活。
    /// 若 llrtc.h 的 close/free 语义不同（例如 free 隐含
    /// close），在此单点调整。
    public func close() {
        lock.lock()
        let closing = handle
        handle = nil
        let retained = retainedSelf
        retainedSelf = nil
        lock.unlock()
        if let closing {
            llrtc_peer_close(closing)
            llrtc_peer_free(closing)
        }
        // free 之后 llwebrtc 不再回调，才可放掉保活引用；
        // 释放可能触发 deinit，deinit 再 close 时 handle 已空。
        retained?.release()
    }

    // MARK: - 回调入口（trampoline 转入）

    fileprivate func handleEventJson(_ data: Data) {
        guard let json = try? JSONDecoder().decode(
            JSONValue.self, from: data) else {
            onEvent(.unknown(.string(
                String(decoding: data, as: UTF8.self))))
            return
        }
        let type = json["type"]?.stringValue ?? ""
        switch type {
        case "iceCandidate":
            onEvent(.iceCandidate(
                candidate: json["candidate"]?.stringValue ?? "",
                sdpMid: json["sdpMid"]?.stringValue,
                sdpMLineIndex: json["sdpMLineIndex"]?.intValue))
        case "iceComplete":
            onEvent(.iceComplete)
        case "connectionState":
            onEvent(.connectionState(
                json["state"]?.stringValue ?? ""))
        case "dataChannel":
            let encoded = json["dataBase64"]?.stringValue ?? ""
            onEvent(.dataChannel(
                label: json["label"]?.stringValue ?? "",
                data: Data(base64Encoded: encoded) ?? Data()))
        case "track":
            onEvent(.track(kind: json["kind"]?.stringValue))
        case "error":
            onEvent(.error(json["message"]?.stringValue ?? ""))
        default:
            onEvent(.unknown(json))
        }
    }

    fileprivate func handleMedia(_ frame: LlRtcMediaFrame) {
        onMedia(frame)
    }

    private static var closedError: LlRtcError {
        LlRtcError(code: -1, message: "PeerConnection 已关闭")
    }

    private static func lastError(code: Int32) -> LlRtcError {
        // llrtc_last_error 推定为线程局部 const char*，
        // 须在失败后同线程立即拷贝，不释放。
        var message = ""
        if let ptr = llrtc_last_error() {
            message = String(cString: ptr)
        }
        return LlRtcError(code: code, message: message)
    }
}

// MARK: - C 回调 trampoline
//
// 全局函数才能转成 C 函数指针（不捕获上下文，靠 userdata
// 找回 LlRtcPeer）。签名与 LlRtcPeer 头部推定声明一致，
// llrtc.h 落地后对照修正。

private func llRtcEventTrampoline(
    _ userdata: UnsafeMutableRawPointer?,
    _ json: UnsafePointer<CChar>?
) {
    guard let userdata, let json else { return }
    let peer = Unmanaged<LlRtcPeer>.fromOpaque(userdata)
        .takeUnretainedValue()
    // event_json 为 NUL 结尾 UTF-8，仅回调期间有效，先拷贝。
    peer.handleEventJson(Data(String(cString: json).utf8))
}

private func llRtcMediaTrampoline(
    _ userdata: UnsafeMutableRawPointer?,
    _ kind: Int32,
    _ codec: Int32,
    _ keyframe: Int32,
    _ width: Int32,
    _ height: Int32,
    _ timestampMs: Int64,
    _ data: UnsafePointer<UInt8>?,
    _ len: Int
) {
    guard let userdata, let data, len > 0 else { return }
    let peer = Unmanaged<LlRtcPeer>.fromOpaque(userdata)
        .takeUnretainedValue()
    peer.handleMedia(LlRtcMediaFrame(
        kind: kind, codec: codec, keyframe: keyframe != 0,
        width: Int(width), height: Int(height),
        timestampMs: timestampMs,
        data: Data(bytes: data, count: len)))
}
