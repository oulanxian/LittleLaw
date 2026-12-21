import CoreGraphics
import CoreVideo
import Foundation
import LittleLawCore

/// WebRTC 媒体轨协调器（3.1.0）：远控与通话各一个
/// LlRtcPeer，信令经 facade 搬运，媒体走 RTP H264/PCM，
/// 失败如实回退既有 JPEG/PCM 信令帧通道，不假装接通。
///
/// 远控（已配对会话；公网远控 facade 无 webrtc 信令，
/// 继续 JPEG，见 AppState.applyPublicState 注释）：
/// - 被控授权后（remote active/host）建 PC
///   （sendVideo h264、recvVideo false、dataChannels true），
///   create_offer 经 remote.webrtcOffer 发出，入站
///   remoteWebRtcAnswer/Ice 喂 PC，本地 ICE 经
///   remote.webrtcIce 发出；采集帧 VT 硬编 Annex-B 上行。
/// - 主控收 offer 建 PC（recvVideo true）set_remote+answer，
///   media_cb H264 硬解渲染（优先于 JPEG 帧轮询），输入
///   优先 DataChannel（ll-input/ll-pointer），失败回退
///   remote.sendInput。
/// - 回退口径：JPEG 通道在 WebRTC 真接通前一直跑（被控
///   继续发 JPEG 帧、主控继续轮询），接通才停；8 秒无
///   连接（被控）/无帧（主控）关 PC 回退 JPEG 并记日志，
///   本会话不再重试（防两条通道反复横跳）。
///
/// 通话：执行内核 callActions（createPeerConnection/
/// createOffer/setRemoteDescription/createAnswer/
/// addIceCandidate/closePeerConnection，带 generation），
/// 本地 SDP/ICE 经 call.localOffer/localAnswer/
/// localCandidate 回报，ICE 状态经 call.iceState 回报。
/// 摄像头帧 VT 硬编、麦克风 PCM16、远端音频 PCM16 播放、
/// 远端视频硬解渲染；接通前/失败后走 call.sendMediaFrame
/// JPEG/PCM 信令帧（AppState 按 isCallLive 分流）。
/// 8 秒（接通后）无连接且无媒体帧回退信令帧。
///
/// 线程：本类 MainActor；LlRtcPeer 回调在 llwebrtc 线程，
/// 解码在回调线程做完再切主线程发布 CGImage。
@MainActor
final class WebRtcCoordinator {
    // MARK: - AppState 注入的回调

    var engineProvider: (@MainActor () -> LittleLawEngine?)?
    var onLog: (@MainActor (String) -> Void)?
    /// 主控远控画面（硬解帧，替代 JPEG 轮询帧）。
    var onRemoteFrame: (@MainActor (CGImage) -> Void)?
    /// remoteVideoLive 变化（AppState 据此停/恢复帧轮询）。
    var onRemoteLiveChanged: (@MainActor () -> Void)?
    /// 被控收到 DataChannel 输入事件（AppState 做权限门控后注入）。
    var onRemoteInput: (@MainActor (JSONValue) -> Void)?
    var onCallVideo: (@MainActor (CGImage) -> Void)?
    var onCallAudio: (@MainActor (Data) -> Void)?
    var onCallNote: (@MainActor (String) -> Void)?

    /// 远控采集档位（AppState 画质选择同步）。
    var remoteMaxWidth = 1280
    var remoteFps = 15

    // MARK: - 远控状态

    private var remotePeer: LlRtcPeer?
    private var remoteRole: String?
    private var remotePeerId: String?
    private var remoteSessionKey: String?
    private var remoteEpoch = 0
    private var remoteStarting = false
    private var remoteConnected = false
    private var remoteConnState = ""
    private var remoteDescSet = false
    private var remoteFallbackDone = false
    private var remoteIceBuffer: [(String, String?, Int?)] = []
    private var remoteSeenCandidates: Set<String> = []
    private var remoteLastRemoteSdp: String?
    private var remoteWatchdog: Task<Void, Never>?
    private var remoteIceErrorLogged = false
    private var remoteSendErrorLogged = false
    private let remoteEncoder = H264Encoder()
    private let remoteDecoder = H264Decoder()

    /// WebRTC 远控画面是否真在走（被控=已连接可停 JPEG
    /// 上行；主控=已收到硬解帧可停 JPEG 轮询）。
    private(set) var remoteVideoLive = false

    var isRemoteHostLive: Bool {
        remoteVideoLive && remoteRole == "host"
    }

    var isRemoteControllerLive: Bool {
        remoteVideoLive && remoteRole == "controller"
    }

    // MARK: - 通话状态

