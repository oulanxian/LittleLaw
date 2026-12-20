import LittleLawCore
import SwiftUI
import UniformTypeIdentifiers
#if os(iOS)
import UIKit
#elseif os(macOS)
import AppKit
#endif

/// 通话界面（语音/视频）：来电接听/拒绝、呼叫中取消、
/// 通话中静音/扬声器/摄像头/挂断 + 计时。
/// 信令走约定 call.request/respond/end（见 Models 约定段）；
/// 内核 call 模块未上线时发起即如实失败回 idle，本界面
/// 不假装接通。媒体（WebRTC 音视频轨）随内核 call facade
/// 一并接入，视频区在此之前如实标注，不放假画面。
struct CallView: View {
    @EnvironmentObject private var state: AppState
    @State private var now = Date()

    private var peerName: String {
        state.callState.peerId.map { state.peerName($0) } ?? "对方"
    }

    var body: some View {
        VStack(spacing: 24) {
            Spacer()
            Image(systemName: state.callState.video ? "video" : "phone")
                .font(.system(size: 44))
                .foregroundStyle(.primary)
            VStack(spacing: 6) {
                Text(peerName)
                    .font(.title2.weight(.semibold))
                Text(statusText)
                    .font(.subheadline)
                    .foregroundStyle(.secondary)
                if let peerId = state.callState.peerId {
                    RouteBadge(
                        route: state.routeInfo(peerId: peerId).route,
                        label: state.routeInfo(peerId: peerId).label)
                }
                if state.callState.state == "outgoing" {
                    Text("对方设备上会弹出来电提示；45 秒无应答将自动挂断并说明原因")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .multilineTextAlignment(.center)
                }
            }
            if state.callState.video {
                // 视频画面区：媒体未接时如实标注，不放假画面。
                RoundedRectangle(cornerRadius: 16)
                    .fill(Color.secondary.opacity(0.12))
                    .frame(maxWidth: .infinity)
                    .frame(height: 220)
                    .overlay {
                        Text(state.callState.state == "active"
                            ? "视频媒体未接通（内核 call 媒体管线未上线）"
                            : "等待对方接听…")
                            .font(.footnote)
                            .foregroundStyle(.secondary)
                            .multilineTextAlignment(.center)
                            .padding()
                    }
            }
            Spacer()
            controls
        }
        .padding(24)
        .task {
            while !Task.isCancelled {
                now = Date()
                try? await Task.sleep(nanoseconds: 1_000_000_000)
            }
        }
    }

    private var statusText: String {
        switch state.callState.state {
        case "outgoing":
            return state.callState.video ? "正在发起视频通话…" : "正在呼叫…"
        case "incoming":
            return state.callState.video ? "邀请你视频通话" : "邀请你语音通话"
        case "active":
            if let started = state.callState.startedAtMs {
                let seconds = max(
                    0, Int(now.timeIntervalSince1970) - Int(started / 1000))
                return String(
                    format: "通话中 %d:%02d", seconds / 60, seconds % 60)
            }
            return "通话中"
        default:
            return ""
        }
    }

    @ViewBuilder
    private var controls: some View {
        if state.callState.state == "incoming" {
            HStack(spacing: 48) {
                callButton("拒绝", "phone.down.fill", .red) {
                    Task { await state.respondCall(accept: false) }
                }
                callButton("接听", "phone.fill", .green) {
                    Task { await state.respondCall(accept: true) }
                }
            }
        } else {
            HStack(spacing: 28) {
                if state.callState.state == "active" {
                    toggleButton(
                        state.callMuted ? "取消静音" : "静音",
                        state.callMuted ? "mic.slash.fill" : "mic.fill",
                        isOn: state.callMuted
                    ) { Task { await state.setCallMuted(!state.callMuted) } }
                    toggleButton(
                        "扬声器",
                        state.callSpeaker ? "speaker.wave.3.fill" : "speaker.fill",
                        isOn: state.callSpeaker
                    ) { state.callSpeaker.toggle() }
                    if state.callState.video {
                        toggleButton(
                            state.callCameraOn ? "关摄像头" : "开摄像头",
                            state.callCameraOn ? "video.fill" : "video.slash.fill",
                            isOn: !state.callCameraOn
                        ) { Task { await state.setCallCameraOn(!state.callCameraOn) } }
                    }
                }
                callButton(
                    state.callState.state == "outgoing" ? "取消" : "挂断",
                    "phone.down.fill", .red
                ) {
                    Task { await state.endCall() }
                }
            }
        }
    }

