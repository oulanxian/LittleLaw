import LittleLawCore
import SwiftUI

/// 工作台（首页）：个人卡（含扫一扫）、待处理置顶、快捷动作一排、
/// 我的设备全景、最近协作。全部真数据（AppState.refresh），
/// 空库真实空状态。协助入口在这里（与设备页双入口）。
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
            Section("待处理") {
                pendingRows
            }
            Section {
                quickActions
            }
            Section("我的设备") {
                if state.peers.isEmpty {
                    EmptyStateView(
                        title: "还没有已配对设备",
                        message: state.engineReady
                            ? "配对后，你的手机和电脑会显示在这里"
                            : "内核未连接，无法读取设备")
                } else {
                    ForEach(state.peers.prefix(4)) { peer in
                        DeviceRow(peer: peer)
                    }
                }
            }
            Section("最近协作") {
                let recent = state.conversations.filter { $0.atMs > 0 }.prefix(4)
                if recent.isEmpty {
                    EmptyStateView(
                        title: "还没有消息往来",
                        message: "配对设备后，最近的会话会出现在这里")
                } else {
                    ForEach(Array(recent)) { item in
                        ConversationRow(item: item)
                    }
                }
            }
        }
        .navigationTitle("工作台")
        .toolbar {
            ToolbarItem {
                Button("刷新") {
                    Task {
                        await state.refresh()
                        state.showNotice("已从内核重新拉取数据")
                    }
                }
                .disabled(!state.engineReady)
            }
        }
        .refreshable { await state.refresh() }
        .sheet(isPresented: $showingScanPlaceholder) {
            // 扫码配对未接相机/OOB 解码，如实占位，不假装能扫；
            // 局域网发现配对在设备页已可用。
            EmptyStateView(
                title: "扫码配对未实现",
                message: "待接入相机扫码与 OOB 解码；同一网络内可在设备页用局域网发现配对")
                .presentationDetents([.medium])
        }
    }

    /// 待处理：配对请求 / 未读会话 / 未完成传输 / 未配对发现，
    /// 与 Qt 工作台口径一致，全部真数据派生。
    @ViewBuilder
    private var pendingRows: some View {
        let unread = state.conversations.filter { $0.unread > 0 }
        let activeFiles = state.fileMessages.filter { ($0.fileState ?? 0) != 3 }
        if state.pendingPairRequests.isEmpty && unread.isEmpty
            && activeFiles.isEmpty && state.unpairedDiscovered.isEmpty {
            EmptyStateView(title: "没有待处理事项")
        } else {
            ForEach(state.pendingPairRequests) { request in
                NavigationLink {
                    AssistView()
                } label: {
                    pendingRow(
                        title: "配对请求 · \(request.displayName)",
                        detail: "安全码 \(Format.pin(request.pin))，请核对后确认")
                }
            }
            ForEach(unread.prefix(3)) { item in
                NavigationLink {
                    ChatView(item: item)
                } label: {
                    pendingRow(
                        title: "\(item.name) · \(item.unread) 条未读",
                        detail: item.preview)
                }
            }
            ForEach(activeFiles.prefix(3)) { message in
                pendingRow(
                    title: "\(Format.fileStateText(message.fileState)) · \(message.fileName ?? Format.kindTag(message.kind))",
                    detail: "\(Format.size(message.fileSize)) · \(Format.timeMs(message.createdAtMs))")
            }
            if !state.unpairedDiscovered.isEmpty {
                NavigationLink {
                    DevicesView()
                } label: {
                    pendingRow(
                        title: "发现 \(state.unpairedDiscovered.count) 台未配对设备",
                        detail: "局域网内可配对")
                }
            }
        }
    }

    private func pendingRow(title: String, detail: String) -> some View {
        VStack(alignment: .leading, spacing: 2) {
            Text(title).lineLimit(1)
            Text(detail)
                .font(.footnote)
                .foregroundStyle(.secondary)
                .lineLimit(1)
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

    private var transportStatusText: String {
        if !state.engineReady { return "内核未连接" }
        if !state.transportSettings.enabled { return "传输已关闭" }
        let status = state.transportStatus
        guard status.running else { return "传输未运行" }
        let relay = state.transportSettings.normalizedRendezvousUrl.isEmpty
            ? "未配置中转"
            : (status.rendezvousConnected ? "中继已连接" : "中继未连接")
        let online = state.peers.filter { state.isOnline(peerId: $0.deviceId) }.count
        return "\(state.peers.count) 台已配对 · \(online) 台在线 · \(relay)"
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
            NavigationLink {
                FilesView()
            } label: {
                quickActionLabel("发文件", "doc.badge.plus")
            }
            NavigationLink {
                DevicesView()
            } label: {
                quickActionLabel("剪贴板", "doc.on.clipboard")
            }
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

/// 设备行：名称、平台/型号、链路状态（sync.linkKind 真状态）。
struct DeviceRow: View {
    @EnvironmentObject private var state: AppState
    let peer: Peer

    var body: some View {
        NavigationLink {
            DeviceDetailView(peer: peer)
        } label: {
            HStack(spacing: 12) {
                Image(systemName: deviceIcon)
                    .foregroundStyle(.primary)
                VStack(alignment: .leading, spacing: 2) {
                    Text(peer.displayName)
                    Text(subtitle)
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                }
                Spacer()
                Text(state.linkText(peerId: peer.deviceId))
                    .font(.caption)
                    .foregroundStyle(
                        state.isOnline(peerId: peer.deviceId)
                            ? Color.green : Color.secondary)
            }
        }
    }

    private var deviceIcon: String {
        switch peer.platform?.lowercased() {
        case "ios": return "iphone"
        case "macos", "mac": return "laptopcomputer"
        case "android": return "smartphone"
        case "windows", "linux", "linux-qt": return "desktopcomputer"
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
        if !state.isOnline(peerId: peer.deviceId) {
            parts.append("最近在线 \(Format.relativeMs(peer.lastSeenMs))")
        }
        return parts.isEmpty ? "已配对" : parts.joined(separator: " · ")
    }
}

/// 设备页：已配对（我的/好友分组）+ 局域网发现未配对（可发起配对）。
struct DevicesView: View {
    @EnvironmentObject private var state: AppState

    var body: some View {
        List {
            if state.peers.isEmpty && state.unpairedDiscovered.isEmpty {
                EmptyStateView(
                    title: "还没有配对设备",
                    message: state.engineReady
                        ? "在同一网络打开另一台设备的 LittleLaw，局域网发现后可直接配对"
                        : "内核未连接，无法读取设备")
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
            if !state.unpairedDiscovered.isEmpty {
                Section("局域网发现 · 未配对") {
                    ForEach(state.unpairedDiscovered) { device in
                        HStack(spacing: 12) {
                            Image(systemName: "antenna.radiowaves.left.and.right")
                                .foregroundStyle(.primary)
                            VStack(alignment: .leading, spacing: 2) {
                                Text(device.displayName)
                                Text("局域网发现 · \(device.host):\(device.port)")
                                    .font(.footnote)
                                    .foregroundStyle(.secondary)
                            }
                            Spacer()
                            Button("配对") {
                                Task { await state.requestPair(device: device) }
                            }
                            .buttonStyle(.borderedProminent)
                        }
                    }
                }
            }
            Section {
                Button("＋ 配对新设备（重新发现）") {
                    Task { await state.rescanDiscovery() }
                }
                .disabled(!state.engineReady)
            }
        }
        .navigationTitle("设备")
        .refreshable { await state.refresh() }
    }
}

/// 设备协作面板：发消息/传文件/剪贴板/协助/连接详情都在这里，
/// 全部真动作（聊天页附件、sync.sendClipboard、remote.request）。
struct DeviceDetailView: View {
    @EnvironmentObject private var state: AppState
    let peer: Peer
    @State private var showingUnpairConfirm = false

    private var conversation: ConversationItem? {
        state.conversations.first { $0.peerId == peer.deviceId }
    }

    var body: some View {
        List {
            Section {
                if let conversation {
                    NavigationLink {
                        ChatView(item: conversation)
                    } label: {
                        IconLabel(title: "发消息", systemImage: "bubble.left")
                    }
                    NavigationLink {
                        ChatView(item: conversation)
                    } label: {
                        IconLabel(title: "传文件", systemImage: "doc.badge.plus")
                    }
                }
                Button {
                    Task { await state.sendClipboard(peer: peer) }
                } label: {
                    IconLabel(title: "同步剪贴板", systemImage: "doc.on.clipboard")
                }
                NavigationLink {
                    AssistView(targetPeer: peer)
                } label: {
                    IconLabel(title: "远程协助", systemImage: "person.wave.2")
                }
                HStack {
                    IconLabel(title: "语音通话", systemImage: "phone")
                    Spacer()
                    Text("媒体未接")
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                }
            }
            Section("连接") {
                LabeledContent("链路", value: state.linkText(peerId: peer.deviceId))
                LabeledContent("平台", value: peer.platform ?? "未知")
                if let model = peer.deviceModel, !model.isEmpty {
                    LabeledContent("型号", value: model)
                }
                LabeledContent("地址", value: addressText)
                LabeledContent(
                    "最近在线", value: Format.relativeMs(peer.lastSeenMs))
                LabeledContent(
                    "安全码", value: Format.pin(state.safetyCodes[peer.deviceId]))
                LabeledContent("证书指纹") {
                    Text(Format.shortFingerprint(peer.certFingerprint))
                        .monospaced()
                        .font(.footnote)
                }
                LabeledContent(
                    "配对时间",
                    value: Format.timeMs(peer.pairedAtMs).isEmpty
                        ? "—" : Format.timeMs(peer.pairedAtMs))
                LabeledContent("加密", value: "端到端 · 证书锁定")
            }
            Section {
                Button("解除配对", role: .destructive) {
                    showingUnpairConfirm = true
                }
            }
        }
        .navigationTitle(peer.displayName)
        .confirmationDialog(
            "解除与「\(peer.displayName)」的配对？",
            isPresented: $showingUnpairConfirm, titleVisibility: .visible
        ) {
            Button("解除配对", role: .destructive) {
                Task { await state.unpair(peer: peer) }
            }
            Button("取消", role: .cancel) {}
        } message: {
            Text("本机将删除该设备的配对记录并通知对方。")
        }
    }

    private var addressText: String {
        guard let host = peer.lastHost, !host.isEmpty else { return "—" }
        if let port = peer.lastPort, port > 0 {
            return "\(host):\(port)"
        }
        return host
    }
}
