import Foundation

/// WebRTC 信令的 facade 包装（3.1.0）：
/// - webrtc.iceServers：取 ICE 服务器配置喂 LlRtcPeer；
/// - remote.webrtcOffer/Answer/Ice/IceComplete/Bye：远控
///   PeerConnection 信令（被控 offer、主控 answer，内核绑
///   当前活动会话投递，对端以 remoteWebRtc* 事件收到；
///   无活动会话/角色不符内核报错、零字节上线）；
/// - call.localOffer/localAnswer/localCandidate/iceState：
///   通话 PeerConnection 回报（带 generation 防迟到回调，
///   generation 来自 callActions 的 createPeerConnection）。
///
/// 媒体本体不在内核：本文件只搬 SDP/ICE，音视频帧走
/// LlRtcPeer 的 RTP 轨。远控只走 WebRTC、失败如实报错
/// 不回退静图帧；通话失败回退 JPEG/PCM 信令帧
/// （call.sendMediaFrame）。
extension LittleLawEngine {
    /// ICE 服务器配置。返回 (servers, note)：servers 为
    /// 可直接塞进 LlRtcConfig.iceServers 的 JSON 数组；
    /// 取不到（facade 未上线/报错/形状不符）时 servers 为
    /// 空数组、note 说明原因——此时只有 host candidate，
    /// 局域网可直连、公网大概率连不上，调用方必须把
    /// note 记日志如实告知，不要假装有 STUN/TURN。
    public func webrtcIceServers() async -> (servers: JSONValue, note: String?) {
        do {
            let outcome = try await call(method: "webrtc.iceServers")
            // 形状容错：{iceServers:[...]} 为约定形；
            // 裸数组或 {servers:[...]} 亦接受，避免 facade
            // 形状微调就整条 WebRTC 断掉。
            if let servers = outcome["iceServers"],
               case .array = servers {
                return (servers, nil)
            }
            if case .array = outcome {
                return (outcome, nil)
            }
            if let servers = outcome["servers"],
               case .array = servers {
                return (servers, nil)
            }
            return (.array([]),
                    "webrtc.iceServers 返回形状不符（无 iceServers 数组），"
                        + "已按空配置建连（仅 host candidate）")
        } catch {
            return (.array([]),
                    "取 ICE 配置失败（\(error)），"
                        + "已按空配置建连（仅 host candidate，"
                        + "公网可能连不上）")
        }
    }

    // MARK: - 远控 WebRTC 信令（remote.webrtc*）

    /// 被控发出 offer（仅被控、须有活动会话）。
    @discardableResult
    public func remoteWebRtcOffer(sdp: String) async throws -> JSONValue {
        try await call(
            method: "remote.webrtcOffer",
            params: ["sdp": .string(sdp)])
    }

    /// 主控发出 answer（仅主控、须有活动会话）。
    @discardableResult
    public func remoteWebRtcAnswer(sdp: String) async throws -> JSONValue {
        try await call(
            method: "remote.webrtcAnswer",
            params: ["sdp": .string(sdp)])
    }

    /// 本地 ICE candidate（双向，活动会话内）。
    @discardableResult
    public func remoteWebRtcIce(
        candidate: String, sdpMid: String?, sdpMLineIndex: Int?
    ) async throws -> JSONValue {
        var params: [String: JSONValue] = [
            "candidate": .string(candidate)
        ]
        if let sdpMid {
            params["sdpMid"] = .string(sdpMid)
        }
        if let sdpMLineIndex {
            params["sdpMLineIndex"] = .number(Double(sdpMLineIndex))
        }
        return try await call(method: "remote.webrtcIce", params: params)
    }

    /// 本地 ICE 收集完成。
    @discardableResult
    public func remoteWebRtcIceComplete() async throws -> JSONValue {
        try await call(method: "remote.webrtcIceComplete")
    }

    /// 主动拆除 WebRTC 媒体轨（远控画面就此不可用，
    /// 不回退静图帧；会话本身不断）。
    @discardableResult
    public func remoteWebRtcBye(reason: String) async throws -> JSONValue {
        try await call(
            method: "remote.webrtcBye",
            params: ["reason": .string(reason)])
    }

    // MARK: - 通话 WebRTC 回报（call.local* / call.iceState）

    /// 主叫本地 offer 就绪（generation 来自 callActions）。
    /// 占位响铃宽限 1.2 秒：回报越快对方响铃越真，
    /// 建 PC 后应立即 createOffer 并回报。
    @discardableResult
    public func callLocalOffer(
        generation: Int64, sdp: String
    ) async throws -> JSONValue {
        try await call(
            method: "call.localOffer",
            params: [
                "generation": .number(Double(generation)),
                "sdp": .string(sdp),
            ])
    }

    /// 被叫本地 answer 就绪。
    @discardableResult
    public func callLocalAnswer(
        generation: Int64, sdp: String
    ) async throws -> JSONValue {
        try await call(
            method: "call.localAnswer",
            params: [
                "generation": .number(Double(generation)),
                "sdp": .string(sdp),
            ])
    }

    /// 本地 ICE candidate。
    @discardableResult
    public func callLocalCandidate(
        generation: Int64, candidate: String,
        sdpMid: String?, sdpMLineIndex: Int?
    ) async throws -> JSONValue {
        var params: [String: JSONValue] = [
            "generation": .number(Double(generation)),
            "candidate": .string(candidate),
        ]
        if let sdpMid {
            params["sdpMid"] = .string(sdpMid)
        }
        if let sdpMLineIndex {
            params["sdpMLineIndex"] = .number(Double(sdpMLineIndex))
        }
        return try await call(method: "call.localCandidate", params: params)
    }

    /// ICE 状态回报。state 只接受内核枚举
    /// new/checking/connected/completed/disconnected/
    /// failed/closed，其余内核报错——调用方先映射
    /// （如 connecting -> checking）再调。
    @discardableResult
    public func callIceState(
        generation: Int64, state: String
    ) async throws -> JSONValue {
        try await call(
            method: "call.iceState",
            params: [
                "generation": .number(Double(generation)),
                "state": .string(state),
            ])
    }
}