    private var callPeer: LlRtcPeer?
    private var callGeneration: Int64?
    private var callPeerId: String?
    private var callVideo = false
    private var callStateKnown = "idle"
    private var callEpoch = 0
    private var callConnected = false
    private var callConnState = ""
    private var callDescSet = false
    private var callFallbackDone = false
    private var callOfferSent = false
    private var callAnswerSent = false
    private var callLastRemoteSdp: String?
    private var callIceBuffer: [(String, String?, Int?)] = []
    private var callSeenCandidates: Set<String> = []
    private var callWatchdog: Task<Void, Never>?
    private var callWatchdogStarted = false
    private var callActionChain: Task<Void, Never>?
    private var callIceErrorLogged = false
    private var callSendErrorLogged = false
    private let callEncoder = H264Encoder()
    private let callDecoder = H264Decoder()

    /// WebRTC 通话是否真接通（已连接或已收到媒体帧）：
    /// true 时 AppState 停 facade JPEG/PCM 帧分流。
    private(set) var callLive = false

    private func log(_ text: String) {
        onLog?(text)
    }

    private var engine: LittleLawEngine? {
        engineProvider?()
    }

    private func fetchIceServers(context: String) async -> JSONValue {
        guard let engine else {
            log("\(context)：内核未连接，ICE 配置为空（仅 host candidate）")
            return .array([])
        }
        let result = await engine.webrtcIceServers()
        if let note = result.note {
            log("\(context)：\(note)")
        }
        return result.servers
    }

    // MARK: - 远控会话同步

    /// AppState 每次 applyRemoteState 调用（已配对会话）。
    /// active/host 启动被控 PC；active/controller 等 offer；
    /// 非 active 拆除。重复调用幂等（1 秒轮询安全）。
    func syncRemote(active: Bool, role: String?, peerId: String?) {
        guard active, let role, let peerId, !peerId.isEmpty else {
            teardownRemote(sendBye: false)
            return
        }
        let key = "\(peerId)|\(role)"
        if remoteSessionKey != key {
            teardownRemote(sendBye: false)
            remoteSessionKey = key
            remoteRole = role
            remotePeerId = peerId
            remoteFallbackDone = false
        }
        guard !remoteFallbackDone, remotePeer == nil,
              !remoteStarting else { return }
        if role == "host" {
            startRemoteHost()
        } else {
            // 主控等被控 offer：8 秒无帧（含 offer 没来）
            // 回退 JPEG（轮询本来就在跑，不假装在等 WebRTC）。
            startRemoteWatchdog()
        }
    }

    private func startRemoteHost() {
        remoteStarting = true
        let epoch = remoteEpoch
        startRemoteWatchdog()
        Task { @MainActor [weak self] in
            guard let self else { return }
            defer { self.remoteStarting = false }
            let iceServers = await self.fetchIceServers(context: "远控")
            guard epoch == self.remoteEpoch,
                  self.remoteRole == "host",
                  self.remotePeer == nil,
                  !self.remoteFallbackDone else { return }
            do {
                let peer = try self.makeRemotePeer(config: LlRtcConfig(
                    iceServers: iceServers,
                    sendVideoCodec: "h264",
                    recvVideo: false,
                    sendAudio: false,
                    recvAudio: false,
                    dataChannels: true,
                    decodeVp8: false), epoch: epoch)
                self.remotePeer = peer
                self.wireRemoteEncoder(peer: peer)
                let offer = try peer.createOffer()
                guard let engine = self.engine else {
                    throw LlRtcError(
                        code: -1, message: "内核未连接，offer 未发出")
                }
                _ = try await engine.remoteWebRtcOffer(sdp: offer)
                self.log("WebRTC 远控 offer 已发出，等待对方 answer 与 ICE 连接（接通前继续 JPEG 画面）")
            } catch {
                self.fallbackRemote(
                    reason: "建连失败：\(Self.describe(error))",
                    sendBye: false)
            }
        }
    }

    private func makeRemotePeer(
        config: LlRtcConfig, epoch: Int
    ) throws -> LlRtcPeer {
        let decoder = remoteDecoder
        return try LlRtcPeer(
            config: config,
            onEvent: { [weak self] event in
                Task { @MainActor [weak self] in
                    self?.handleRemotePeerEvent(event, epoch: epoch)
                }
            },
            onMedia: { [weak self] frame in
                // 解码在 llwebrtc 回调线程做，不占主线程。
                let image = Self.decodeVideoFrame(frame, decoder: decoder)
                Task { @MainActor [weak self] in
                    self?.handleRemoteMedia(
                        frame: frame, image: image, epoch: epoch)
                }
            })
    }

    private func wireRemoteEncoder(peer: LlRtcPeer) {
        remoteEncoder.setTarget(
            maxWidth: remoteMaxWidth, fps: remoteFps)
        let fps = remoteFps
        remoteEncoder.onEncoded = { [weak self, weak peer] data, _ in
            guard let peer else { return }
            do {
                try peer.sendVideo(
                    codec: 0, data: data,
                    durationMs: UInt32(max(1, 1000 / max(1, fps))))
            } catch {
                Task { @MainActor [weak self] in
                    self?.noteRemoteSendError(error)
                }
            }
        }
    }

