import LittleLawCore
import SwiftUI
import UniformTypeIdentifiers
import UserNotifications
#if os(iOS)
import UIKit
#elseif os(macOS)
import AppKit
#endif

#if os(macOS)
/// 仅在用户主动点击时打开系统权限设置，返回应用时重新检测。
struct MacPermissionPanel: View {
    @EnvironmentObject private var state: AppState
    @Environment(\.scenePhase) private var scenePhase

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            permission("屏幕录制", note: "共享主显示器", input: false, ready: state.screenAllowed)
            if !state.screenAllowed && state.screenPermissionSettingsOpened {
                // 录屏授权对已运行进程不热更新：设置里
                // 已开启、这里仍显示未开启时，重启应用
                // 后才生效（辅助功能开启后会实时更新）。
                VStack(alignment: .leading, spacing: 8) {
                    Text("已在系统设置开启仍显示未开启：macOS 要求重启应用后录屏授权才生效。")
                        .font(.caption).foregroundStyle(.secondary)
                    Button("立即重启 LittleLaw") { state.relaunchMacApp() }
                        .buttonStyle(.borderedProminent)
                }
            }
            permission("辅助功能", note: "仅在允许对方操作时需要", input: true, ready: state.inputAllowed)
        }
        .onAppear { state.checkMacPermissions() }
        .onChange(of: scenePhase) { _, phase in
            if phase == .active { state.checkMacPermissions() }
        }
        .onReceive(NotificationCenter.default.publisher(
            for: NSApplication.didBecomeActiveNotification)) { _ in
            state.checkMacPermissions()
        }
        // 面板可见期间每秒轮询：用户在系统设置里开关
        // 权限后不必切回应用才更新，邀请弹窗打开期间
        // 同意按钮也能随授权状态实时解禁。
        .task {
            while !Task.isCancelled {
                state.checkMacPermissions()
                try? await Task.sleep(nanoseconds: 1_000_000_000)
            }
        }
    }

    private func permission(_ name: String, note: String, input: Bool, ready: Bool) -> some View {
        HStack {
            Image(systemName: ready ? "checkmark.circle.fill" : "lock.circle")
                .foregroundStyle(ready ? Color.green : Color.secondary)
            VStack(alignment: .leading) {
                Text(name).font(.headline)
                Text(note).font(.caption).foregroundStyle(.secondary)
            }
            Spacer()
            if ready {
                Text("已开启").foregroundStyle(.secondary)
            } else {
                Button("重新检测") { state.checkMacPermissions() }
                    .buttonStyle(.bordered)
                Button("去开启") { state.openMacPermission(input: input) }
                    .buttonStyle(.bordered)
            }
        }
    }
}
#endif

/// 协助页：待确认配对请求、远控双模式入口（邀请控制/
/// 请求控制）、远控会话、状态日志。
/// 信令走 remote.* facade 真路由（中转加密通道；未连中转排队
/// 如实标注）；画面只走 WebRTC H264，不放假画面、不回退 JPEG。
/// iOS 入口在工作台快捷动作与设备详情（底部 tab 不放协助）；
/// macOS 左栏直接有协助项。
/// 能力上限如实标注：iOS 被控只能看屏指导，系统禁止注入触控。
struct AssistView: View {
    @EnvironmentObject private var state: AppState
    @State private var unattendedPassword = ""
    @State private var requestInput = true
    @State private var requestClipboard = false
    @State private var requestFiles = false
    @State private var publicTargetId = ""
    @State private var publicTargetCode = ""
    /// 从设备详情进入时带目标设备；从工作台进入时为空、需先选设备。
    var targetPeer: Peer? = nil