    private func callButton(
        _ title: String, _ systemImage: String, _ color: Color,
        action: @escaping () -> Void
    ) -> some View {
        VStack(spacing: 6) {
            Button(action: action) {
                Image(systemName: systemImage)
                    .font(.title3)
                    .foregroundStyle(.white)
                    .frame(width: 60, height: 60)
                    .background(color, in: Circle())
            }
            .buttonStyle(.plain)
            Text(title).font(.caption)
        }
    }

    private func toggleButton(
        _ title: String, _ systemImage: String, isOn: Bool,
        action: @escaping () -> Void
    ) -> some View {
        VStack(spacing: 6) {
            Button(action: action) {
                Image(systemName: systemImage)
                    .font(.title3)
                    .foregroundStyle(isOn ? Color.white : Color.primary)
                    .frame(width: 60, height: 60)
                    .background(
                        isOn ? Color.accentColor
                            : Color.secondary.opacity(0.15),
                        in: Circle())
            }
            .buttonStyle(.plain)
            Text(title).font(.caption)
        }
    }
}

/// 远控画面区：最新帧图片（约定 remote.frameLatest 轮询，
/// AppState.syncFramePolling 驱动）+ 主控输入。
/// - 无帧时如实标注等待原因，不放假画面。
/// - 点按/拖拽按当前模式发 pointerDown/Move/Up 或
///   annotation（看屏指导标注），坐标 0..1 归一化，
///   走 remote.sendInput / publicSendInput 真 facade。
/// - 键盘条：文本上屏（textInput）+ 常用特殊键（keyDown）。
struct RemoteFrameView: View {
    @EnvironmentObject private var state: AppState
    /// 独立远控界面传 nil 撑满可用高度；协助页内嵌用固定高。
    var frameHeight: CGFloat? = 260
    @State private var annotationMode = false
    @State private var keyboardText = ""
    @State private var lastDragSent = Date.distantPast

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            frameArea
            HStack(spacing: 12) {
                Picker("操作模式", selection: $annotationMode) {
                    Text("操作").tag(false)
                    Text("标注指引").tag(true)
                }
                .pickerStyle(.segmented)
                .frame(maxWidth: 220)
                Spacer()
                if let atMs = state.remoteFrameAtMs {
                    Text("帧 \(Format.timeMs(atMs))")
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                }
            }
            HStack(spacing: 8) {
                TextField("输入文字发送到对方", text: $keyboardText)
                    .textFieldStyle(.roundedBorder)
                    .onSubmit { sendKeyboardText() }
                Button("发送") { sendKeyboardText() }
                    .disabled(keyboardText.isEmpty)
            }
            HStack(spacing: 8) {
                Button("右键") {
                    Task {
                        await state.sendRemoteInput(event: [
                            "kind": .string("pointerDown"),
                            "x": .number(0.5), "y": .number(0.5),
                            "button": .string("right"),
                        ])
                        await state.sendRemoteInput(event: [
                            "kind": .string("pointerUp"),
                            "x": .number(0.5), "y": .number(0.5),
                            "button": .string("right"),
                        ])
                    }
                }
                .buttonStyle(.bordered)
                .font(.caption)
                Button("滚轮↑") { sendWheel(deltaY: -3) }
                    .buttonStyle(.bordered)
                    .font(.caption)
                Button("滚轮↓") { sendWheel(deltaY: 3) }
                    .buttonStyle(.bordered)
                    .font(.caption)
                ForEach(
                    ["Return", "Tab", "Escape", "Backspace",
                     "Up", "Down", "Left", "Right"],
                    id: \.self
                ) { key in
                    Button(key) {
                        Task {
                            await state.sendRemoteInput(event: [
                                "kind": .string("keyDown"),
                                "key": .string(key),
                            ])
                            await state.sendRemoteInput(event: [
                                "kind": .string("keyUp"),
                                "key": .string(key),
                            ])
                        }
                    }
                    .buttonStyle(.bordered)
                    .font(.caption)
                }
            }
        }
    }

    @ViewBuilder
    private var frameArea: some View {
        GeometryReader { geometry in
            ZStack {
                RoundedRectangle(cornerRadius: 12)
                    .fill(Color.secondary.opacity(0.12))
                if let data = state.remoteFrameData,
                   let image = platformImage(data) {
                    Image(decorative: image, scale: 1)
                        .resizable()
                        .scaledToFit()
                        .clipShape(RoundedRectangle(cornerRadius: 12))
                } else {
                    Text(state.remoteFrameNote
                        ?? "等待对方画面帧…（信令已通，画面帧到达后显示在这里）")
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                        .multilineTextAlignment(.center)
                        .padding()
                }
            }
            .contentShape(Rectangle())
            .gesture(
                DragGesture(minimumDistance: 0)
                    .onChanged { value in
                        handleDrag(value, in: geometry.size, ended: false)
                    }
                    .onEnded { value in
                        handleDrag(value, in: geometry.size, ended: true)
                    })
        }
        .frame(
            minHeight: frameHeight ?? 300,
            maxHeight: frameHeight ?? .infinity)
    }

    private func platformImage(_ data: Data) -> CGImage? {
        #if os(iOS)
        return UIImage(data: data)?.cgImage
        #elseif os(macOS)
        guard let image = NSImage(data: data) else { return nil }
        var rect = CGRect(origin: .zero, size: image.size)
        return image.cgImage(
            forProposedRect: &rect, context: nil, hints: nil)
        #else
        return nil
        #endif
    }

    private func normalized(
        _ point: CGPoint, in size: CGSize
    ) -> (x: Double, y: Double) {
        guard size.width > 0, size.height > 0 else { return (0, 0) }
        return (
            min(1, max(0, Double(point.x / size.width))),
            min(1, max(0, Double(point.y / size.height))))
    }

    private func handleDrag(
        _ value: DragGesture.Value, in size: CGSize, ended: Bool
    ) {
        let start = normalized(value.startLocation, in: size)
        let current = normalized(value.location, in: size)
        if annotationMode {
            // 标注：松手时发一处标注点（drawStart/Point/End
            // 由内核 annotation 事件承载）。
            guard ended else { return }
            Task {
                await state.sendRemoteInput(event: [
                    "kind": .string("annotation"),
                    "annotationKind": .string("drawPoint"),
                    "x": .number(current.x),
                    "y": .number(current.y),
                ])
            }
            return
        }
        if ended {
            Task {
                await state.sendRemoteInput(event: [
                    "kind": .string("pointerUp"),
                    "x": .number(current.x),
                    "y": .number(current.y),
                    "button": .string("left"),
                ])
                await state.flushRemoteInput()
            }
            return
        }
        // 按下首帧发 pointerDown，拖拽节流发 pointerMove。
        let now = Date()
        let isFirst = value.translation == .zero
        guard isFirst || now.timeIntervalSince(lastDragSent) > 0.05 else {
            return
        }
        lastDragSent = now
        Task {
            await state.sendRemoteInput(event: [
                "kind": .string(isFirst ? "pointerDown" : "pointerMove"),
                "x": .number(isFirst ? start.x : current.x),
                "y": .number(isFirst ? start.y : current.y),
                "button": .string("left"),
            ])
        }
    }

    private func sendWheel(deltaY: Int) {
        Task {
            await state.sendRemoteInput(event: [
                "kind": .string("wheel"),
                "x": .number(0.5), "y": .number(0.5),
                "deltaYMilli": .number(Double(deltaY * 1000)),
                "deltaXMilli": .number(0),
            ])
            await state.flushRemoteInput()
        }
    }

    private func sendKeyboardText() {
        let text = keyboardText
        guard !text.isEmpty else { return }
        keyboardText = ""
        Task {
            await state.sendRemoteInput(event: [
                "kind": .string("textInput"),
                "text": .string(text),
            ])
        }
    }
}

