import LittleLawCore
import SwiftUI

/// 工作台（首页）：个人卡（含扫一扫）、待处理置顶、快捷动作一排、
/// 我的设备全景、最近协作。协助入口在这里（与设备页双入口）。
struct WorkbenchView: View {
    @EnvironmentObject private var state: AppState
    @State private var showingScanPlaceholder = false

    var body: some View {
        List {
            Section {
                personalCard
            }
            if let error = state.lastError {
                Section {
                    Text(error)
                        .font(.footnote)
                        .foregroundStyle(.red)
                }
            }
            if !state.pendingItems.isEmpty {
                Section("待处理") {
                    ForEach(state.pendingItems) { item in
                        VStack(alignment: .leading, spacing: 2) {
                            Text(item.title)
                            if let detail = item.detail {
                                Text(detail)
                                    .font(.footnote)
                                    .foregroundStyle(.secondary)
                            }
                        }
                    }
                }
            }
            Section {
                quickActions
            }
            Section("我的设备") {
                if state.myDevices.isEmpty {
                    EmptyStateView(
                        title: "还没有其他设备",
                        message: "扫码或输入安全码，把另一台设备配对进来")
                } else {
                    ForEach(state.myDevices) { peer in
                        DeviceRow(peer: peer)
                    }
                }
            }
            Section("最近协作") {
                if state.conversations.isEmpty {
                    EmptyStateView(title: "暂无最近协作")
                } else {
                    ForEach(state.conversations.prefix(5)) { summary in
                        ConversationRow(summary: summary)
                    }
                }
            }
        }
        .navigationTitle("工作台")
        .sheet(isPresented: $showingScanPlaceholder) {
            // TODO: AVFoundation 扫码 + llcore_oob_decode / pairing.beginTapPair。
            // 骨架只占位，不假装能扫。
            EmptyStateView(
                title: "扫码配对未实现",
                message: "待接入相机扫码与 OOB 解码")
                .presentationDetents([.medium])
        }
    }

    private var personalCard: some View {
        HStack(spacing: 12) {
            VStack(alignment: .leading, spacing: 2) {
                Text(state.info?.deviceName ?? "本机")
                    .font(.headline)
                Text(fingerprintShort)
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                    .monospaced()
                Text(transportStatusText)
                    .font(.footnote)
                    .foregroundStyle(.secondary)
            }
            Spacer()
            Button {
                showingScanPlaceholder = true
            } label: {
                Image(systemName: "qrcode.viewfinder")
                    .foregroundStyle(.primary)
            }
            .accessibilityLabel("扫一扫")
        }
        .padding(12)
        .background(state.skin.personalCard, in: RoundedRectangle(cornerRadius: 16))
        .listRowInsets(EdgeInsets())
        .listRowBackground(Color.clear)
    }

    /// 在线/中继状态一句话（数据源 engine.info transport 字段）。
    private var transportStatusText: String {
        if !state.transportSettings.enabled { return "传输已关闭" }
        let status = state.transportStatus
        guard status.running else { return "传输未运行" }
        let relay = state.transportSettings.normalizedRendezvousUrl.isEmpty
            ? "未配置中转"
            : (status.rendezvousConnected ? "中继已连接" : "中继未连接")
        return "\(relay) · 在线 \(status.onlinePeerIds.count) 台"
    }

    private var fingerprintShort: String {
        guard let fingerprint = state.info?.fingerprint, fingerprint.count > 16 else {
            return "身份未加载"
        }
        return "指纹 \(fingerprint.prefix(8))…\(fingerprint.suffix(8))"
    }

    /// 快捷动作只排一排小按钮（减法定版），不重复底部 tab 已有入口。
    private var quickActions: some View {
        HStack(spacing: 8) {
            quickAction("扫码配对", "qrcode.viewfinder") {
                showingScanPlaceholder = true
            }
            quickAction("发文件", "doc.badge.plus") {}
            quickAction("剪贴板", "doc.on.clipboard") {}
            NavigationLink {
                AssistView()
            } label: {
                quickActionLabel("申请协助", "person.wave.2")
            }
        }
        .listRowInsets(EdgeInsets())
        .listRowBackground(Color.clear)
    }