    var body: some View {
        List {
            if state.remoteSessionLive || state.remoteState.state != "idle" {
                Section("当前协助") {
                    Text(state.remoteState.state == "idle" ? "临时连接中" : sessionStateText)
                    if state.remoteState.queuedSignals > 0 { Text("正在等待网络恢复").foregroundStyle(.secondary) }
                }
            } else {
                dualModeSection
            }
            Section {
                DisclosureGroup("共享权限") {
                #if os(iOS)
                Text("iOS 仅共享应用内画面，切到后台或锁屏后暂停。你可以申请操作其他设备。")
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                #else
                MacPermissionPanel()
                Toggle("允许对方操作（鼠标与键盘）", isOn: $state.permInput)
                    .disabled(!state.inputAllowed)
                #endif
                Toggle("同步剪贴板", isOn: $state.permClipboard)
                Toggle("传输文件", isOn: $state.permFile)
                Text("这些是共享时的默认选项，每次收到邀请时可以单独调整。")
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                    .onChange(of: state.permInput) { _, _ in
                        Task { await state.configureRemote() }
                    }
                    .onChange(of: state.permClipboard) { _, _ in
                        Task { await state.configureRemote() }
                    }
                    .onChange(of: state.permFile) { _, _ in
                        Task { await state.configureRemote() }
                    }
                }
            }
            #if os(macOS)
            TrustedDesktopSection(peer: state.peers.first { $0.deviceId == selectedID })
                .id(selectedID)
            #endif
            if !state.remoteSessionLive { publicSection }
            if !state.remoteLog.isEmpty || !state.publicAudit.isEmpty {
                Section {
                    DisclosureGroup("协助记录") {
                        ForEach(state.remoteLog.indices.reversed(), id: \.self) { index in
                            Text(state.remoteLog[index]).font(.footnote)
                        }
                        if !state.publicAudit.isEmpty {
                            Text("临时连接").font(.headline)
                            ForEach(state.publicAudit.indices, id: \.self) { index in
                                Text(state.publicAudit[index]).font(.footnote)
                            }
                        }
                    }
                }
            }
        }
        .navigationTitle("远程协助")
        .onAppear { selectInitialDevice() }
        .onChange(of: state.peers.map(\.deviceId)) { _, _ in selectInitialDevice() }
        .onChange(of: selectedID) { _, _ in
            unattendedPassword = ""
            requestInput = true
            requestClipboard = false
            requestFiles = false
        }
        .onChange(of: state.publicRemote.hostState) { _, value in
            if value != "idle" { showTemporary = true }
        }
        .refreshable {
            await state.refresh()
            await state.loadPublicAudit()
        }
        .task { await state.loadPublicAudit() }
    }

    @State private var selectedID: String?
    @State private var showTemporary = false

    private func selectInitialDevice() {
        if selectedID == nil {
            selectedID = targetPeer?.deviceId
                ?? state.peers.first(where: { state.isOnline(peerId: $0.deviceId) })?.deviceId
                ?? state.peers.first?.deviceId
        }
        if state.publicRemote.codeIssued || state.publicRemote.hostState != "idle" {
            showTemporary = true
        }
    }

    private var dualModeSection: some View {
        Section("协助设备") {
            if let waiting = state.remoteInvitePeer {
                Label("等待 \(waiting.displayName) 响应", systemImage: "hourglass")
                Text("对方发起申请后，由你确认本次共享权限。").font(.footnote)
                Button("取消等待", role: .destructive) { state.cancelRemoteInvite() }
            } else if state.peers.isEmpty {
                NavigationLink("去设备页配对") { DevicesView() }
            } else {
                Picker("设备", selection: $selectedID) {
                    if !state.peers.contains(where: { $0.deviceId == selectedID }) {
                        Text("请选择设备").tag(nil as String?)
                    }
                    ForEach(state.peers) { peer in
                        Text("\(peer.displayName) · \(peer.deviceId.suffix(5))")
                            .tag(Optional(peer.deviceId))
                    }
                }
                .pickerStyle(.menu)
                if let peer = state.peers.first(where: { $0.deviceId == selectedID }) {
                    LabeledContent("连接", value: state.linkText(peerId: peer.deviceId))
                    modeButtons(peer: peer)

                }
            }
        }
    }