    /// 入站 remoteWebRtc* 事件（facade 已做会话/方向门控）。
    func handleRemoteEvent(type: String, payload: JSONValue) {
        switch type {
        case "remoteWebRtcOffer":
            guard remoteRole == "controller",
                  let sdp = payload["sdp"]?.stringValue,
                  !sdp.isEmpty else {
                log("收到远控 WebRTC offer 但本机不是主控会话，已忽略")
                return
            }
            if remoteFallbackDone {
                log("收到远控 WebRTC offer，但本会话已回退 JPEG，不再建连")
                return
            }
            acceptRemoteOffer(sdp: sdp)
        case "remoteWebRtcAnswer":
            guard remoteRole == "host",
                  let peer = remotePeer,
                  let sdp = payload["sdp"]?.stringValue,
                  sdp != remoteLastRemoteSdp else { return }
            do {
                try peer.setRemoteDescription(sdp: sdp, isOffer: false)
                remoteLastRemoteSdp = sdp
                remoteDescSet = true
                flushRemoteIceBuffer()
                log("已收到对方 WebRTC answer，ICE 连接中")
            } catch {
                fallbackRemote(
                    reason: "设置 answer 失败：\(Self.describe(error))",
                    sendBye: true)
            }
        case "remoteWebRtcIce":
            guard let candidate = payload["candidate"]?.stringValue,
                  !candidate.isEmpty,
                  !remoteSeenCandidates.contains(candidate) else {
                return
            }
            remoteSeenCandidates.insert(candidate)
            let item = (candidate, payload["sdpMid"]?.stringValue,
                        payload["sdpMLineIndex"]?.intValue)
            if let peer = remotePeer, remoteDescSet {
                addRemoteCandidate(peer: peer, item: item)
            } else {
                remoteIceBuffer.append(item)
            }
        case "remoteWebRtcIceComplete":
            log("对方 ICE 收集完成")
        case "remoteWebRtcBye":
            let reason = payload["reason"]?.stringValue ?? ""
            fallbackRemote(
                reason: "对方拆除 WebRTC 媒体轨\(reason.isEmpty ? "" : "（\(reason)）")",
                sendBye: false)
        case "remoteWebRtcDropped":
            let message = payload["message"]?.stringValue ?? ""
            log("远控 WebRTC 信令被内核丢弃：\(message)（JPEG 通道不受影响）")
        default:
            break
        }
    }

    private func acceptRemoteOffer(sdp: String) {
        if let peer = remotePeer {
            // 重协商 offer：同 PC 重新 set_remote + answer。
            guard sdp != remoteLastRemoteSdp else { return }
            answerRemoteOffer(peer: peer, sdp: sdp)
            return
        }
        guard !remoteStarting else { return }
        remoteStarting = true
        let epoch = remoteEpoch
        startRemoteWatchdog()
        Task { @MainActor [weak self] in
            guard let self else { return }
            defer { self.remoteStarting = false }
            let iceServers = await self.fetchIceServers(context: "远控")
            guard epoch == self.remoteEpoch,
                  self.remoteRole == "controller",
                  self.remotePeer == nil,
                  !self.remoteFallbackDone else { return }
            do {
                let peer = try self.makeRemotePeer(config: LlRtcConfig(
                    iceServers: iceServers,
                    // 主控不发视频轨（llwebrtc 支持 "none"）。
                    sendVideoCodec: "none",
                    recvVideo: true,
                    sendAudio: false,
                    recvAudio: false,
                    dataChannels: true,
                    decodeVp8: false), epoch: epoch)
                self.remotePeer = peer
                self.answerRemoteOffer(peer: peer, sdp: sdp)
            } catch {
                self.fallbackRemote(
                    reason: "建连失败：\(Self.describe(error))",
                    sendBye: false)
            }
        }
    }

    private func answerRemoteOffer(peer: LlRtcPeer, sdp: String) {
        do {
            try peer.setRemoteDescription(sdp: sdp, isOffer: true)
            remoteLastRemoteSdp = sdp
            remoteDescSet = true
            flushRemoteIceBuffer()
            let answer = try peer.createAnswer()
            guard let engine else {
                throw LlRtcError(
                    code: -1, message: "内核未连接，answer 未发出")
            }
            Task { @MainActor [weak self] in
                do {
                    _ = try await engine.remoteWebRtcAnswer(sdp: answer)
                    self?.log("WebRTC 远控 answer 已发出，等待 ICE 连接与首帧（接通前继续 JPEG 画面）")
                } catch {
                    self?.fallbackRemote(
                        reason: "answer 发出失败：\(Self.describe(error))",
                        sendBye: false)
                }
            }
        } catch {
            fallbackRemote(
                reason: "处理 offer 失败：\(Self.describe(error))",
                sendBye: true)
        }
    }