/// 被控邀请弹窗（全局，任意页面）：接受前勾选权限
/// （操作/剪贴板/文件），拒绝直接回绝。iOS 系统禁止
/// 注入触控，操作项如实禁用标注「只能看屏指导」。
struct RemoteInviteView: View {
    @EnvironmentObject private var state: AppState
    let incoming: RemoteIncoming
    let isPublic: Bool
    @State private var responding = false

    var body: some View {
        VStack(spacing: 18) {
            Image(systemName: "person.wave.2")
                .font(.system(size: 40))
                .foregroundStyle(.primary)
                .padding(.top, 8)
            VStack(spacing: 6) {
                Text(isPublic ? "公网远控请求" : "协助请求")
                    .font(.title3.weight(.semibold))
                Text("「\(incoming.peerName)」请求查看你的屏幕")
                    .font(.subheadline)
                    .foregroundStyle(.secondary)
                    .multilineTextAlignment(.center)
                if !incoming.safetyCode.isEmpty {
                    Text("安全码 \(incoming.safetyCode)，请与对方核对一致后再允许")
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                }
                if !incoming.reason.isEmpty {
                    Text("对方说明：\(incoming.reason)")
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                }
            }
            permissionSection
            Text("允许后进入远控界面，你可随时断开；权限只对本次会话生效")
                .font(.caption)
                .foregroundStyle(.secondary)
                .multilineTextAlignment(.center)
            HStack(spacing: 16) {
                Button(role: .destructive) {
                    respond(accept: false)
                } label: {
                    Text("拒绝")
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 6)
                }
                .buttonStyle(.bordered)
                .disabled(responding)
                Button {
                    respond(accept: true)
                } label: {
                    Text(responding ? "处理中…" : "允许")
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 6)
                }
                .buttonStyle(.borderedProminent)
                .disabled(responding)
            }
        }
        .padding(24)
    }

    @ViewBuilder
    private var permissionSection: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text("授予权限")
                .font(.subheadline.weight(.semibold))
            #if os(iOS)
            Toggle("允许对方操作（鼠标与键盘）", isOn: .constant(false))
                .disabled(true)
            Text("iOS 系统禁止注入触控：对方只能看屏并标注指引，不能操作你的手机")
                .font(.caption)
                .foregroundStyle(.secondary)
            #else
            Toggle("允许对方操作（鼠标与键盘）", isOn: $state.permInput)
            #endif
            Toggle("同步剪贴板", isOn: $state.permClipboard)
            Toggle("传输文件", isOn: $state.permFile)
        }
        .padding(14)
        .background(
            Color.secondary.opacity(0.08),
            in: RoundedRectangle(cornerRadius: 14))
    }

    private func respond(accept: Bool) {
        responding = true
        Task {
            if isPublic {
                await state.publicRespond(accept: accept)
            } else {
                await state.remoteRespond(
                    peerId: incoming.peerId, accept: accept)
            }
            responding = false
        }
    }
}

