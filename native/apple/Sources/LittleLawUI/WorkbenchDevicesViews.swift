import LittleLawCore
import SwiftUI

/// 工作台（首页）：个人卡（含扫一扫）、待处理置顶、快捷动作一排、
/// 我的设备全景、最近协作。全部真数据（AppState.refresh），
/// 空库真实空状态。协助入口在这里（与设备页双入口）。
struct WorkbenchView: View {
    @EnvironmentObject private var state: AppState
    @State private var showingScan = false
    @State private var showingPairGuide = false
    @State private var showingFilePicker = false
    @State private var showingClipboardPicker = false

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
        .sheet(isPresented: $showingScan) {
            ScanPairView()
                .environmentObject(state)
        }
        .sheet(isPresented: $showingPairGuide) {
            PairGuideView()
                .environmentObject(state)
        }
        .sheet(isPresented: $showingFilePicker) { filePickerSheet }
        .sheet(isPresented: $showingClipboardPicker) { clipboardPickerSheet }
    }

    @ViewBuilder
    private var filePickerSheet: some View {
        // 已配对时发文件先选会话，进聊天页用附件发送。
        NavigationStack {
            List {
                if state.conversations.isEmpty {
                    EmptyStateView(
                        title: "还没有会话",
                        message: "先配对一台设备，再发文件")
                } else {
                    ForEach(state.conversations) { item in
                        ConversationRow(item: item)
                    }
                }
            }
            .navigationTitle("发文件给")
        }
        .environmentObject(state)
        #if os(iOS)
        .presentationDetents([.medium, .large])
        #endif
    }

    @ViewBuilder
    private var clipboardPickerSheet: some View {
        NavigationStack {
            List {
                ForEach(state.peers) { peer in
                    Button {
                        showingClipboardPicker = false
                        Task { await state.sendClipboard(peer: peer) }
                    } label: {
                        HStack {
                            Text(peer.displayName)
                                .foregroundStyle(.primary)
                            Spacer()
                            Text(state.linkText(peerId: peer.deviceId))
                                .font(.caption)
                                .foregroundStyle(.secondary)
                        }
                    }
                }
            }
            .navigationTitle("同步剪贴板到")
        }
        #if os(iOS)
        .presentationDetents([.medium, .large])
        #endif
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
                NavigationLink {
                    FileDetailView(
                        message: message,
                        peerLabel: state.peerName(message.senderId))
                } label: {
                    pendingRow(
                        title: "\(Format.fileStateText(message.fileState)) · \(message.fileName ?? Format.kindTag(message.kind))",
                        detail: "\(Format.size(message.fileSize)) · \(Format.timeMs(message.createdAtMs))")
                }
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
            // 扫码入口只保留快捷动作一排里的「扫码配对」
            // 一个（此前个人卡图标与快捷行重复）。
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
            ? "未配置中转（仅局域网）"
            : (status.rendezvousConnected ? "中继已连接" : "中继连接中")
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
    /// 未配对时发文件/剪贴板/协助不跳空页无反应，给配对
    /// 引导弹层；已配对时发文件选会话、剪贴板选设备同步。
    private var quickActions: some View {
        HStack(spacing: 8) {
            quickAction("扫码配对", "qrcode.viewfinder") {
                showingScan = true
            }
            quickAction("发文件", "doc.badge.plus") {
                if state.peers.isEmpty {
                    showingPairGuide = true
                } else {
                    showingFilePicker = true
                }
            }
            quickAction("剪贴板", "doc.on.clipboard") {
                if state.peers.isEmpty {
                    showingPairGuide = true
                } else {
                    showingClipboardPicker = true
                }
            }
            if state.peers.isEmpty {
                quickAction("远程协助", "person.wave.2") {
                    showingPairGuide = true
                }
            } else {
                NavigationLink {
                    AssistView()
                } label: {
                    quickActionLabel("远程协助", "person.wave.2")
                }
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
                RouteBadge(
                    route: state.routeInfo(peerId: peer.deviceId).route,
                    label: state.routeInfo(peerId: peer.deviceId).label)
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

/// 设备页：已配对（我的/好友分组）+ 局域网发现未配对 +
/// 配对新设备三入口（扫码/重新发现/手动 IP）整合一处。
/// 发现不到时给排查清单，不只留一句空状态。
struct DevicesView: View {
    @EnvironmentObject private var state: AppState
    @State private var showingScan = false
    @State private var showingMyCode = false
    @State private var showingManual = false

    var body: some View {
        List {
            Section("本机地址") {
                if state.localAddresses.isEmpty {
                    Text("未检测到局域网 IP（未连 Wi-Fi/局域网时手动配对不可用）")
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                } else {
                    ForEach(state.localAddresses, id: \.self) { address in
                        HStack(spacing: 12) {
                            Image(systemName: "network")
                                .foregroundStyle(.primary)
                            Text(address)
                                .font(.body.monospaced())
                            Spacer()
                            Text("手动配对填此地址")
                                .font(.footnote)
                                .foregroundStyle(.secondary)
                        }
                    }
                }
            }
            if state.peers.isEmpty && state.unpairedDiscovered.isEmpty {
                Section {
                    EmptyStateView(
                        title: "还没有配对设备",
                        message: state.engineReady
                            ? "用下面任一方式配对第一台设备"
                            : "内核未连接，无法读取设备")
                    discoveryChecklist
                }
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
                            if state.pairingInFlight.contains(device.deviceId) {
                                Button("取消") {
                                    Task {
                                        await state.cancelPairRequest(
                                            device: device)
                                    }
                                }
                                .buttonStyle(.bordered)
                            } else {
                                Button("配对") {
                                    Task {
                                        await state.requestPair(device: device)
                                    }
                                }
                                .buttonStyle(.borderedProminent)
                            }
                        }
                    }
                }
            }
            Section("配对新设备") {
                Button {
                    showingScan = true
                } label: {
                    IconLabel(title: "扫码配对", systemImage: "qrcode.viewfinder")
                }
                Button {
                    showingMyCode = true
                } label: {
                    IconLabel(title: "我的二维码", systemImage: "qrcode")
                }
                Button {
                    Task { await state.rescanDiscovery() }
                } label: {
                    IconLabel(
                        title: "重新发现局域网设备",
                        systemImage: "antenna.radiowaves.left.and.right")
                }
                .disabled(!state.engineReady)
                Button {
                    showingManual = true
                } label: {
                    IconLabel(title: "手动输入 IP 配对", systemImage: "network")
                }
                .disabled(!state.engineReady)
                if !state.unpairedDiscovered.isEmpty || !state.peers.isEmpty {
                    discoveryChecklist
                }
            }
        }
        .navigationTitle("设备")
        .refreshable { await state.refresh() }
        .sheet(isPresented: $showingScan) {
            ScanPairView()
                .environmentObject(state)
        }
        .sheet(isPresented: $showingMyCode) {
            ScanPairView(initialSegment: .myCode)
                .environmentObject(state)
        }
        .sheet(isPresented: $showingManual) {
            ManualPairView()
                .environmentObject(state)
        }
    }

    /// 发现不到设备的排查清单（真机反馈：只给空状态
    /// 用户无从下手）。中转已配时扫码不受局域网限制。
    private var discoveryChecklist: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text("发现不到设备时检查：")
                .font(.subheadline.weight(.semibold))
            Text("1. 两台设备连同一 WiFi（访客网络/隔离模式会挡住互访）")
            Text("2. 对方 LittleLaw 已打开并停留在前台")
            #if os(iOS)
            Text("3. 系统设置里 LittleLaw 的「本地网络」权限已开启")
            #endif
            Text(state.transportSettings.normalizedRendezvousUrl.isEmpty
                ? "4. 当前未配置中转，扫码配对需同一网络；设置页可恢复默认中转"
                : "4. 中转已配置：扫码配对不受同一网络限制，可直接扫对方二维码")
            Text("5. 仍不行可用「手动输入 IP 配对」直连对方地址")
        }
        .font(.footnote)
        .foregroundStyle(.secondary)
        .padding(.vertical, 4)
    }
}