    private func flushRemoteIceBuffer() {
        guard let peer = remotePeer, remoteDescSet else { return }
        let buffered = remoteIceBuffer
        remoteIceBuffer = []
        for item in buffered {
            addRemoteCandidate(peer: peer, item: item)
        }
    }

    private func addRemoteCandidate(
        peer: LlRtcPeer, item: (String, String?, Int?)
    ) {
        do {
            try peer.addIceCandidate(
                candidate: item.0, sdpMid: item.1,
                sdpMLineIndex: item.2)
        } catch {
            if !remoteIceErrorLogged {
                remoteIceErrorLogged = true
                log("添加对方 ICE candidate 失败：\(Self.describe(error))（继续等待其余 candidate）")
            }
        }
    }

    private func handleRemotePeerEvent(_ event: LlRtcEvent, epoch: Int) {
        guard epoch == remoteEpoch, remotePeer != nil else { return }
        switch event {
        case .iceCandidate(let candidate, let mid, let mline):
            guard !candidate.isEmpty, let engine else { return }
            Task { @MainActor [weak self] in
                do {
                    _ = try await engine.remoteWebRtcIce(
                        candidate: candidate, sdpMid: mid,
                        sdpMLineIndex: mline)
                } catch {
                    guard let self, !self.remoteIceErrorLogged else {
                        return
                    }
                    self.remoteIceErrorLogged = true
                    self.log("本地 ICE candidate 发出失败：\(Self.describe(error))")
                }
            }
        case .iceComplete:
            guard let engine else { return }
            Task { _ = try? await engine.remoteWebRtcIceComplete() }
        case .connectionState(let state):
            remoteConnState = state
            switch state {
            case "connected", "completed":
                remoteConnected = true
                if remoteRole == "host" {
                    remoteEncoder.requestKeyframe()
                    if !remoteVideoLive {
                        remoteVideoLive = true
                        log("WebRTC 远控已连接（H264 媒体轨），停止 JPEG 画面上行")
                        onRemoteLiveChanged?()
                    }
                } else {
                    log("WebRTC 远控已连接，等待首帧画面")
                }
            case "failed":
                fallbackRemote(reason: "ICE 连接失败", sendBye: true)
            case "disconnected":
                if remoteVideoLive {
                    log("WebRTC 远控连接中断（disconnected），8 秒未恢复将回退 JPEG")
                    scheduleRemoteDisconnectCheck(epoch: epoch)
                }
            case "closed":
                if !remoteFallbackDone {
                    fallbackRemote(
                        reason: "PeerConnection 已关闭", sendBye: false)
                }
            default:
                break
            }
        case .dataChannel(let label, let data):
            // 被控收输入；主控不该收到（收到也只记日志）。
            guard remoteRole == "host" else {
                log("主控收到 DataChannel 数据（\(label)），已忽略")
                return
            }
            guard let json = try? JSONDecoder().decode(
                JSONValue.self, from: data) else {
                log("DataChannel 输入数据非 JSON（\(label)），已丢弃")
                return
            }
            onRemoteInput?(json)
        case .track(let kind):
            log("WebRTC 远控收到媒体轨：\(kind ?? "未知")")
            // 无 RTCP PLI 事件：对端轨到达/连接时主动发
            // 关键帧，周期关键帧（2 秒）兜底丢包恢复。
            if remoteRole == "host" {
                remoteEncoder.requestKeyframe()
            }
        case .error(let message):
            log("WebRTC 远控内部错误：\(message)")
        case .unknown(let json):
            log("WebRTC 远控未知事件：\(json["type"]?.stringValue ?? "?")")
        }
    }

    private func handleRemoteMedia(
        frame: LlRtcMediaFrame, image: CGImage?, epoch: Int
    ) {
        guard epoch == remoteEpoch, remoteRole == "controller" else {
            return
        }
        if let image {
            if !remoteVideoLive {
                remoteVideoLive = true
                remoteWatchdog?.cancel()
                remoteWatchdog = nil
                log("WebRTC 远控首帧已到（H264 硬解），停止 JPEG 帧轮询")
                onRemoteLiveChanged?()
            }
            onRemoteFrame?(image)
        } else if frame.kind == 0,
                  remoteDecoder.consecutiveFailures >= 30,
                  !remoteFallbackDone {
            fallbackRemote(
                reason: "H264 解码连续失败 \(remoteDecoder.consecutiveFailures) 帧",
                sendBye: true)
        }
    }

    /// 被控采集帧上行（WebRTC 已连接才编码发送；未连接时
    /// JPEG 通道在跑，不浪费硬编）。
    func sendScreenBuffer(_ pixelBuffer: CVPixelBuffer) {
        guard remoteRole == "host", remotePeer != nil,
              remoteConnected, !remoteFallbackDone else { return }
        remoteEncoder.setTarget(
            maxWidth: remoteMaxWidth, fps: remoteFps)
        if !remoteEncoder.encode(pixelBuffer),
           remoteEncoder.consecutiveFailures >= 30 {
            fallbackRemote(
                reason: "H264 硬编连续失败 \(remoteEncoder.consecutiveFailures) 帧",
                sendBye: true)
        }
    }