/// 配对请求弹窗（全局）：与来电/远控邀请共用根视图
/// 单 sheet 呈现，避免多 alert 叠加互相吞掉。
struct PairConfirmView: View {
    @EnvironmentObject private var state: AppState
    let request: PendingPairRequest

    var body: some View {
        VStack(spacing: 18) {
            Image(systemName: "person.2")
                .font(.system(size: 40))
                .foregroundStyle(.primary)
                .padding(.top, 8)
            VStack(spacing: 6) {
                Text("配对请求")
                    .font(.title3.weight(.semibold))
                Text("「\(request.displayName)」请求与你配对")
                    .font(.subheadline)
                    .foregroundStyle(.secondary)
                Text("安全码 \(Format.pin(request.pin))，请与对方核对一致后再确认")
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                    .multilineTextAlignment(.center)
            }
            HStack(spacing: 16) {
                Button(role: .destructive) {
                    state.pairAlert = nil
                    Task {
                        await state.respondPair(
                            request: request, accept: false)
                    }
                } label: {
                    Text("拒绝")
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 6)
                }
                .buttonStyle(.bordered)
                Button {
                    state.pairAlert = nil
                    Task {
                        await state.respondPair(
                            request: request, accept: true)
                    }
                } label: {
                    Text("确认配对")
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 6)
                }
                .buttonStyle(.borderedProminent)
            }
            Button("稍后处理（协助页里也能确认）") {
                state.pairAlert = nil
            }
            .font(.footnote)
        }
        .padding(24)
    }
}

/// 独立远控界面（全局 sheet，任意页面可达）：会话状态、
/// 画面区（主控拉帧显示 + 触控/键鼠映射）、工具栏
/// （画质/帧率/剪贴板/文件/断开）、权限开关、日志。
/// 收起不中断会话，根视图悬浮条可再打开。
struct RemoteSessionView: View {
    @EnvironmentObject private var state: AppState
    @Environment(\.dismiss) private var dismiss
    @State private var now = Date()
    @State private var showingFileImporter = false

    private var isControlling: Bool {
        (state.remoteState.state == "active"
            && state.remoteState.role == "controller")
            || state.publicRemote.controllerState == "active"
    }

    private var isHost: Bool {
        (state.remoteState.state == "active"
            && state.remoteState.role != "controller")
            || state.publicRemote.hostState == "active"
    }

    private var isWaiting: Bool {
        state.remoteState.state == "requesting"
            || ["dialing", "requesting"]
                .contains(state.publicRemote.controllerState)
    }

    private var peerId: String? {
        state.remoteState.peerId
    }