/// 未配对引导弹层：发文件/剪贴板/协助在无设备时点开，
/// 明确先配对并给扫码/手动 IP 入口，不跳空页。
struct PairGuideView: View {
    @EnvironmentObject private var state: AppState
    @Environment(\.dismiss) private var dismiss
    @State private var showingScan = false
    @State private var showingManual = false

    var body: some View {
        NavigationStack {
            List {
                Section {
                    EmptyStateView(
                        title: "先配对一台设备",
                        message: "发文件、剪贴板同步和协助都需要已配对设备。扫码最快，不在同一网络也能经中转配对")
                }
                Section {
                    Button {
                        showingScan = true
                    } label: {
                        IconLabel(title: "扫码配对", systemImage: "qrcode.viewfinder")
                    }
                    Button {
                        showingManual = true
                    } label: {
                        IconLabel(title: "手动输入 IP 配对", systemImage: "network")
                    }
                    Button {
                        dismiss()
                        Task { await state.rescanDiscovery() }
                    } label: {
                        IconLabel(
                            title: "重新发现局域网设备",
                            systemImage: "antenna.radiowaves.left.and.right")
                    }
                }
            }
            .navigationTitle("配对设备")
            #if os(iOS)
            .navigationBarTitleDisplayMode(.inline)
            #endif
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("关闭") { dismiss() }
                }
            }
        }
        #if os(iOS)
        .presentationDetents([.medium, .large])
        #else
        .frame(minWidth: 400, minHeight: 420)
        #endif
        .sheet(isPresented: $showingScan) {
            ScanPairView()
                .environmentObject(state)
        }
        .sheet(isPresented: $showingManual) {
            ManualPairView()
                .environmentObject(state)
        }
    }
}