    /// 主控输入优先 DataChannel。返回 false 时 AppState
    /// 回退 remote.sendInput（权限门控在 AppState 先判）。
    func sendRemoteInput(event: [String: JSONValue]) -> Bool {
        guard remoteRole == "controller", let peer = remotePeer,
              !remoteFallbackDone,
              let data = try? JSONEncoder().encode(
                JSONValue.object(event)) else {
            return false
        }
        let kind = event["kind"]?.stringValue ?? ""
        let label = ["pointerMove", "mouseMove", "move",
                     "wheel", "scroll"].contains(kind)
            ? "ll-pointer" : "ll-input"
        return peer.trySendData(label: label, data: data)
    }

    private func noteRemoteSendError(_ error: Error) {
        guard !remoteSendErrorLogged else { return }
        remoteSendErrorLogged = true
        log("WebRTC 远控帧发送失败：\(Self.describe(error))（持续失败将由看门狗/断连回退 JPEG）")
    }

    private func startRemoteWatchdog() {
        guard remoteWatchdog == nil, !remoteVideoLive else { return }
        let epoch = remoteEpoch
        remoteWatchdog = Task { @MainActor [weak self] in
            try? await Task.sleep(nanoseconds: 8_000_000_000)
            guard let self, !Task.isCancelled,
                  epoch == self.remoteEpoch,
                  !self.remoteVideoLive,
                  !self.remoteFallbackDone,
                  self.remoteSessionKey != nil else { return }
            self.fallbackRemote(
                reason: self.remoteRole == "host"
                    ? "8 秒无连接" : "8 秒无连接/无画面帧",
                sendBye: self.remotePeer != nil)
        }
    }

    private func scheduleRemoteDisconnectCheck(epoch: Int) {
        Task { @MainActor [weak self] in
            try? await Task.sleep(nanoseconds: 8_000_000_000)
            guard let self, epoch == self.remoteEpoch,
                  self.remoteConnState == "disconnected",
                  !self.remoteFallbackDone else { return }
            self.fallbackRemote(
                reason: "连接中断 8 秒未恢复", sendBye: true)
        }
    }

    /// 回退 JPEG：关 PC、恢复 JPEG 通道、本会话不重试。
    private func fallbackRemote(reason: String, sendBye: Bool) {
        guard remoteSessionKey != nil, !remoteFallbackDone else {
            return
        }
        remoteFallbackDone = true
        let wasLive = remoteVideoLive
        closeRemotePeer()
        log("WebRTC 远控未接通（\(reason)），已回退 JPEG 画面通道")
        if sendBye, let engine {
            Task {
                _ = try? await engine.remoteWebRtcBye(reason: reason)
            }
        }
        if wasLive {
            onRemoteLiveChanged?()
        }
    }

    private func closeRemotePeer() {
        remoteEpoch += 1
        remoteWatchdog?.cancel()
        remoteWatchdog = nil
        remotePeer?.close()
        remotePeer = nil
        remoteStarting = false
        remoteConnected = false
        remoteConnState = ""
        remoteDescSet = false
        remoteVideoLive = false
        remoteIceBuffer = []
        remoteSeenCandidates = []
        remoteLastRemoteSdp = nil
        remoteIceErrorLogged = false
        remoteSendErrorLogged = false
        remoteEncoder.onEncoded = nil
        remoteEncoder.reset()
        remoteDecoder.reset()
    }

    /// 会话结束拆除（下个会话可重新尝试 WebRTC）。
    func teardownRemote(sendBye: Bool) {
        if sendBye, remotePeer != nil, let engine {
            Task {
                _ = try? await engine.remoteWebRtcBye(
                    reason: "session ended")
            }
        }
        closeRemotePeer()
        remoteSessionKey = nil
        remoteRole = nil
        remotePeerId = nil
        remoteFallbackDone = false
    }

    // MARK: - 通话会话同步

    /// AppState 每次 applyCallState 调用。
    func syncCall(state: String, peerId: String?, video: Bool) {
        callStateKnown = state
        if let peerId { callPeerId = peerId }
        callVideo = video
        switch state {
        case "idle", "ended":
            teardownCall()
        case "active":
            // 接通后 8 秒无连接/无媒体帧回退信令帧。建连
            // 动作可能比 active 晚到（接听回报/轮询竞态），
            // 不因 peer 暂缺立即判死，看门狗统一裁决；
            // 期间信令帧本来就在跑，不假装 WebRTC。
            if !callLive, !callFallbackDone, !callWatchdogStarted {
                callWatchdogStarted = true
                startCallWatchdog()
            }
        default:
            break
        }
    }