    private var title: String {
        if let peerId, !peerId.isEmpty {
            return state.peerName(peerId)
        }
        if let target = state.publicRemote.controllerTarget,
           !target.isEmpty {
            return "公网设备 \(target)"
        }
        return "远控会话"
    }

    var body: some View {
        VStack(spacing: 12) {
            header
            if isControlling {
                RemoteFrameView(frameHeight: nil)
                toolbar
            } else if isHost {
                hostStatus
            } else if isWaiting {
                waitingStatus
            } else {
                EmptyStateView(
                    title: "暂无进行中的远控会话",
                    message: "在协助页申请或接受协助后，这里显示画面与控制")
            }
            permissionSection
            logSection
        }
        .padding(16)
        .task {
            while !Task.isCancelled {
                now = Date()
                try? await Task.sleep(nanoseconds: 1_000_000_000)
            }
        }
        .fileImporter(
            isPresented: $showingFileImporter,
            allowedContentTypes: [.item],
            allowsMultipleSelection: false
        ) { result in
            handlePickedFile(result)
        }
    }

    @ViewBuilder
    private var header: some View {
        HStack(alignment: .top, spacing: 10) {
            VStack(alignment: .leading, spacing: 4) {
                Text(title)
                    .font(.headline)
                    .lineLimit(1)
                HStack(spacing: 8) {
                    Text(statusText)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                    if let peerId, !peerId.isEmpty {
                        RouteBadge(
                            route: state.routeInfo(peerId: peerId).route,
                            label: state.routeInfo(peerId: peerId).label,
                            compact: true)
                    }
                    if let since = state.remoteSessionSince {
                        Text(durationText(since: since))
                            .font(.caption.monospacedDigit())
                            .foregroundStyle(.secondary)
                    }
                }
            }
            Spacer()
            Button("收起") { dismiss() }
                .buttonStyle(.bordered)
            Button("断开", role: .destructive) {
                Task { await disconnect() }
            }
            .buttonStyle(.bordered)
            .disabled(!state.remoteSessionLive)
        }
    }

    private var statusText: String {
        if isControlling { return "主控中 · 正在查看对方屏幕" }
        if isHost { return "被控中 · 对方正在查看你的屏幕" }
        if isWaiting { return "等待对方授权…" }
        return "未连接"
    }

    private func durationText(since: Date) -> String {
        let seconds = max(0, Int(now.timeIntervalSince(since)))
        return String(format: "%d:%02d", seconds / 60, seconds % 60)
    }

    @ViewBuilder
    private var waitingStatus: some View {
        VStack(spacing: 12) {
            ProgressView()
            Text("已发出协助邀请，等待对方在设备上点「允许」")
                .font(.subheadline)
                .multilineTextAlignment(.center)
            if state.remoteState.queuedSignals > 0
                || !state.remoteState.transportRouted {
                Text("邀请信令排队中（中转未连接），对方现在收不到；连上后自动发出。60 秒无人授权将自动撤回并提示")
                    .font(.footnote)
                    .foregroundStyle(.orange)
                    .multilineTextAlignment(.center)
            } else {
                Text("对方设备会全局弹窗提示；60 秒无人授权将自动撤回并提示原因")
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                    .multilineTextAlignment(.center)
            }
            Button("取消申请", role: .destructive) {
                Task { await disconnect() }
            }
            .buttonStyle(.bordered)
        }
        .frame(maxWidth: .infinity)
        .padding(.vertical, 32)
    }

    @ViewBuilder
    private var hostStatus: some View {
        VStack(spacing: 10) {
            Image(systemName: "eye")
                .font(.system(size: 36))
                .foregroundStyle(.primary)
            Text("对方正在查看你的屏幕")
                .font(.headline)
            #if os(iOS)
            Text("iOS 只能看屏指导：对方不能注入触控，可在画面上标注指引。你可随时断开")
                .font(.footnote)
                .foregroundStyle(.secondary)
                .multilineTextAlignment(.center)
            #else
            Text(state.permInput
                ? "已授予操作权限：对方可移动鼠标与输入。你可随时断开"
                : "仅查看：对方不能操作你的电脑。你可随时断开")
                .font(.footnote)
                .foregroundStyle(.secondary)
                .multilineTextAlignment(.center)
            #endif
        }
        .frame(maxWidth: .infinity)
        .padding(.vertical, 28)
        .background(
            Color.secondary.opacity(0.08),
            in: RoundedRectangle(cornerRadius: 14))
    }