/// 手动 IP 配对：输入对方局域网 IP（端口默认 47520），
/// 直连发起配对。发现被网络/权限挡住时的兜底。
struct ManualPairView: View {
    @EnvironmentObject private var state: AppState
    @Environment(\.dismiss) private var dismiss
    @State private var host = ""
    @State private var portText = "47520"

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    TextField("对方 IP，如 192.168.1.20", text: $host)
                        .autocorrectionDisabled()
                        #if os(iOS)
                        .textInputAutocapitalization(.never)
                        .keyboardType(.numbersAndPunctuation)
                        #endif
                    TextField("端口", text: $portText)
                        #if os(iOS)
                        .keyboardType(.numberPad)
                        #endif
                } footer: {
                    Text("在对方设备页/设置里可看到其局域网地址；端口一般不用改。发起后对方会弹窗核对安全码。")
                }
                Section {
                    Button("发起配对") {
                        let port = Int(portText) ?? 47520
                        dismiss()
                        Task {
                            await state.requestPairAt(host: host, port: port)
                        }
                    }
                    .disabled(host.trimmingCharacters(
                        in: .whitespacesAndNewlines).isEmpty)
                }
                Section {
                    Text("本机地址：\(localAddressText)")
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                }
            }
            .navigationTitle("手动输入 IP")
            #if os(iOS)
            .navigationBarTitleDisplayMode(.inline)
            #endif
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("关闭") { dismiss() }
                }
            }
        }
        #if os(iOS)
        .presentationDetents([.medium, .large])
        #else
        .frame(minWidth: 400, minHeight: 420)
        #endif
    }

    private var localAddressText: String {
        let addresses = AppState.localIPv4Addresses()
        return addresses.isEmpty
            ? "未取到（检查 WiFi 与本地网络权限）"
            : addresses.joined(separator: "、")
    }
}

/// 设备协作面板：发消息/传文件/剪贴板/远控双模式/连接详情
/// 都在这里，全部真动作（聊天页附件、sync.sendClipboard、
/// 邀请控制=本机被控授权准备+邀请消息、请求控制=remote.request）。
struct DeviceDetailView: View {
    @EnvironmentObject private var state: AppState
    let peer: Peer
    @State private var showingUnpairConfirm = false

    private var conversation: ConversationItem? {
        state.conversations.first { $0.peerId == peer.deviceId }
    }

    /// 实时 peer（route/在线随刷新变，入参只是导航快照）。
    private var livePeer: Peer {
        state.peers.first { $0.deviceId == peer.deviceId } ?? peer
    }