    /// 受控方的共享默认值不影响本次申请。
    @ViewBuilder
    private func modeButtons(peer: Peer) -> some View {
        let busy = !state.engineReady
            || state.remoteState.state != "idle"
            || state.remoteInvitePeer != nil
        VStack(spacing: 12) {
            if !peer.viewOnlyHost {
                Toggle("操作设备", isOn: $requestInput)
                Toggle("共享剪贴板", isOn: $requestClipboard)
                Toggle("传输文件", isOn: $requestFiles)
                if peer.platform?.lowercased() != "android" {
                    SecureField("预授权密钥（留空由对方确认）", text: $unattendedPassword)
                        .textFieldStyle(.roundedBorder)
                }
            }
            Button {
                let key = unattendedPassword
                unattendedPassword = ""
                Task {
                    await state.remoteRequest(peer: peer, unattendedPassword: key,
                        viewOnly: !requestInput, clipboard: requestClipboard, file: requestFiles)
                }
            } label: {
                modeLabel(title: unattendedPassword.isEmpty ? "申请连接" : "密钥连接",
                    subtitle: peer.viewOnlyHost ? "仅共享应用内画面" : "查看屏幕及以上所选权限",
                    systemImage: peer.viewOnlyHost || !requestInput ? "eye" : "cursorarrow.click")
            }
            .buttonStyle(.borderedProminent)
            Button("邀请对方帮我") {
                Task { await state.remoteInvite(peer: peer) }
            }.buttonStyle(.bordered)
        }
        .disabled(busy)
    }

    private func modeLabel(
        title: String, subtitle: String, systemImage: String
    ) -> some View {
        HStack(spacing: 10) {
            Image(systemName: systemImage)
                .font(.title3)
            VStack(alignment: .leading, spacing: 2) {
                Text(title)
                    .font(.headline)
                Text(subtitle)
                    .font(.footnote)
                    .multilineTextAlignment(.leading)
            }
            Spacer()
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.vertical, 4)
    }

    /// 公网远控（remote.public* 真 facade）：本机 ID/验证码
    /// 被控开关 + 拨号未配对设备。默认关、验证码一次性、
    /// 点按确认双因子（关掉须明示风险）。
    @ViewBuilder
    private var publicSection: some View {
        Section {
            DisclosureGroup("临时连接", isExpanded: $showTemporary) {
                Text("验证码仅用于建立临时连接。实时画面需要先配对设备。")
                    .font(.footnote).foregroundStyle(.secondary)
                LabeledContent(
                    "本机设备 ID",
                    value: state.publicRemote.publicId.isEmpty
                        ? "—" : state.publicRemote.publicId)
                if state.publicRemote.hostState == "idle"
                    && !state.publicRemote.codeIssued {
                    Button("生成一次性验证码") {
                        Task { await state.publicEnable() }
                    }
                    .disabled(!state.engineReady)
                    Text("默认关闭。开启后对方凭 9 位 ID + 一次性验证码拨入，你点按确认后才建立会话；关闭即撤销验证码。")
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                } else {
                    if let code = state.publicCode {
                        LabeledContent("验证码") {
                            Text(code)
                                .font(.title3.monospacedDigit().weight(.semibold))
                        }
                    }
                    LabeledContent(
                        "状态",
                        value: publicHostStateText)
                    if let expires = state.publicRemote.codeExpiresMs {
                        LabeledContent(
                            "验证码过期", value: Format.timeMs(expires))
                    }
                    Toggle(
                        "拨入时需我点按确认",
                        isOn: Binding(
                            get: { state.publicRemote.requireClickConfirm },
                            set: { newValue in
                                Task {
                                    await state.publicSetClickConfirm(newValue)
                                }
                            }))
                    if !state.publicRemote.requireClickConfirm {
                        Text("已关闭点按确认：任何人凭验证码即可连入，请保管好验证码、用完立即关闭")
                            .font(.footnote)
                            .foregroundStyle(.red)
                    }
                    HStack(spacing: 12) {
                        Button("刷新验证码") {
                            Task { await state.publicIssueCode() }
                        }
                        .buttonStyle(.bordered)
                        Button("关闭临时连接", role: .destructive) {
                            Task { await state.publicDisable() }
                        }
                        .buttonStyle(.bordered)
                    }

                }
                Divider()
                TextField("对方设备 ID（9 位）", text: $publicTargetId)
                    .autocorrectionDisabled()
                    #if os(iOS)
                    .keyboardType(.numbersAndPunctuation)
                    #endif
                SecureField("对方验证码", text: $publicTargetCode)
                    #if os(iOS)
                    .keyboardType(.numberPad)
                    #endif
                if state.publicRemote.controllerState == "idle"
                    || state.publicRemote.controllerState == "done" {
                    Button("申请临时连接") {
                        Task {
                            await state.publicRequest(
                                deviceId: publicTargetId,
                                code: publicTargetCode)
                        }
                    }
                    .disabled(!state.engineReady
                        || publicTargetId.isEmpty || publicTargetCode.isEmpty)
                } else {
                    LabeledContent(
                        "拨号状态",
                        value: state.publicRemote.controllerState == "active"
                            ? "协助中" : "等待对方确认")
                    Button("断开公网远控", role: .destructive) {
                        Task { await state.publicEnd() }
                    }
                }
            }
        }
    }