    private func quickAction(
        _ title: String, _ systemImage: String, action: @escaping () -> Void
    ) -> some View {
        Button(action: action) {
            quickActionLabel(title, systemImage)
        }
        .buttonStyle(.plain)
    }

    private func quickActionLabel(_ title: String, _ systemImage: String) -> some View {
        VStack(spacing: 4) {
            Image(systemName: systemImage)
                .foregroundStyle(.primary)
            Text(title)
                .font(.caption)
                .foregroundStyle(.primary)
        }
        .frame(maxWidth: .infinity)
        .padding(.vertical, 10)
        .liquidGlass(cornerRadius: 12)
    }
}

/// 设备行：名称、平台/型号、最近在线。链路类型（直连/中继/离线）
/// 需逐台调 sync.linkKind，骨架在详情页拉，列表先不逐行请求。
struct DeviceRow: View {
    let peer: Peer

    var body: some View {
        NavigationLink {
            DeviceDetailView(peer: peer)
        } label: {
            HStack(spacing: 12) {
                Image(systemName: deviceIcon)
                    .foregroundStyle(.primary)
                VStack(alignment: .leading, spacing: 2) {
                    Text(peer.deviceName)
                    Text(subtitle)
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                }
            }
        }
    }

    private var deviceIcon: String {
        switch peer.platform?.lowercased() {
        case "ios": return "iphone"
        case "macos", "mac": return "laptopcomputer"
        case "android": return "smartphone"
        case "windows", "linux": return "desktopcomputer"
        default: return "display"
        }
    }

    private var subtitle: String {
        var parts: [String] = []
        if let model = peer.deviceModel, !model.isEmpty {
            parts.append(model)
        } else if let platform = peer.platform, !platform.isEmpty {
            parts.append(platform)
        }
        if let lastSeenMs = peer.lastSeenMs, lastSeenMs > 0 {
            let date = Date(timeIntervalSince1970: Double(lastSeenMs) / 1000)
            parts.append("最近在线 \(date.formatted(date: .abbreviated, time: .shortened))")
        }
        return parts.isEmpty ? "已配对" : parts.joined(separator: " · ")
    }
}

/// 设备页：我的设备与好友设备统一列表、分组呈现。
/// 聊天是设备协作的一种动作，入口在设备详情内，不另设重复入口。
struct DevicesView: View {
    @EnvironmentObject private var state: AppState

    var body: some View {
        List {
            if state.peers.isEmpty {
                EmptyStateView(
                    title: "还没有配对设备",
                    message: "在工作台扫码，或让对方出示配对码")
            }
            if !state.myDevices.isEmpty {
                Section("我的设备") {
                    ForEach(state.myDevices) { peer in
                        DeviceRow(peer: peer)
                    }
                }
            }
            if !state.friendDevices.isEmpty {
                Section("好友设备") {
                    ForEach(state.friendDevices) { peer in
                        DeviceRow(peer: peer)
                    }
                }
            }
        }
        .navigationTitle("设备")
    }
}

/// 设备协作面板：发消息/传文件/剪贴板/协助/通话/连接详情都在这里。
struct DeviceDetailView: View {
    let peer: Peer

    var body: some View {
        List {
            Section {
                IconLabel(title: "发消息", systemImage: "bubble.left")
                IconLabel(title: "传文件", systemImage: "doc.badge.plus")
                IconLabel(title: "同步剪贴板", systemImage: "doc.on.clipboard")
                NavigationLink {
                    AssistView(targetPeer: peer)
                } label: {
                    IconLabel(title: "远程协助", systemImage: "person.wave.2")
                }
                IconLabel(title: "语音通话", systemImage: "phone")
            }
            Section("连接") {
                LabeledContent("平台", value: peer.platform ?? "未知")
                if let fingerprint = peer.certFingerprint {
                    LabeledContent("指纹") {
                        Text(String(fingerprint.prefix(16)) + "…")
                            .monospaced()
                            .font(.footnote)
                    }
                }
                // TODO: sync.linkKind 拉直连/中继/离线，安全码走 pairing.pinFor。
                LabeledContent("链路", value: "待联调")
            }
        }
        .navigationTitle(peer.deviceName)
    }
}