    var body: some View {
        List {
            Section {
                if let conversation {
                    // 发消息与传文件同进会话（附件在输入栏），
                    // 只留一个入口，不放两个同目的地按钮。
                    NavigationLink {
                        ChatView(item: conversation)
                    } label: {
                        IconLabel(
                            title: "发消息 / 传文件",
                            systemImage: "bubble.left")
                    }
                }
                Button {
                    Task { await state.sendClipboard(peer: peer) }
                } label: {
                    IconLabel(title: "同步剪贴板", systemImage: "doc.on.clipboard")
                }
                Button {
                    Task { await state.startCall(peer: peer, video: false) }
                } label: {
                    IconLabel(title: "语音通话", systemImage: "phone")
                }
                Button {
                    Task { await state.startCall(peer: peer, video: true) }
                } label: {
                    IconLabel(title: "视频通话", systemImage: "video")
                }
                Text("通话需对方在线；接通后麦克风/摄像头媒体实时传输，状态以通话界面为准")
                    .font(.footnote)
                    .foregroundStyle(.secondary)
            }
            // 远控双模式入口，与协助页同一套文案口径：
            // 邀请控制=本机被控（分享我的屏幕给对方操作，
            // 对方发起后本机授权）；请求控制=本机主控
            // （向对方发申请，操作对方屏幕）。
            Section("远程协助") {
                if let waiting = state.remoteInvitePeer {
                    VStack(alignment: .leading, spacing: 6) {
                        Label(
                            "已邀请 \(waiting.displayName) 控制本机",
                            systemImage: "hourglass")
                            .font(.headline)
                        Text("等待对方点「请求控制」发起；对方发起后本机弹授权窗，你点「允许」才开始共享你的屏幕")
                            .font(.footnote)
                            .foregroundStyle(.secondary)
                        Button("取消等待邀请", role: .destructive) {
                            state.cancelRemoteInvite()
                        }
                        .buttonStyle(.bordered)
                    }
                    .padding(.vertical, 4)
                }
                Button {
                    Task { await state.remoteInvite(peer: peer) }
                } label: {
                    VStack(alignment: .leading, spacing: 2) {
                        IconLabel(title: "邀请控制（请对方控制我）", systemImage: "display")
                        Text(inviteSubtitle)
                            .font(.footnote)
                            .foregroundStyle(.secondary)
                    }
                }
                .disabled(remoteBusy)
                Button {
                    Task { await state.remoteRequest(peer: peer) }
                } label: {
                    VStack(alignment: .leading, spacing: 2) {
                        IconLabel(
                            title: "请求控制（我控制对方）",
                            systemImage: "cursorarrow.click")
                        Text("请求操作对方屏幕：向对方发申请，对方授权后我来操作")
                            .font(.footnote)
                            .foregroundStyle(.secondary)
                    }
                }
                .disabled(remoteBusy)
                if state.remoteState.state != "idle" {
                    Text("已有协助会话进行中，断开后才能再邀请或请求（会话在协助页/远控界面管理）")
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                }
                NavigationLink {
                    AssistView(targetPeer: peer)
                } label: {
                    IconLabel(
                        title: "协助设置与记录",
                        systemImage: "person.wave.2")
                }
                Text("被协助权限（操作/剪贴板/文件）、无人值守密码与公网远控在协助页设置")
                    .font(.footnote)
                    .foregroundStyle(.secondary)
            }
            Section("连接操作") {
                Button {
                    Task { await state.ensureSession(peer: peer) }
                } label: {
                    IconLabel(title: "立即连接（补投排队消息）",
                              systemImage: "antenna.radiowaves.left.and.right")
                }
                Button {
                    Task { await state.forceDisconnect(peer: peer) }
                } label: {
                    IconLabel(title: "断开直连（不解绑）",
                              systemImage: "xmark.circle")
                }
            }
            Section("连接") {
                LabeledContent("当前连接模式") {
                    RouteBadge(
                        route: state.routeInfo(
                            peerId: peer.deviceId).route,
                        label: state.routeInfo(
                            peerId: peer.deviceId).label)
                }
                Text(routeExplanation)
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                LabeledContent("平台", value: livePeer.platform ?? "未知")
                if let model = peer.deviceModel, !model.isEmpty {
                    LabeledContent("型号", value: model)
                }
                LabeledContent("地址", value: addressText)
                LabeledContent(
                    "最近在线", value: Format.relativeMs(livePeer.lastSeenMs))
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

    private var remoteBusy: Bool {
        !state.engineReady
            || state.remoteState.state != "idle"
            || state.remoteInvitePeer != nil
    }

    /// 与协助页邀请按钮同一口径：方向文案固定，能力/
    /// 权限上限如实补一句。
    private var inviteSubtitle: String {
        let base = "分享我的屏幕，邀请对方操作：对方发起后由我授权"
        #if os(iOS)
        return base + "（iOS 只能共享看屏指导，对方不能注入操作）"
        #else
        return state.permInput
            ? base
            : base + "（当前「允许对方操作」未开，对方只能查看，可在协助页打开）"
        #endif
    }

    private var routeExplanation: String {
        switch state.routeInfo(peerId: peer.deviceId).route {
        case "lan":
            return "与对方在同一局域网，消息/文件/通话直连，不经服务器"
        case "p2p":
            return "已打通点对点直连，不经中继服务器"
        case "relay", "mailbox":
            return "经中继服务器转发（端到端加密，中继看不到内容）；通话/远控可用，延迟取决于中继"
        default:
            return "对方当前离线：消息与文件会排队，对方上线后自动补投；通话与远控需要对方在线"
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
