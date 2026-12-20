import LittleLawCore
import SwiftUI
#if os(iOS)
import UIKit
#endif

/// 协助页：待确认配对请求、申请协助、远控会话、状态日志。
/// 信令走 remote.* facade 真路由（中转加密通道；未连中转排队
/// 如实标注）；画面媒体（WebRTC/帧管线）未接，不放假画面。
/// iOS 入口在工作台快捷动作与设备详情（底部 tab 不放协助）；
/// macOS 左栏直接有协助项。
/// 能力上限如实标注：iOS 被控只能看屏指导，系统禁止注入触控。
struct AssistView: View {
    @EnvironmentObject private var state: AppState
    /// 从设备详情进入时带目标设备；从工作台进入时为空、需先选设备。
    var targetPeer: Peer? = nil

    var body: some View {
        List {
            pendingPairSection
            applySection
            sessionSection
            Section("本机被协助") {
                Text(AssistCapability.local.userDescription)
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                #if os(iOS)
                Text("开始共享需通过系统广播选择器启动扩展，待真机联调接入")
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                #endif
                HStack {
                    Text("无人值守（预先授权）")
                    Spacer()
                    Text("未开启")
                        .foregroundStyle(.secondary)
                }
                Text("无人值守只对你的设备开放，需单独设密码；本批未接，不放假开关")
                    .font(.footnote)
                    .foregroundStyle(.secondary)
            }
            Section("协助状态日志") {
                if state.remoteLog.isEmpty {
                    EmptyStateView(
                        title: "暂无日志",
                        message: "发起或接受协助后，这里记录信令结果")
                } else {
                    ForEach(state.remoteLog.indices, id: \.self) { index in
                        Text(state.remoteLog[index])
                            .font(.footnote)
                            .foregroundStyle(.secondary)
                    }
                }
            }
            Section("协助记录") {
                EmptyStateView(title: "暂无协助记录")
            }
        }
        .navigationTitle("协助")
        .refreshable { await state.refresh() }
    }

    /// 待确认配对请求（pairing.pendingRequests 真数据；
    /// 弹窗之外在这里也能处理，弹窗关掉不丢）。
    @ViewBuilder
    private var pendingPairSection: some View {
        if state.pendingPairRequests.isEmpty {
            Section {
                EmptyStateView(
                    title: "暂无待确认的请求",
                    message: "有人请求配对或协助时，会出现在这里")
            }
        } else {
            Section("待确认配对请求") {
                ForEach(state.pendingPairRequests) { request in
                    VStack(alignment: .leading, spacing: 6) {
                        Text("\(request.displayName) 请求与你配对")
                            .font(.headline)
                        Text("安全码 \(Format.pin(request.pin)) · 请与对方核对一致后再确认")
                            .font(.footnote)
                            .foregroundStyle(.secondary)
                        HStack(spacing: 12) {
                            Button("确认配对") {
                                Task {
                                    await state.respondPair(
                                        request: request, accept: true)
                                }
                            }
                            .buttonStyle(.borderedProminent)
                            Button("拒绝") {
                                Task {
                                    await state.respondPair(
                                        request: request, accept: false)
                                }
                            }
                            .buttonStyle(.bordered)
                        }
                    }
                    .padding(.vertical, 4)
                }
            }
        }
    }

    @ViewBuilder
    private var applySection: some View {
        Section("申请协助") {
            if let targetPeer {
                LabeledContent("目标设备", value: targetPeer.displayName)
                LabeledContent(
                    "链路", value: state.linkText(peerId: targetPeer.deviceId))
                Button("申请查看对方屏幕") {
                    Task { await state.remoteRequest(peer: targetPeer) }
                }
                .disabled(state.remoteState.state != "idle" || !state.engineReady)
            } else if state.peers.isEmpty {
                EmptyStateView(
                    title: "还没有可协助的设备",
                    message: "先配对一台设备，再从这里或设备页申请协助")
            } else {
                ForEach(state.peers) { peer in
                    HStack {
                        VStack(alignment: .leading, spacing: 2) {
                            Text(peer.displayName)
                            Text(state.linkText(peerId: peer.deviceId))
                                .font(.footnote)
                                .foregroundStyle(.secondary)
                        }
                        Spacer()
                        Button("申请协助") {
                            Task { await state.remoteRequest(peer: peer) }
                        }
                        .buttonStyle(.bordered)
                        .disabled(state.remoteState.state != "idle")
                    }
                }
            }
            Toggle("允许对方操作（鼠标与键盘）", isOn: $state.permInput)
            Toggle("同步剪贴板", isOn: $state.permClipboard)
            Toggle("传输文件", isOn: $state.permFile)
            Text("权限随协助申请/授权发出；关闭「允许对方操作」即仅查看")
                .font(.footnote)
                .foregroundStyle(.secondary)
        }
    }

