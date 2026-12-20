import LittleLawCore
import SwiftUI
#if os(iOS)
import UIKit
#endif

/// 协助页：远程协助一级入口——申请协助、被申请授权、无人值守、记录。
/// iOS 入口在工作台快捷动作与设备详情（底部 tab 不放协助）；
/// macOS 左栏直接有协助项。
///
/// 能力上限如实标注：iOS 被控只能看屏指导（ReplayKit 共享 +
/// 标注/语音），系统禁止注入触控，任何 App 同上限。
/// 主控方（看对方屏幕）各平台都可以，待 WebRTC 媒体管线联调。
struct AssistView: View {
    @EnvironmentObject private var state: AppState
    /// 从设备详情进入时带目标设备；从工作台进入时为空、需先选设备。
    var targetPeer: Peer? = nil

    @State private var unattendedEnabled = false
    @State private var notice: String?

    var body: some View {
        List {
            Section("申请协助") {
                if let targetPeer {
                    LabeledContent("目标设备", value: targetPeer.deviceName)
                    Button("申请查看对方屏幕") {
                        // TODO: 内核 remote 申请 + ScreenShareReceiving.startViewing。
                        notice = "看屏接收端未实现：待 WebRTC 媒体管线与内核 remote 信令联调"
                    }
                } else if state.peers.isEmpty {
                    EmptyStateView(
                        title: "还没有可协助的设备",
                        message: "先配对一台设备，再从这里或设备页申请协助")
                } else {
                    ForEach(state.peers) { peer in
                        NavigationLink {
                            AssistView(targetPeer: peer)
                        } label: {
                            Text(peer.deviceName)
                        }
                    }
                }
                if let notice {
                    Text(notice)
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                }
            }
            Section("本机被协助") {
                Text(AssistCapability.local.userDescription)
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                #if os(iOS)
                // TODO: RPSystemBroadcastPickerView 选 Broadcast Extension
                // 开始共享；扩展见 LittleLawBroadcast/SampleHandler.swift。
                // 骨架不放假按钮冒充可点，文案说明走系统选择器。
                Text("开始共享需通过系统广播选择器启动扩展，待真机联调接入")
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                #endif
                Toggle("无人值守（预先授权）", isOn: $unattendedEnabled)
                    .disabled(true)
                Text("无人值守需单独设密码并预先开启，骨架阶段禁用")
                    .font(.footnote)
                    .foregroundStyle(.secondary)
            }
            Section("协助记录") {
                EmptyStateView(title: "暂无协助记录")
            }
        }
        .navigationTitle("协助")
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
                if let fingerprint = state.info?.fingerprint {
                    LabeledContent("指纹") {
                        Text(String(fingerprint.prefix(16)) + "…")
                            .monospaced()
                            .font(.footnote)
                    }
                }
                Text("安全码与配对对象有关，在设备详情内核对")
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
            "中继连接",
            value: state.transportSettings.normalizedRendezvousUrl.isEmpty
                ? "未配置中转"
                : (status.rendezvousConnected ? "已连接" : "未连接"))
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
