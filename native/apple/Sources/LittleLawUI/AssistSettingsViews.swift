import LittleLawCore
import SwiftUI
import UniformTypeIdentifiers
import UserNotifications
#if os(iOS)
import UIKit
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
    @State private var publicTargetId = ""
    @State private var publicTargetCode = ""
    /// 从设备详情进入时带目标设备；从工作台进入时为空、需先选设备。
    var targetPeer: Peer? = nil

    var body: some View {
        List {
            pendingPairSection
            dualModeSection
            sessionSection
            publicSection
            Section("本机被协助") {
                Text(AssistCapability.local.userDescription)
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                #if os(iOS)
                Text("被控画面在 App 内采集共享；切到后台/锁屏会停帧，回前台恢复。iOS 禁止注入触控，对方只能看屏标注")
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                #endif
                // 被协助权限上限只在此处预设（邀请弹窗与
                // 被控界面是会话内确认，不再第三处重复）。
                #if os(iOS)
                Toggle("允许对方操作（鼠标与键盘）", isOn: .constant(false))
                    .disabled(true)
                Text("iOS 系统禁止注入触控：本机被控只能共享看屏指导，此开关在 iOS 上无法开启（不是故障）。本机主控其他设备时操作权限正常申请，由对方授权")
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                #else
                Toggle("允许对方操作（鼠标与键盘）", isOn: $state.permInput)
                #endif
                Toggle("同步剪贴板", isOn: $state.permClipboard)
                Toggle("传输文件", isOn: $state.permFile)
                Text("以上为本机被协助的权限上限，授权时按此收紧；关闭「允许对方操作」即仅查看")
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
                HStack {
                    Text("无人值守（预先授权）")
                    Spacer()
                    Text("未开启")
                        .foregroundStyle(.secondary)
                }
                Text("本机被无人值守连入需预先设密码，内核尚未提供设密码的 facade 入口，此处如实标注、不放假开关；申请对方时可在上方填对方的无人值守密码")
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
                if state.publicAudit.isEmpty {
                    EmptyStateView(
                        title: "暂无协助记录",
                        message: "公网远控的发码/拨入/会话记录会显示在这里")
                } else {
                    ForEach(state.publicAudit.indices, id: \.self) { index in
                        Text(state.publicAudit[index])
                            .font(.footnote)
                            .foregroundStyle(.secondary)
                    }
                }
            }
        }
        .navigationTitle("协助")
        .refreshable {
            await state.refresh()
            await state.loadPublicAudit()
        }
        .task { await state.loadPublicAudit() }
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

    /// 远控双模式入口，方向必须一眼分清：
    /// - 邀请控制（本机被控）：分享我的屏幕，邀请对方操作。
    ///   先上报本机能力/权限上限并给对方发邀请消息，对方
    ///   点「请求控制」发起后，本机弹授权窗点允许才共享。
    /// - 请求控制（本机主控）：请求操作对方屏幕。直接向
    ///   对方发 remote.request 申请，对方授权后我来操作。
    @ViewBuilder
    private var dualModeSection: some View {
        Section("远程协助（两种模式）") {
            Text("邀请控制是把我的屏幕给对方操作（本机被控）；请求控制是我去操作对方的屏幕（本机主控）。两种模式都要被控一方点「允许」授权后才开始共享，可随时断开")
                .font(.footnote)
                .foregroundStyle(.secondary)
            if let waiting = state.remoteInvitePeer {
                VStack(alignment: .leading, spacing: 6) {
                    Label(
                        "已邀请 \(waiting.displayName) 控制本机",
                        systemImage: "hourglass")
                        .font(.headline)
                    Text("等待对方在设备详情/协助页点「请求控制」发起；对方发起后这里会弹授权窗，你点「允许」才开始共享你的屏幕")
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                    Button("取消等待邀请", role: .destructive) {
                        state.cancelRemoteInvite()
                    }
                    .buttonStyle(.bordered)
                }
                .padding(.vertical, 4)
            }
            if let targetPeer {
                LabeledContent("目标设备", value: targetPeer.displayName)
                LabeledContent(
                    "链路", value: state.linkText(peerId: targetPeer.deviceId))
                modeButtons(peer: targetPeer)
            } else if state.peers.isEmpty {
                EmptyStateView(
                    title: "还没有可协助的设备",
                    message: "先在设备页配对一台设备，再从这里邀请对方控制本机、或请求控制对方")
            } else {
                ForEach(state.peers) { peer in
                    VStack(alignment: .leading, spacing: 8) {
                        HStack {
                            Text(peer.displayName)
                            Spacer()
                            RouteBadge(
                                route: state.routeInfo(
                                    peerId: peer.deviceId).route,
                                label: state.routeInfo(
                                    peerId: peer.deviceId).label,
                                compact: true)
                        }
                        modeButtons(peer: peer)
                    }
                    .padding(.vertical, 4)
                }
            }
            if state.remoteState.state != "idle" {
                Text("已有协助会话进行中（见下方「远控会话」），断开后才能再邀请或请求")
                    .font(.footnote)
                    .foregroundStyle(.secondary)
            }
            SecureField("对方无人值守密码（可选，仅「请求控制」用，填了免对方弹窗）",
                        text: $unattendedPassword)
        }
    }

    /// 双模式按钮组（协助页与目标设备共用同一套文案口径）。
    @ViewBuilder
    private func modeButtons(peer: Peer) -> some View {
        let busy = !state.engineReady
            || state.remoteState.state != "idle"
            || state.remoteInvitePeer != nil
        VStack(spacing: 8) {
            Button {
                Task { await state.remoteInvite(peer: peer) }
            } label: {
                modeLabel(
                    title: "邀请控制（请对方控制我）",
                    subtitle: inviteSubtitle,
                    systemImage: "display")
            }
            .buttonStyle(.borderedProminent)
            .disabled(busy)
            Button {
                Task {
                    await state.remoteRequest(
                        peer: peer,
                        unattendedPassword: unattendedPassword)
                }
            } label: {
                modeLabel(
                    title: "请求控制（我控制对方）",
                    subtitle: "请求操作对方屏幕：向对方发申请，对方授权后我来操作",
                    systemImage: "cursorarrow.click")
            }
            .buttonStyle(.bordered)
            .disabled(busy)
        }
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

    /// 邀请副标题：主文案固定区分方向，能力/权限上限如实
    /// 补一句（iOS 不能注入、操作权限关时只能查看），
    /// 不承诺本机给不了的控制。
    private var inviteSubtitle: String {
        let base = "分享我的屏幕，邀请对方操作：对方发起后由我授权"
        #if os(iOS)
        return base + "（iOS 只能共享看屏指导，对方不能注入操作）"
        #else
        return state.permInput
            ? base
            : base + "（当前「允许对方操作」未开，对方只能查看，可在下方打开）"
        #endif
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
            if state.remoteSessionLive {
                Button("打开远控界面") {
                    state.remoteSessionPresented = true
                }
                .buttonStyle(.borderedProminent)
            }
            // 画面只在独立远控界面显示（主控/被控分开），
            // 协助页不再内嵌一份重复画面区。
            if state.remoteState.state == "active" {
                Text(isControlling
                    ? "主控会话进行中，点上方「打开远控界面」看画面与操作。"
                    : "点上方「打开远控界面」管理权限或断开。")
                    .font(.footnote)
                    .foregroundStyle(.secondary)
            }
            // 被控采集诊断在协助页也可见可重试，不必先
            // 打开远控界面才发现画面根本没共享出去。
            if !isControlling,
               state.remoteState.state == "active"
                || state.publicRemote.hostState == "active" {
                if let status = state.screenCaptureStatus {
                    Text(status.message)
                        .font(.footnote)
                        .foregroundStyle(
                            status.phase == .capturing ? Color.green : Color.orange)
                }
                if let sendNote = state.screenFrameSendNote {
                    Text(sendNote)
                        .font(.footnote)
                        .foregroundStyle(.red)
                }
                if state.screenCaptureStatus?.canRetry == true {
                    Button {
                        state.retryScreenCapture()
                    } label: {
                        #if os(iOS)
                        Label(
                            "重新授权并开始共享",
                            systemImage: "record.circle")
                        #else
                        Label("重试采集", systemImage: "arrow.clockwise")
                        #endif
                    }
                    .buttonStyle(.borderedProminent)
                }
            }
        }
    }

    /// 本机是主控且会话已建立（已配对或公网任一）。
    private var isControlling: Bool {
        (state.remoteState.state == "active"
            && state.remoteState.role == "controller")
            || state.publicRemote.controllerState == "active"
    }

    /// 公网远控（remote.public* 真 facade）：本机 ID/验证码
    /// 被控开关 + 拨号未配对设备。默认关、验证码一次性、
    /// 点按确认双因子（关掉须明示风险）。
    @ViewBuilder
    private var publicSection: some View {
        Section("公网远控（未配对临时协助）") {
            LabeledContent(
                "本机设备 ID",
                value: state.publicRemote.publicId.isEmpty
                    ? "—" : state.publicRemote.publicId)
            if state.publicRemote.hostState == "idle"
                && !state.publicRemote.codeIssued {
                Button("开启公网远控（生成验证码）") {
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
                    Button("关闭公网远控", role: .destructive) {
                        Task { await state.publicDisable() }
                    }
                    .buttonStyle(.bordered)
                }
                if state.publicRemote.hostState == "incoming" {
                    HStack(spacing: 12) {
                        Button("允许") {
                            Task { await state.publicRespond(accept: true) }
                        }
                        .buttonStyle(.borderedProminent)
                        Button("拒绝") {
                            Task { await state.publicRespond(accept: false) }
                        }
                        .buttonStyle(.bordered)
                    }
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
                Button("拨号协助对方") {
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

    private var publicHostStateText: String {
        switch state.publicRemote.hostState {
        case "waiting":
            return state.publicRemote.aliasConnected
                ? "等待拨入（中继已连接）" : "等待拨入（中继连接中）"
        case "incoming": return "有拨入请求，待你确认"
        case "active": return "协助中"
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
    @State private var notificationStatus = "检查中…"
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
        .task { await refreshNotificationStatus() }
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
                Text("未接远程推送服务：App 在后台/被杀时靠中转离线邮箱暂存，打开后补投；App 运行期间新消息/配对请求会发本地通知（需授权）。")
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                Button("请求通知权限") {
                    Task {
                        _ = try? await UNUserNotificationCenter.current()
                            .requestAuthorization(options: [.alert, .sound, .badge])
                        await refreshNotificationStatus()
                    }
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
        let settings = await UNUserNotificationCenter.current()
            .notificationSettings()
        switch settings.authorizationStatus {
        // .ephemeral 仅 iOS 14+（App Clip 临时授权），
        // macOS 上该 case 不存在（API_UNAVAILABLE），
        // 不守卫 macOS swift build 直接挂。
        #if os(iOS)
        case .authorized, .provisional, .ephemeral:
            notificationStatus = "已授权"
        #else
        case .authorized, .provisional:
            notificationStatus = "已授权"
        #endif
        case .denied:
            notificationStatus = "已拒绝（去系统设置开启）"
        case .notDetermined:
            notificationStatus = "未决定"
        @unknown default:
            notificationStatus = "未知"
        }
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