    @ViewBuilder
    private var sessionSection: some View {
        Section("远控会话") {
            LabeledContent("状态", value: sessionStateText)
            if state.remoteState.queuedSignals > 0 {
                LabeledContent(
                    "排队信令",
                    value: "\(state.remoteState.queuedSignals) 条（中转连上后自动发出）")
            }
            if state.remoteState.state == "incoming",
               let peerId = state.remoteState.peerId {
                HStack(spacing: 12) {
                    Button("接受") {
                        Task {
                            await state.remoteRespond(peerId: peerId, accept: true)
                        }
                    }
                    .buttonStyle(.borderedProminent)
                    Button("拒绝") {
                        Task {
                            await state.remoteRespond(peerId: peerId, accept: false)
                        }
                    }
                    .buttonStyle(.bordered)
                }
            }
            if state.remoteState.state != "idle" {
                Button(
                    state.remoteState.state == "requesting" ? "取消申请" : "断开",
                    role: .destructive
                ) {
                    Task { await state.remoteEnd() }
                }
            }
            Text("画面未接：媒体（WebRTC/帧管线）尚未接入，不显示假画面。信令已通：申请经中转加密通道发出，结果见状态日志。")
                .font(.footnote)
                .foregroundStyle(.secondary)
        }
    }

    private var sessionStateText: String {
        let peerName = state.remoteState.peerId.map { state.peerName($0) } ?? ""
        switch state.remoteState.state {
        case "requesting": return "等待 \(peerName) 授权"
        case "incoming":
            let name = state.remoteState.pendingPeerName ?? peerName
            return "\(name) 请求协助，待你授权"
        case "active": return "与 \(peerName) 协助中"
        default: return "未连接"
        }
    }
}

/// 设置页：身份与安全码、网络与中转（transport 配置+状态）、
/// 皮肤（只染氛围）、通知、备份迁移、本地 API。
/// 未接通项占位标注待实现，不放点了没反应的假开关。
public struct SettingsView: View {
    @EnvironmentObject private var state: AppState
    /// transport 编辑草稿：点「保存并重启引擎」才落盘生效，
    /// 避免打字打一半就重建引擎。首次出现时从生效配置初始化。
    @State private var draft: TransportSettings?
    @State private var applyNotice: String?
    @State private var applying = false

    public init() {}