    private var publicHostStateText: String {
        switch state.publicRemote.hostState {
        case "waiting":
            return state.publicRemote.aliasConnected
                ? "等待拨入（中继已连接）" : "等待拨入（中继连接中）"
        case "incoming": return "有拨入请求，待你确认"
        case "active": return "已连接，未共享画面"
        default: return "未开启"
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
    @Environment(\.scenePhase) private var scenePhase
    @State private var notificationPermission: UNAuthorizationStatus?
    @State private var requestingNotifications = false
    private var notificationStatus: String {
        guard let status = notificationPermission else { return "检查中…" }
        switch status {
        case .notDetermined: return "未开启"
        case .denied: return "已关闭"
        default: return "已开启"
        }
    }
    @State private var backupUrl: URL?
    @State private var backingUp = false
    @State private var showingRestorePicker = false
    @State private var migratingVault = false
    @State private var restoreCandidate: URL?

    public init() {}

    public var body: some View {
        List {
            identitySection
            fileStorageSection
            saveSection
            networkSection
            skinSection
            generalSection
            aboutSection
        }
        .navigationTitle("设置")
        .onAppear {
            if draft == nil {
                draft = state.transportSettings
            }
        }
        .task(id: scenePhase) { if scenePhase == .active { await refreshNotificationStatus() } }
        .fileImporter(
            isPresented: $showingRestorePicker,
            allowedContentTypes: [.folder]
        ) { result in
            switch result {
            case .success(let url):
                restoreCandidate = url
            case .failure(let error):
                state.showNotice(
                    "选择备份文件夹失败：\(error.localizedDescription)")
            }
        }
        .confirmationDialog(
            "从备份恢复？当前身份与记录将被备份替换（旧数据自动留底）",
            isPresented: Binding(
                get: { restoreCandidate != nil },
                set: { if !$0 { restoreCandidate = nil } }),
            titleVisibility: .visible
        ) {
            Button("恢复", role: .destructive) {
                if let candidate = restoreCandidate {
                    restoreCandidate = nil
                    Task { _ = await state.restoreBackup(from: candidate) }
                }
            }
            Button("取消", role: .cancel) { restoreCandidate = nil }
        }
    }

    @ViewBuilder
    private var identitySection: some View {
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
            LabeledContent("已配对设备", value: "\(state.peers.count) 台")
            Text("身份私钥只存在本机，换机靠加密备份迁移；安全码与配对对象有关，在设备详情内核对")
                .font(.footnote)
                .foregroundStyle(.secondary)
        }
    }

    /// 接收文件存放：默认明文原格式原名（访达/iOS 直接
    /// 打开/分享）；保险库只有显式开启才加密新接收文件。
    @ViewBuilder
    private var fileStorageSection: some View {
        Section("接收文件") {
            LabeledContent(
                "当前存放",
                value: state.transportSettings.encryptReceivedFiles
                    ? "保险库加密（.llenc）" : "明文原格式原名")
            if draft != nil {
                Toggle("文件保险库（加密接收文件）", isOn: encryptBinding)
                Text("默认关闭：接收文件按原格式原名明文保存，在访达/iOS 里可直接打开/分享。只有显式开启后，新接收文件才加密存为 .llenc，访达/其他 App 打不开，需在文件详情里点「解密导出」得到明文。关闭保险库不会自动解密已有的 .llenc，旧文件逐个解密导出即可。保存后重启引擎生效。")
                    .font(.footnote)
                    .foregroundStyle(.secondary)
            }
            Button(migratingVault
                ? "正在解密迁移…" : "已有加密文件一键解密为明文") {
                migratingVault = true
                Task {
                    await state.migrateVaultFiles()
                    migratingVault = false
                }
            }
            .disabled(migratingVault || !state.engineReady)
            Text("把以前保险库加密的 .llenc 全部解密为明文原格式原名并更新文件记录（密文原件保留不删）；之后在访达/iOS 里可直接打开/分享。")
                .font(.footnote)
                .foregroundStyle(.secondary)
        }
    }

    /// 接收文件与网络共用一份 draft，保存按钮只放一处，
    /// 不在两个区各放一个同功能按钮。
    @ViewBuilder
    private var saveSection: some View {
        if draft != nil, draft != state.transportSettings {
            Section {
                Button(applying ? "应用中…" : "保存并重启引擎") {
                    applyDraft()
                }
                .disabled(applying)
                Text("接收文件存放与网络中转的改动统一在此保存，保存后重启引擎生效")
                    .font(.footnote)
                    .foregroundStyle(.secondary)
            }
        }
        if let applyNotice {
            Section {
                Text(applyNotice)
                    .font(.footnote)
                    .foregroundStyle(.secondary)
            }
        }
    }

    @ViewBuilder
    private var networkSection: some View {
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
                Text("默认已预填官方中转，扫码配对与跨网送达靠它兜底。留空则只走局域网直连（清空会被记住，不会自动填回）。保存后重启引擎生效。")
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                if draft?.normalizedRendezvousUrl
                    != TransportSettings.defaultRendezvousUrl {
                    Button("恢复默认中转") {
                        var current = draft ?? state.transportSettings
                        current.rendezvousUrl =
                            TransportSettings.defaultRendezvousUrl
                        draft = current
                    }
                }
            }
            #if os(iOS)
            Text("局域网发现需要系统「本地网络」权限，扫码需要「相机」权限：首次使用时系统会弹窗询问；若已拒绝，请到系统设置里为 LittleLaw 打开，否则发现不到同网络设备/无法扫码（中转与粘贴引导码不受影响）。")
                .font(.footnote)
                .foregroundStyle(.secondary)
            if let settingsUrl = URL(string: UIApplication.openSettingsURLString) {
                Link("打开系统设置", destination: settingsUrl)
            }
            #endif
        }
    }

    @ViewBuilder
    private var skinSection: some View {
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
    }

    @ViewBuilder
    private var generalSection: some View {
        Section("通用") {
            VStack(alignment: .leading, spacing: 4) {
                HStack {
                    Text("通知")
                    Spacer()
                    Text(notificationStatus)
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                }
                Text("在 App 运行期间提醒新消息和配对请求，退出后无法实时通知。")
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                if notificationPermission == .notDetermined {
                    Button("开启本地通知") {
                        requestingNotifications = true
                        Task {
                            defer { requestingNotifications = false }
                            do {
                                _ = try await UNUserNotificationCenter.current()
                                    .requestAuthorization(options: [.alert, .sound, .badge])
                            } catch {
                                state.showNotice("无法开启通知，请检查系统设置")
                            }
                            await refreshNotificationStatus()
                        }
                    }
                    .disabled(requestingNotifications)
                } else if notificationPermission == .denied {
                    #if os(iOS)
                    if let url = URL(string: UIApplication.openNotificationSettingsURLString) {
                        Link("前往通知设置", destination: url)
                    }
                    #else
                    Text("可在系统设置的「通知」中允许 LittleLaw 发送提醒。")
                        .font(.footnote)
                    #endif
                }
            }
            VStack(alignment: .leading, spacing: 8) {
                Text("备份与迁移")
                Text("备份包含身份私钥与全部记录，请勿发给他人。导出时引擎短暂重启以保证数据库落盘一致；恢复会替换当前数据（旧数据自动留底），恢复后身份与记录延续到备份时点。")
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                Button(backingUp ? "正在生成备份…" : "生成备份") {
                    backingUp = true
                    Task {
                        backupUrl = await state.exportBackup()
                        backingUp = false
                    }
                }
                .disabled(backingUp || !state.engineReady)
                if let backupUrl {
                    ShareLink(item: backupUrl) {
                        Text("分享 / 保存备份文件夹")
                    }
                    Text(backupUrl.lastPathComponent)
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                }
                Button("从备份恢复…") {
                    showingRestorePicker = true
                }
                .disabled(!state.engineReady)
            }
            VStack(alignment: .leading, spacing: 4) {
                Text("本地 API")
                Text("未开放：当前版本不提供本机 HTTP/机器人接口，避免未授权程序借本机身份发消息。")
                    .font(.footnote)
                    .foregroundStyle(.secondary)
            }
        }
    }

    @ViewBuilder
    private var aboutSection: some View {
        Section("关于") {
            LabeledContent(
                "内核 ABI",
                value: "\(LittleLawEngine.abiVersion)（期望 \(LittleLawEngine.expectedABIVersion)）")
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

    private var encryptBinding: Binding<Bool> {
        Binding(
            get: { draft?.encryptReceivedFiles
                ?? state.transportSettings.encryptReceivedFiles },
            set: { newValue in
                var current = draft ?? state.transportSettings
                current.encryptReceivedFiles = newValue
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

    private func refreshNotificationStatus() async {
        notificationPermission = await UNUserNotificationCenter.current()
            .notificationSettings().authorizationStatus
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

#if os(macOS)
private struct TrustedDesktopSection: View {
    @EnvironmentObject private var state: AppState
    let peer: Peer?
    @State private var expanded = false
    @State private var key = ""
    @State private var confirmation = ""
    @State private var input = false
    @State private var clipboard = false
    @State private var files = false

    private var valid: Bool {
        key == confirmation && key.trimmingCharacters(in: .whitespacesAndNewlines).count >= 12
            && key.utf8.count <= 256 && state.screenAllowed && (!input || state.inputAllowed)
    }

    var body: some View {
        Section("本机密钥访问") {
            if let id = state.trustedDevice {
                Text("\(state.peerName(id)) · \(id.suffix(6))  /  \(state.trustedScope)")
            } else if state.trustedLoadFailed {
                Text("预授权加载失败，请撤销旧配置或重新设置。")
            } else {
                Text("已关闭 · 每次连接需在本机确认").foregroundStyle(.secondary)
            }
            if state.trustedDevice != nil || state.trustedLoadFailed {
                Button("撤销密钥并结束密钥会话", role: .destructive) {
                    Task { await state.trustedAccess(action: "clear") }
                }
            }
            if let peer, state.remoteState.state == "idle" {
                DisclosureGroup("授权 \(peer.displayName) · \(peer.deviceId.suffix(6))", isExpanded: $expanded) {
                    Text("此设备持有密钥即可直接查看本机屏幕。保存后会替换旧授权，重启应用后仍有效。请使用独立的随机密钥。")
                        .font(.callout)
                    MacPermissionPanel()
                    SecureField("新密钥，至少 12 个字符", text: $key)
                    SecureField("再次输入密钥", text: $confirmation)
                    Toggle("操作鼠标和键盘", isOn: $input).disabled(!state.inputAllowed)
                    Toggle("共享剪贴板", isOn: $clipboard)
                    Toggle("传输文件", isOn: $files)
                    Button("授权此设备") {
                        let password = key
                        key = ""
                        confirmation = ""
                        expanded = false
                        Task {
                            await state.trustedAccess(action: "set", peerID: peer.deviceId,
                                password: password, input: input, clipboard: clipboard, file: files)
                        }
                    }
                    .disabled(!valid)
                }
                .onChange(of: expanded) { _, open in
                    if !open { key = ""; confirmation = "" }
                }
            }
        }
        .disabled(state.savingAccess || !state.engineReady)
    }
}
#endif