    /// 内核 callActions 执行（outcome 与 callActions 事件
    /// 两路都进这里，靠 generation/去重防重复执行）。
    func handleCallActions(_ actions: [JSONValue], video: Bool) {
        guard !actions.isEmpty else { return }
        let previous = callActionChain
        callActionChain = Task { @MainActor [weak self] in
            await previous?.value
            guard let self else { return }
            for action in actions {
                await self.executeCallAction(action, video: video)
            }
        }
    }

    private func executeCallAction(
        _ action: JSONValue, video: Bool
    ) async {
        let type = action["type"]?.stringValue ?? ""
        let generation = action["generation"]?.intValue.map {
            Int64($0)
        }
        switch type {
        case "createPeerConnection":
            guard let generation else { return }
            if callPeer != nil, callGeneration == generation {
                return
            }
            // 新一代 PC：清旧状态（含回退标记，新通话重试）。
            closeCallPeer()
            callGeneration = generation
            callPeerId = action["peerId"]?.stringValue ?? callPeerId
            callVideo = video
            callFallbackDone = false
            callOfferSent = false
            callAnswerSent = false
            callWatchdogStarted = false
            await ensureCallPeer(generation: generation)
        case "createOffer":
            guard let generation,
                  let peer = await ensureCallPeer(
                    generation: generation),
                  !callOfferSent else { return }
            callOfferSent = true
            do {
                let offer = try peer.createOffer()
                guard let engine else {
                    throw LlRtcError(
                        code: -1, message: "内核未连接，offer 未回报")
                }
                _ = try await engine.callLocalOffer(
                    generation: generation, sdp: offer)
                log("通话 WebRTC offer 已回报，等待对方接听")
            } catch {
                fallbackCall(
                    reason: "offer 生成/回报失败：\(Self.describe(error))")
            }
        case "setRemoteDescription":
            guard let generation,
                  let peer = await ensureCallPeer(
                    generation: generation),
                  let sdp = action["sdp"]?.stringValue,
                  !sdp.isEmpty, sdp != callLastRemoteSdp else {
                return
            }
            do {
                try peer.setRemoteDescription(
                    sdp: sdp,
                    isOffer: action["kind"]?.stringValue == "offer")
                callLastRemoteSdp = sdp
                callDescSet = true
                flushCallIceBuffer()
            } catch {
                fallbackCall(
                    reason: "设置远端 SDP 失败：\(Self.describe(error))")
            }
        case "createAnswer":
            guard let generation,
                  let peer = await ensureCallPeer(
                    generation: generation),
                  !callAnswerSent else { return }
            callAnswerSent = true
            do {
                let answer = try peer.createAnswer()
                guard let engine else {
                    throw LlRtcError(
                        code: -1, message: "内核未连接，answer 未回报")
                }
                _ = try await engine.callLocalAnswer(
                    generation: generation, sdp: answer)
                log("通话 WebRTC answer 已回报，ICE 连接中")
            } catch {
                fallbackCall(
                    reason: "answer 生成/回报失败：\(Self.describe(error))")
            }
        case "addIceCandidate":
            guard let candidate = action["candidate"]?.stringValue,
                  !candidate.isEmpty,
                  !callSeenCandidates.contains(candidate) else {
                return
            }
            callSeenCandidates.insert(candidate)
            let item = (candidate, action["sdpMid"]?.stringValue,
                        action["sdpMLineIndex"]?.intValue)
            if let peer = callPeer, callDescSet {
                addCallCandidate(peer: peer, item: item)
            } else {
                callIceBuffer.append(item)
            }
        case "createDataChannel":
            // 通话 PC 配置 dataChannels=false（媒体走 RTP
            // 轨）；内核若要求建通道，如实记日志不假装。
            log("通话内核要求 DataChannel（\(action["label"]?.stringValue ?? "?")），本壳通话媒体走 RTP 轨，未建通道")
        case "closePeerConnection":
            teardownCall()
        default:
            log("通话未知 callAction：\(type)")
        }
    }