    public var body: some View {
        List {
            Section("身份") {
                LabeledContent("设备名", value: state.info?.deviceName ?? "未加载")
                if let model = state.info?.deviceModel, !model.isEmpty {
                    LabeledContent("设备型号", value: model)
                }
                if let deviceId = state.info?.deviceId {
                    LabeledContent("设备 ID") {
                        Text(String(deviceId.prefix(18)) + "…")
                            .monospaced()
                            .font(.footnote)
                    }
                }
                if let fingerprint = state.info?.fingerprint {
                    LabeledContent("证书指纹") {
                        Text(Format.shortFingerprint(fingerprint))
                            .monospaced()
                            .font(.footnote)
                    }
                }
                if let dataDir = state.info?.dataDir {
                    LabeledContent("数据目录") {
                        Text(dataDir)
                            .font(.footnote)
                            .lineLimit(2)
                    }
                }
                LabeledContent(
                    "文件保险库",
                    value: state.info?.vaultEnabled == true ? "已开启" : "未开启")
                LabeledContent("已配对设备", value: "\(state.peers.count) 台")
                Text("身份私钥只存在本机，换机靠加密备份迁移；安全码与配对对象有关，在设备详情内核对")
                    .font(.footnote)
                    .foregroundStyle(.secondary)
            }
            Section("网络与中转") {
                transportStatusRows
                if draft != nil {
                    Toggle("启用传输（局域网直连 + 中转）", isOn: enabledBinding)
                    Toggle("局域网发现", isOn: discoveryBinding)
                        .disabled(!(draft?.enabled ?? false))
                    TextField(
                        "中转 URL（wss://…，可空）",
                        text: rendezvousUrlBinding)
                        .autocorrectionDisabled()
                        #if os(iOS)
                        .textInputAutocapitalization(.never)
                        .keyboardType(.URL)
                        #endif
                    Text("中转 URL 留空则只走局域网直连；填了之后不在同一网络时经中转送达与离线补投。保存后重启引擎生效。")
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                    Button(applying ? "应用中…" : "保存并重启引擎") {
                        applyDraft()
                    }
                    .disabled(applying || draft == state.transportSettings)
                    if let applyNotice {
                        Text(applyNotice)
                            .font(.footnote)
                            .foregroundStyle(.secondary)
                    }
                }
                #if os(iOS)
                Text("局域网发现需要系统「本地网络」权限：首次启动传输时系统会弹窗询问；若已拒绝，请到系统设置里为 LittleLaw 打开本地网络，否则发现不到同网络设备（中转不受影响）。")
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                if let settingsUrl = URL(string: UIApplication.openSettingsURLString) {
                    Link("打开系统设置", destination: settingsUrl)
                }
                #endif
            }
            Section("皮肤") {
                Picker("氛围皮肤", selection: $state.skin) {
                    ForEach(Skin.allCases) { skin in
                        Text(skin.rawValue).tag(skin)
                    }
                }
                Text("皮肤只染背景、个人卡与我方气泡氛围，图标不变色")
                    .font(.footnote)
                    .foregroundStyle(.secondary)
            }
            Section("通用") {
                LabeledContent("通知", value: "待实现")
                LabeledContent("备份与迁移", value: "待实现")
                LabeledContent("本地 API", value: "待实现")
            }
            Section("关于") {
                LabeledContent(
                    "内核 ABI",
                    value: "\(LittleLawEngine.abiVersion)（期望 \(LittleLawEngine.expectedABIVersion)）")
            }
        }
        .navigationTitle("设置")
        .onAppear {
            if draft == nil {
                draft = state.transportSettings
            }
        }
    }

    /// 运行状态行：只认 engine.info 的 transport 字段，
    /// 配置开了但节点没跑起来时如实显示「未运行」。
    @ViewBuilder
    private var transportStatusRows: some View {
        let status = state.transportStatus
        LabeledContent(
            "传输状态",
            value: !state.transportSettings.enabled
                ? "已关闭"
                : (status.running ? "运行中" : "未运行"))
        LabeledContent(
            "当前生效",
            value: state.transportSettings.normalizedRendezvousUrl.isEmpty
                ? "未配置中转（仅局域网直连）"
                : state.transportSettings.normalizedRendezvousUrl)
        LabeledContent(
            "中继连接",
            value: state.transportSettings.normalizedRendezvousUrl.isEmpty
                ? "未启用"
                : (status.rendezvousConnected ? "已连接" : "未连接（内核自动重连中）"))
        LabeledContent("在线设备", value: "\(status.onlinePeerIds.count) 台")
        if let port = status.discoveryPort {
            LabeledContent("发现端口", value: "\(port)")
        }
    }

    private var enabledBinding: Binding<Bool> {
        Binding(
            get: { draft?.enabled ?? state.transportSettings.enabled },
            set: { newValue in
                var current = draft ?? state.transportSettings
                current.enabled = newValue
                draft = current
            })
    }

    private var discoveryBinding: Binding<Bool> {
        Binding(
            get: { draft?.discoveryEnabled ?? state.transportSettings.discoveryEnabled },
            set: { newValue in
                var current = draft ?? state.transportSettings
                current.discoveryEnabled = newValue
                draft = current
            })
    }

    private var rendezvousUrlBinding: Binding<String> {
        Binding(
            get: { draft?.rendezvousUrl ?? state.transportSettings.rendezvousUrl },
            set: { newValue in
                var current = draft ?? state.transportSettings
                current.rendezvousUrl = newValue
                draft = current
            })
    }

    private func applyDraft() {
        guard let draft else { return }
        applying = true
        applyNotice = nil
        Task { @MainActor in
            let error = await state.applyTransportSettings(draft)
            applying = false
            if let error {
                applyNotice = error
            } else {
                self.draft = state.transportSettings
                applyNotice = "已保存，引擎已按新配置重启"
            }
        }
    }
}