    @ViewBuilder
    private var toolbar: some View {
        HStack(spacing: 10) {
            qualityMenu
            fpsMenu
            Button {
                Task { await state.sendRemoteClipboard() }
            } label: {
                Label("剪贴板", systemImage: "doc.on.clipboard")
            }
            .buttonStyle(.bordered)
            Button {
                showingFileImporter = true
            } label: {
                Label("文件", systemImage: "doc.badge.plus")
            }
            .buttonStyle(.bordered)
            .disabled(peerId == nil)
            Spacer()
        }
        .font(.caption)
    }

    @ViewBuilder
    private var qualityMenu: some View {
        Menu {
            qualityButton("流畅 480p", width: 854, height: 480)
            qualityButton("高清 720p", width: 1280, height: 720)
            qualityButton("超清 1080p", width: 1920, height: 1080)
        } label: {
            Label(
                "画质 \(state.remoteMediaHeight)p",
                systemImage: "slider.horizontal.3")
        }
        .buttonStyle(.bordered)
    }

    @ViewBuilder
    private func qualityButton(
        _ title: String, width: Int, height: Int
    ) -> some View {
        Button {
            Task {
                await state.applyRemoteMedia(
                    width: width, height: height,
                    fps: state.remoteMediaFps)
            }
        } label: {
            if state.remoteMediaHeight == height {
                Label(title, systemImage: "checkmark")
            } else {
                Text(title)
            }
        }
    }

    @ViewBuilder
    private var fpsMenu: some View {
        Menu {
            fpsButton(15)
            fpsButton(30)
            fpsButton(60)
        } label: {
            Label(
                "帧率 \(state.remoteMediaFps)fps",
                systemImage: "gauge.with.dots.needle.33percent")
        }
        .buttonStyle(.bordered)
    }

    @ViewBuilder
    private func fpsButton(_ fps: Int) -> some View {
        Button {
            Task {
                await state.applyRemoteMedia(
                    width: state.remoteMediaWidth,
                    height: state.remoteMediaHeight, fps: fps)
            }
        } label: {
            if state.remoteMediaFps == fps {
                Label("\(fps)fps", systemImage: "checkmark")
            } else {
                Text("\(fps)fps")
            }
        }
    }

    @ViewBuilder
    private var permissionSection: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text(isHost ? "本次授予权限" : "本机被协助权限上限")
                .font(.subheadline.weight(.semibold))
            if let granted = state.remoteState.grantedInput {
                LabeledContent(
                    "对方操作", value: granted ? "已授予" : "仅查看")
                    .font(.footnote)
            }
            #if os(iOS)
            Toggle("允许对方操作", isOn: .constant(false))
                .disabled(true)
            #else
            Toggle("允许对方操作（鼠标与键盘）", isOn: $state.permInput)
            #endif
            Toggle("同步剪贴板", isOn: $state.permClipboard)
            Toggle("传输文件", isOn: $state.permFile)
        }
        .font(.footnote)
        .padding(12)
        .background(
            Color.secondary.opacity(0.08),
            in: RoundedRectangle(cornerRadius: 14))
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

    @ViewBuilder
    private var logSection: some View {
        if !state.remoteLog.isEmpty {
            VStack(alignment: .leading, spacing: 4) {
                ForEach(
                    Array(state.remoteLog.suffix(4).enumerated()),
                    id: \.offset
                ) { entry in
                    Text(entry.element)
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                        .lineLimit(2)
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        }
    }

    private func disconnect() async {
        if state.publicRemote.controllerState == "active"
            || ["dialing", "requesting"]
                .contains(state.publicRemote.controllerState)
            || state.publicRemote.hostState == "active" {
            await state.publicEnd()
        }
        if state.remoteState.state != "idle" {
            await state.remoteEnd()
        }
        dismiss()
    }

    private func handlePickedFile(_ result: Result<[URL], Error>) {
        switch result {
        case .failure(let error):
            state.showNotice(
                "选择文件失败：\(error.localizedDescription)",
                seconds: 6)
        case .success(let urls):
            guard let url = urls.first else { return }
            guard let peerId,
                  let conversation = state.conversations.first(
                    where: { $0.peerId == peerId }) else {
                state.showNotice(
                    "公网远控未配对，不能直接传文件；先配对该设备再发送",
                    seconds: 7)
                return
            }
            Task {
                let outcome = await state.sendFile(
                    conversation: conversation, pickedUrl: url,
                    caption: "")
                state.showNotice(outcome.message, seconds: 6)
            }
        }
    }
}