    private func ensureCallPeer(
        generation: Int64
    ) async -> LlRtcPeer? {
        if let callPeer {
            return callGeneration == generation ? callPeer : nil
        }
        guard !callFallbackDone else { return nil }
        if callGeneration == nil {
            callGeneration = generation
        }
        guard callGeneration == generation else { return nil }
        let epoch = callEpoch
        let iceServers = await fetchIceServers(context: "通话")
        guard epoch == callEpoch, callPeer == nil,
              callGeneration == generation,
              !callFallbackDone else {
            return callPeer
        }
        do {
            let decoder = callDecoder
            let peer = try LlRtcPeer(
                config: LlRtcConfig(
                    iceServers: iceServers,
                    sendVideoCodec: "h264",
                    recvVideo: true,
                    sendAudio: true,
                    recvAudio: true,
                    dataChannels: false,
                    decodeVp8: false),
                onEvent: { [weak self] event in
                    Task { @MainActor [weak self] in
                        self?.handleCallPeerEvent(event, epoch: epoch)
                    }
                },
                onMedia: { [weak self] frame in
                    let image = Self.decodeVideoFrame(
                        frame, decoder: decoder)
                    Task { @MainActor [weak self] in
                        self?.handleCallMedia(
                            frame: frame, image: image, epoch: epoch)
                    }
                })
            callPeer = peer
            callEncoder.setTarget(maxWidth: 640, fps: 15)
            callEncoder.onEncoded = { [weak self, weak peer] data, _ in
                guard let peer else { return }
                do {
                    try peer.sendVideo(
                        codec: 0, data: data, durationMs: 66)
                } catch {
                    Task { @MainActor [weak self] in
                        self?.noteCallSendError(error)
                    }
                }
            }
            return peer
        } catch {
            fallbackCall(
                reason: "建 PeerConnection 失败：\(Self.describe(error))")
            return nil
        }
    }

    private func flushCallIceBuffer() {
        guard let peer = callPeer, callDescSet else { return }
        let buffered = callIceBuffer
        callIceBuffer = []
        for item in buffered {
            addCallCandidate(peer: peer, item: item)
        }
    }

    private func addCallCandidate(
        peer: LlRtcPeer, item: (String, String?, Int?)
    ) {
        do {
            try peer.addIceCandidate(
                candidate: item.0, sdpMid: item.1,
                sdpMLineIndex: item.2)
        } catch {
            if !callIceErrorLogged {
                callIceErrorLogged = true
                log("添加对方通话 ICE candidate 失败：\(Self.describe(error))")
            }
        }
    }

    private func handleCallPeerEvent(_ event: LlRtcEvent, epoch: Int) {
        guard epoch == callEpoch, callPeer != nil,
              let generation = callGeneration else { return }
        switch event {
        case .iceCandidate(let candidate, let mid, let mline):
            guard !candidate.isEmpty, let engine else { return }
            Task { @MainActor [weak self] in
                do {
                    _ = try await engine.callLocalCandidate(
                        generation: generation, candidate: candidate,
                        sdpMid: mid, sdpMLineIndex: mline)
                } catch {
                    guard let self, !self.callIceErrorLogged else {
                        return
                    }
                    self.callIceErrorLogged = true
                    self.log("本地通话 ICE candidate 回报失败：\(Self.describe(error))")
                }
            }
        case .iceComplete:
            break
        case .connectionState(let state):
            callConnState = state
            reportCallIceState(state, generation: generation)
            switch state {
            case "connected", "completed":
                callConnected = true
                if !callLive {
                    callLive = true
                    callWatchdog?.cancel()
                    callWatchdog = nil
                    callEncoder.requestKeyframe()
                    log("通话 WebRTC 已连接（H264/PCM 媒体轨），停止信令帧")
                }
            case "failed":
                fallbackCall(reason: "ICE 连接失败")
            case "disconnected":
                if callLive {
                    log("通话 WebRTC 连接中断（disconnected），8 秒未恢复将回退信令帧")
                    scheduleCallDisconnectCheck(epoch: epoch)
                }
            case "closed":
                if !callFallbackDone, callStateKnown == "active" {
                    fallbackCall(reason: "PeerConnection 已关闭")
                }
            default:
                break
            }
        case .dataChannel(let label, _):
            log("通话收到 DataChannel 数据（\(label)），已忽略")
        case .track(let kind):
            log("通话收到媒体轨：\(kind ?? "未知")")
            callEncoder.requestKeyframe()
        case .error(let message):
            log("通话 WebRTC 内部错误：\(message)")
        case .unknown(let json):
            log("通话 WebRTC 未知事件：\(json["type"]?.stringValue ?? "?")")
        }
    }

    private func reportCallIceState(
        _ state: String, generation: Int64
    ) {
        // 内核只接受枚举内状态；connecting 映射 checking，
        // 其余未知状态不回报（避免报错刷日志）。
        let mapped: String?
        switch state {
        case "new", "checking", "connected", "completed",
             "disconnected", "failed", "closed":
            mapped = state
        case "connecting":
            mapped = "checking"
        default:
            mapped = nil
        }
        guard let mapped, let engine else { return }
        Task {
            _ = try? await engine.callIceState(
                generation: generation, state: mapped)
        }
    }

    private func handleCallMedia(
        frame: LlRtcMediaFrame, image: CGImage?, epoch: Int
    ) {
        guard epoch == callEpoch, callPeer != nil else { return }
        switch frame.kind {
        case 1:
            // 远端音频 PCM16：现有播放器直接播。
            if !frame.data.isEmpty {
                markCallLiveByMedia()
                onCallAudio?(frame.data)
            }
        case 0, 2:
            if let image {
                markCallLiveByMedia()
                onCallVideo?(image)
            } else if frame.kind == 0,
                      callDecoder.consecutiveFailures >= 30,
                      !callFallbackDone {
                fallbackCall(
                    reason: "H264 解码连续失败 \(callDecoder.consecutiveFailures) 帧")
            }
        default:
            break
        }
    }

    private func markCallLiveByMedia() {
        guard !callLive else { return }
        callLive = true
        callWatchdog?.cancel()
        callWatchdog = nil
        log("通话 WebRTC 媒体帧已到，停止信令帧")
    }

    /// 麦克风 PCM16 上行。返回 false 时 AppState 走
    /// call.sendMediaFrame 信令帧。
    func sendCallAudio(_ data: Data) -> Bool {
        guard callLive, let peer = callPeer,
              !callFallbackDone else { return false }
        do {
            try peer.sendAudioPcm16(data: data, sampleRate: 16_000)
            return true
        } catch {
            noteCallSendError(error)
            return false
        }
    }

    /// 摄像头帧上行（硬编 Annex-B）。返回 false 时
    /// AppState 的 JPEG 信令帧继续走。
    func sendCallVideoBuffer(_ pixelBuffer: CVPixelBuffer) -> Bool {
        guard callLive, callVideo, callPeer != nil,
              !callFallbackDone else { return false }
        if !callEncoder.encode(pixelBuffer),
           callEncoder.consecutiveFailures >= 30 {
            fallbackCall(
                reason: "H264 硬编连续失败 \(callEncoder.consecutiveFailures) 帧")
            return false
        }
        return true
    }

    private func noteCallSendError(_ error: Error) {
        guard !callSendErrorLogged else { return }
        callSendErrorLogged = true
        log("通话 WebRTC 帧发送失败：\(Self.describe(error))")
    }

    private func startCallWatchdog() {
        callWatchdog?.cancel()
        let epoch = callEpoch
        callWatchdog = Task { @MainActor [weak self] in
            try? await Task.sleep(nanoseconds: 8_000_000_000)
            guard let self, !Task.isCancelled,
                  epoch == self.callEpoch,
                  self.callStateKnown == "active",
                  !self.callLive,
                  !self.callFallbackDone else { return }
            self.fallbackCall(
                reason: self.callPeer == nil
                    ? "接通后 8 秒未收到建连动作"
                    : "接通后 8 秒无连接/无媒体帧")
        }
    }

    private func scheduleCallDisconnectCheck(epoch: Int) {
        Task { @MainActor [weak self] in
            try? await Task.sleep(nanoseconds: 8_000_000_000)
            guard let self, epoch == self.callEpoch,
                  self.callConnState == "disconnected",
                  !self.callFallbackDone else { return }
            self.fallbackCall(reason: "连接中断 8 秒未恢复")
        }
    }

    /// 回退信令帧：关 PC，AppState 分流自动恢复
    /// call.sendMediaFrame（callLive=false）。
    private func fallbackCall(reason: String) {
        guard !callFallbackDone else { return }
        callFallbackDone = true
        closeCallPeer()
        log("通话 WebRTC 未接通（\(reason)），已回退 JPEG/PCM 信令帧")
        onCallNote?("通话走信令帧通道（WebRTC 未接通：\(reason)）")
    }

    private func closeCallPeer() {
        callEpoch += 1
        callWatchdog?.cancel()
        callWatchdog = nil
        callPeer?.close()
        callPeer = nil
        callConnected = false
        callConnState = ""
        callDescSet = false
        callLive = false
        callIceBuffer = []
        callSeenCandidates = []
        callLastRemoteSdp = nil
        callIceErrorLogged = false
        callSendErrorLogged = false
        callEncoder.onEncoded = nil
        callEncoder.reset()
        callDecoder.reset()
    }

    func teardownCall() {
        closeCallPeer()
        callGeneration = nil
        callFallbackDone = false
        callOfferSent = false
        callAnswerSent = false
        callWatchdogStarted = false
    }

    func teardownAll() {
        teardownRemote(sendBye: false)
        teardownCall()
    }

    // MARK: - 共用

    /// media_cb 视频帧解码（回调线程）：kind 0 H264 硬解、
    /// kind 2 I420 转换；音频/未知返回 nil。
    private nonisolated static func decodeVideoFrame(
        _ frame: LlRtcMediaFrame, decoder: H264Decoder
    ) -> CGImage? {
        switch frame.kind {
        case 0:
            guard frame.codec == 0 else { return nil }
            return decoder.decode(annexB: frame.data)
        case 2:
            return I420Converter.cgImage(
                data: frame.data,
                width: frame.width, height: frame.height)
        default:
            return nil
        }
    }

    private nonisolated static func describe(_ error: Error) -> String {
        if let rtcError = error as? LlRtcError {
            return rtcError.userMessage
        }
        if let coreError = error as? LlcoreError {
            return coreError.userMessage
        }
        return "\(error)"
    }
}
