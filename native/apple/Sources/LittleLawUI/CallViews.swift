import LittleLawCore
import SwiftUI
import UniformTypeIdentifiers
#if os(iOS)
import UIKit
#elseif os(macOS)
import AppKit
#endif

/// 通话界面（语音/视频）：真实阶段（呼叫中/对方响铃/
/// 连接中/已接通计时）、对端视频帧 + 本地预览小窗、
/// 静音/扬声器/摄像头/挂断。媒体走 CallMediaEngine
/// （麦克风 PCM16 / 前摄 JPEG），信令走 call.* facade；
/// 媒体失败原因在界面如实标注，不假装接通。
struct CallView: View {
    @EnvironmentObject private var state: AppState
    @State private var now = Date()

    private var peerName: String {
        state.callState.peerId.map { state.peerName($0) } ?? "对方"
    }

    var body: some View {
        VStack(spacing: 20) {
            Spacer(minLength: 0)
            if state.callState.video {
                videoArea
            } else {
                Image(systemName: "phone")
                    .font(.system(size: 44))
                    .foregroundStyle(.primary)
            }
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
                if let note = state.callMediaNote,
                   state.callState.state == "active" {
                    Text(note)
                        .font(.caption)
                        .foregroundStyle(.orange)
                        .multilineTextAlignment(.center)
                }
            }
            Spacer(minLength: 0)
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

    /// 视频区：对端帧全幅 + 本地预览右下小窗。
    /// 无帧时按阶段如实标注，不放假画面。
    @ViewBuilder
    private var videoArea: some View {
        ZStack(alignment: .bottomTrailing) {
            RoundedRectangle(cornerRadius: 16)
                .fill(Color.black.opacity(0.85))
            if let image = state.callRemoteVideoImage {
                Image(decorative: image, scale: 1)
                    .resizable()
                    .scaledToFit()
                    .clipShape(RoundedRectangle(cornerRadius: 16))
            } else {
                Text(videoPlaceholder)
                    .font(.footnote)
                    .foregroundStyle(.white.opacity(0.85))
                    .multilineTextAlignment(.center)
                    .padding()
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
            }
            if state.callCameraOn,
               let local = state.callLocalVideoImage {
                Image(decorative: local, scale: 1)
                    .resizable()
                    .scaledToFill()
                    .frame(width: 96, height: 128)
                    .clipShape(RoundedRectangle(cornerRadius: 10))
                    .overlay {
                        RoundedRectangle(cornerRadius: 10)
                            .strokeBorder(
                                Color.white.opacity(0.5), lineWidth: 1)
                    }
                    .padding(10)
            }
        }
        .frame(maxWidth: .infinity)
        .frame(height: 300)
    }

    private var videoPlaceholder: String {
        switch state.callState.state {
        case "active":
            return state.callMediaNote
                ?? "已接通，等待对方视频帧…（对方关摄像头时只有声音）"
        case "connecting":
            return "连接中…"
        case "incoming":
            return "接听后显示对方画面"
        default:
            return "等待对方接听…"
        }
    }

    private var statusText: String {
        switch state.callState.state {
        case "outgoing":
            return state.callState.video
                ? "正在发起视频通话…对方响铃中"
                : "正在呼叫…对方响铃中"
        case "connecting":
            return "对方已接听，连接中…"
        case "incoming":
            return state.callState.video ? "邀请你视频通话" : "邀请你语音通话"
        case "active":
            if let started = state.callState.startedAtMs {
                let seconds = max(
                    0, Int(now.timeIntervalSince1970) - Int(started / 1000))
                return String(
                    format: "已接通 %d:%02d", seconds / 60, seconds % 60)
            }
            return "已接通"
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
            HStack(spacing: 24) {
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
                    ) { state.setCallSpeaker(!state.callSpeaker) }
                    if state.callState.video {
                        toggleButton(
                            state.callCameraOn ? "关摄像头" : "开摄像头",
                            state.callCameraOn ? "video.fill" : "video.slash.fill",
                            isOn: !state.callCameraOn
                        ) { Task { await state.setCallCameraOn(!state.callCameraOn) } }
                    }
                }
                callButton(
                    ["outgoing", "connecting"].contains(state.callState.state)
                        ? "取消" : "挂断",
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

/// 远控画面区（主控）：WebRTC H264 硬解最新帧
/// （AppState.remoteFrameImage）+ 操作映射。
/// - 无帧时如实标注等待原因，不放假画面。
/// - 点按/拖拽按模式发 pointerDown/Move/Up 或
///   annotation，坐标按画面实际显示矩形（letterbox
///   校正）归一化，走 remote.sendInput 真 facade。
/// - 键盘区由 showKeyboard 控制（工具栏键盘按钮展开），
///   特殊键一行横滚，不竖排挤压画面。
struct RemoteFrameView: View {
    @EnvironmentObject private var state: AppState
    @Binding var showKeyboard: Bool
    @Binding var showControls: Bool
    let pickFile: () -> Void
    @Environment(\.scenePhase) private var phase
    @State private var pad = false
    @State private var scrolling = false
    @State private var dragOrigin: CGPoint?
    @State private var padStarted = Date()
    @State private var scrolled = 0
    @AppStorage("remote.pointerSpeed") private var speed = 1.0
    @AppStorage("remote.showCursor") private var showCursor = true
    @AppStorage("remote.cursorSize") private var cursorSize = 14.0
    @AppStorage("remote.qualityHeight") private var qualityHeight = 1080
    @AppStorage("remote.qualityFps") private var qualityFps = 30
    private var mouseMode: Bool { canControl && !androidHost && !zoomMode && !annotationMode && pad }
    private var canControl: Bool { state.remoteState.grantedInput == true }
    @State private var annotationMode = false
    @State private var keyboardText = ""
    @FocusState private var typingText: Bool
    #if os(iOS)
    @Environment(\.verticalSizeClass) private var verticalClass
    #endif
    private var compactKeyboard: Bool {
        #if os(iOS)
        return showKeyboard && typingText && verticalClass == .compact
        #else
        return false
        #endif
    }
    @State private var lastDragSent = Date.distantPast
    /// 本次拖拽是否已发 pointerDown。不能用
    /// translation == .zero 判首帧：DragGesture 首个
    /// onChanged 的 translation 通常已非零，旧判据下
    /// Down 从未发出、只有 Move/Up，对方（Windows）
    /// 收到无按下的移动/抬起等于没点（主控点不动）。
    @State private var dragPointerDown = false
    /// 最近一次 Down/Move 的归一化坐标：切模式/界面
    /// 消失时补发 Up 用，避免对方鼠标卡在按下状态。
    @State private var lastPointerPoint = (x: 0.5, y: 0.5)
    /// 画面缩放/平移：仅在缩放模式处理捏合，
    /// 「缩放」模式单指拖动平移，双击复位。默认完整
    /// 适配不裁切（scaledToFit letterbox）。
    @State private var zoom: CGFloat = 1
    @State private var pan: CGSize = .zero
    @State private var panStart: CGSize = .zero
    @State private var zoomMode = false

    var body: some View {
        // 悬浮层工具栏:叠在画面上,不挤占/缩放远控画面;
        // 收起后只剩右下小药丸,画面全屏可见。
        ZStack(alignment: .bottom) {
            frameArea
            VStack(spacing: 6) {
                if state.remoteFrameImage != nil, let note = state.remoteFrameNote {
                    Text(note).font(.caption).foregroundStyle(.orange).lineLimit(1)
                        .padding(.horizontal, 10).padding(.vertical, 4)
                        .background(.black.opacity(0.55), in: Capsule())
                }
                if showControls {
                    if showKeyboard && canControl && state.remoteFrameImage != nil { keyboardSection }
                    if !compactKeyboard { controlStrip }
                } else {
                    HStack { Spacer()
                        Button { showControls = true } label: {
                            Label("工具", systemImage: "chevron.up").font(.caption)
                                .padding(.horizontal, 12).padding(.vertical, 7)
                                .background(.black.opacity(0.55), in: Capsule())
                        }.tint(.white)
                    }
                }
            }
            .padding(8)
        }
        .onAppear {
            if !canControl { zoomMode = true }
            #if os(iOS)
            pad = canControl && !androidHost
            #endif
        }
        .onChange(of: phase) { _, value in if value != .active { releasePointerIfNeeded() } }
        .onChange(of: canControl) { _, allowed in
            releasePointerIfNeeded()
            if !allowed { showKeyboard = false; zoomMode = true }
        }
        .onChange(of: state.remoteFrameImage == nil) { _, empty in if empty { releasePointerIfNeeded() } }
        .onDisappear { releasePointerIfNeeded() }
    }

    private var controlStrip: some View {
        HStack(spacing: 6) {
            Menu {
                if canControl {
                    Button("直接触控") { modeSelection.wrappedValue = 0 }
                    if !androidHost {
                        Button("鼠标指针") { modeSelection.wrappedValue = 3 }
                        Button("滚动页面") { modeSelection.wrappedValue = 4 }
                        Picker("指针速度", selection: $speed) {
                            Text("慢").tag(0.6)
                            Text("标准").tag(1.0)
                            Text("快").tag(1.7)
                        }
                        Toggle("显示指针", isOn: $showCursor)
                        Picker("指针大小", selection: $cursorSize) {
                            Text("小").tag(14.0)
                            Text("中").tag(18.0)
                            Text("大").tag(24.0)
                        }
                    }
                }
                if state.remoteState.grantedAnnotation == true {
                    Button("标注") { modeSelection.wrappedValue = 1 }
                }
                Button("缩放和平移") { modeSelection.wrappedValue = 2 }
                qualityMenuItems
                #if os(iOS)
                Button("横竖屏切换") { rotateScene() }
                #endif
                if state.remoteState.grantedClipboard == true {
                    Button("发送剪贴板") { Task { await state.sendRemoteClipboard() } }
                }
                if state.remoteState.grantedFile == true {
                    Button("发送文件", action: pickFile)
                }
            } label: {
                Label(zoomMode ? "缩放" : annotationMode ? "标注" : scrolling ? "滚动" : mouseMode ? "指针" : "触控",
                      systemImage: "slider.horizontal.3")
                    .fixedSize()
            }
            ScrollView(.horizontal, showsIndicators: false) {
                HStack(spacing: 6) {
                    if zoomMode {
                        keyButton("−") { applyZoom(zoom / 1.25) }
                        keyButton("适应") { resetZoom() }
                        keyButton("＋") { applyZoom(zoom * 1.25) }
                    } else if canControl && !annotationMode && !androidHost {
                        if mouseMode && !scrolling {
                            keyButton("左键") { click(1) }
                            keyButton("右键") { click(2) }
                            keyButton(dragPointerDown ? "松开" : "拖拽") {
                                if dragPointerDown { releasePointerIfNeeded() }
                                else {
                                    dragPointerDown = true
                                    state.enqueueRemoteInput(event: pointerEvent("pointerDown", x: lastPointerPoint.x, y: lastPointerPoint.y, button: 1))
                                }
                            }
                            keyButton("双击") { click(1); click(1) }
                        } else if !scrolling {
                            keyButton("右键") { click(2) }
                        }
                        keyButton("上滚") { sendWheel(deltaY: 3) }
                        keyButton("下滚") { sendWheel(deltaY: -3) }
                    } else if androidHost && canControl && !annotationMode {
                        keyButton("返回") { sendSpecialKey("Escape") }
                        keyButton("主页") { sendSpecialKey("Home") }
                        keyButton("最近任务") { sendSpecialKey("Recent") }
                    }
                }
            }
            .disabled(state.remoteFrameImage == nil)
            if canControl {
                Button { releasePointerIfNeeded(); showKeyboard.toggle() } label: {
                    Image(systemName: showKeyboard ? "keyboard.chevron.compact.down" : "keyboard")
                        .frame(width: 40, height: 44)
                }.accessibilityLabel("键盘").disabled(state.remoteFrameImage == nil)
            }
            Button {
                releasePointerIfNeeded()
                showKeyboard = false
                showControls = false
            } label: {
                Image(systemName: "chevron.down").frame(width: 36, height: 44)
            }.accessibilityLabel("隐藏工具")
        }
        .font(.subheadline)
        .tint(.white)
        .padding(.horizontal, 8)
        .frame(height: 48)
        .background(Color.white.opacity(0.10), in: RoundedRectangle(cornerRadius: 14))
    }

    #if os(iOS)
    private func rotateScene() {
        releasePointerIfNeeded()
        guard let scene = UIApplication.shared.connectedScenes.compactMap({ $0 as? UIWindowScene })
            .first(where: { $0.activationState == .foregroundActive }) else { return }
        let landscape = scene.interfaceOrientation.isLandscape
        scene.requestGeometryUpdate(.iOS(interfaceOrientations: landscape ? .portrait : .landscape)) { _ in
            Task { @MainActor in state.showNotice("当前窗口无法旋转，请检查方向锁定") }
        }
    }
    #endif

    private var androidHost: Bool {
        state.peers.first(where: { $0.deviceId == state.remoteState.peerId })?.platform?.lowercased() == "android"
    }

    @State private var pinchStart: CGFloat?
    private func applyZoom(_ factor: CGFloat) {
        if factor <= 1 { pan = .zero; panStart = .zero }
        zoom = max(1, min(5, factor))
    }

    private var modeSelection: Binding<Int> {
        Binding(
            get: { zoomMode ? 2 : annotationMode ? 1 : scrolling ? 4 : pad ? 3 : 0 },
            set: { value in
                // 按下未抬就切走操作模式：先补 Up，
                // 否则对方鼠标卡按下、下一拖也丢 Down。
                releasePointerIfNeeded()
                pad = value == 3 || value == 4
                scrolling = value == 4
                zoomMode = value == 2
                annotationMode = value == 1
            })
    }

    private func releasePointerIfNeeded() {
        dragOrigin = nil
        guard dragPointerDown else { return }
        dragPointerDown = false
        state.enqueueRemoteInput(event: pointerEvent(
            "pointerUp",
            x: lastPointerPoint.x, y: lastPointerPoint.y,
            button: 1))
        state.enqueueRemoteInputFlush()
    }

    private func resetZoom() {
        withAnimation(.easeOut(duration: 0.2)) {
            zoom = 1
            pan = .zero
            panStart = .zero
        }
    }

    @ViewBuilder
    private var keyboardSection: some View {
        HStack(spacing: 8) {
            TextField("发送到远端输入框", text: $keyboardText)
                .textFieldStyle(.roundedBorder)
                .onSubmit { sendKeyboardText() }
                .focused($typingText)
            if compactKeyboard {
                Button("收起") { typingText = false; showKeyboard = false }
            }
            Button("发送") { sendKeyboardText() }
                .disabled(keyboardText.isEmpty)
        }
        if !compactKeyboard {
            // 特殊键一行横滚：窄屏/竖屏也不挤成竖排。
            ScrollView(.horizontal, showsIndicators: false) {
                HStack(spacing: 8) {
                    if !androidHost {
                        keyButton("复制") { shortcut(67) }
                        keyButton("粘贴") { shortcut(86) }
                        keyButton("全选") { shortcut(65) }
                        keyButton("撤销") { shortcut(90) }
                        keyButton("切换窗口") { shortcut(0x01000001, cycle: true) }
                        keyButton("Win") { sendSpecialKey("Meta") }
                        keyButton("Alt+Tab") { comboKey(0x01000023, 0x01000001) }
                        keyButton("任务管理器") { comboKey(0x01000021, 0x01000020, 0x01000007) }
                    }
                    ForEach(androidHost ? ["Escape"] :
                            ["Return", "Tab", "Escape", "Backspace", "Up", "Down", "Left", "Right"],
                            id: \.self) { key in
                        keyButton(androidHost ? "返回" : key) { sendSpecialKey(key) }
                    }
                }
                .padding(.vertical, 2)
            }
        }
    }

    private func keyButton(
        _ title: String, action: @escaping () -> Void
    ) -> some View {
        Button(title, action: action)
            .buttonStyle(.bordered)
            .font(.caption)
            .fixedSize()
    }

    @ViewBuilder
    private var frameArea: some View {
        GeometryReader { geometry in
            let viewport = RemoteViewport(
                bounds: geometry.size,
                image: state.remoteFrameImage.map { CGSize(width: $0.width, height: $0.height) } ?? .zero,
                zoom: zoom)
            ZStack {
                RoundedRectangle(cornerRadius: 12)
                    .fill(Color.black.opacity(0.88))
                if let image = state.remoteFrameImage {
                    Image(decorative: image, scale: 1)
                        .resizable()
                        .frame(width: viewport.fitted.width, height: viewport.fitted.height)
                        .scaleEffect(viewport.zoom)
                        .offset(viewport.clamped(pan))
                } else {
                    Text(state.remoteFrameNote
                        ?? "正在等待对方共享屏幕…")
                        .font(.footnote)
                        .foregroundStyle(.white.opacity(0.85))
                        .multilineTextAlignment(.center)
                        .padding()
                }
            }
            .overlay(alignment: .topLeading) {
                if mouseMode && showCursor && state.remoteFrameImage != nil {
                    let offset = viewport.clamped(pan)
                    Image(systemName: "cursorarrow")
                        .font(.system(size: CGFloat(cursorSize), weight: .semibold))
                        .foregroundStyle(dragPointerDown ? Color.orange : Color.white)
                        .shadow(color: .black, radius: 1)
                        .offset(x: viewport.bounds.width / 2 + offset.width + CGFloat(lastPointerPoint.x - 0.5) * viewport.fitted.width * zoom - 2,
                                y: viewport.bounds.height / 2 + offset.height + CGFloat(lastPointerPoint.y - 0.5) * viewport.fitted.height * zoom - 2)
                        .allowsHitTesting(false)
                }
            }
            .contentShape(Rectangle())
            #if os(macOS)
            .onContinuousHover { phase in
                guard canControl, !zoomMode, !annotationMode, !pad, !dragPointerDown,
                      case .active(let point) = phase, let p = viewport.normalized(point, pan: pan) else { return }
                movePointer(Double(p.x), Double(p.y))
            }
            #endif
            .gesture(
                DragGesture(minimumDistance: 0)
                    .onChanged { value in
                        if zoomMode {
                            guard zoom > 1 else { return }
                            pan = viewport.clamped(CGSize(
                                width: panStart.width + value.translation.width,
                                height: panStart.height + value.translation.height))
                        } else {
                            handleDrag(value, in: viewport, ended: false)
                        }
                    }
                    .onEnded { value in
                        if zoomMode {
                            panStart = pan
                        } else {
                            handleDrag(value, in: viewport, ended: true)
                        }
                    })
            .simultaneousGesture(
                MagnificationGesture()
                    .onChanged { value in
                        guard zoomMode else { return }
                        if pinchStart == nil { pinchStart = zoom }
                        applyZoom((pinchStart ?? 1) * value)
                    }
                    .onEnded { _ in pinchStart = nil })
            .onTapGesture(count: 2) { if zoomMode { resetZoom() } }
            #if os(iOS)
            .overlay {
                if mouseMode && viewport.fitted.width > 0 && viewport.fitted.height > 0 {
                    RemoteTrackpad(move: { delta in
                        movePointer(lastPointerPoint.x + Double(delta.x / (viewport.fitted.width * zoom)) * speed,
                                    lastPointerPoint.y + Double(delta.y / (viewport.fitted.height * zoom)) * speed)
                    }, wheel: { sendWheel(deltaY: $0) }, tap: { button in
                        if !dragPointerDown && !scrolling { click(button) }
                    }, finish: { state.enqueueRemoteInputFlush() }, scrollOnly: scrolling)
                }
            }
            #elseif os(macOS)
            .overlay {
                if canControl && !androidHost && !pad && !annotationMode && !zoomMode {
                    DesktopMouseExtras { point, steps in
                        guard let p = viewport.normalized(point, pan: pan) else { return }
                        lastPointerPoint = (Double(p.x), Double(p.y))
                        if let steps { sendWheel(deltaY: steps) } else { click(2) }
                    }
                }
            }
            #endif
            .onChange(of: viewport) { previous, current in
                if previous.fitted != current.fitted || previous.bounds != current.bounds {
                    releasePointerIfNeeded()
                }
                pan = current.clamped(pan)
                panStart = pan
            }
            .clipShape(RoundedRectangle(cornerRadius: 12))
        }
        .frame(minHeight: 1, maxHeight: .infinity)
    }

    /// button 用 Qt::MouseButton 数字（1 左 / 2 右 /
    /// 4 中），与 Qt/Android 发送端一致：接收端
    /// toInt(1) 读数字，字符串 "right" 解析失败兜底
    /// 成左键，右键永远点成左键。
    private func pointerEvent(
        _ kind: String, x: Double, y: Double, button: Int
    ) -> [String: JSONValue] {
        [
            "kind": .string(kind),
            "x": .number(x),
            "y": .number(y),
            "button": .number(Double(button)),
        ]
    }

    private func handleDrag(
        _ value: DragGesture.Value, in viewport: RemoteViewport, ended: Bool
    ) {
        if mouseMode {
            #if os(macOS)
            handlePad(value, in: viewport, ended: ended)
            #endif
            return
        }
        guard canControl || annotationMode,
              let origin = viewport.normalized(value.startLocation, pan: pan),
              let location = viewport.normalized(value.location, pan: pan, continuing: dragPointerDown) else {
            if ended { releasePointerIfNeeded() }
            return
        }
        let start = (x: Double(origin.x), y: Double(origin.y))
        let current = (x: Double(location.x), y: Double(location.y))
        if annotationMode {
            guard ended else { return }
            state.enqueueRemoteInput(event: [
                "kind": .string("annotation"),
                "annotationKind": .string("drawPoint"),
                "x": .number(current.x),
                "y": .number(current.y),
            ])
            return
        }
        if ended {
            // tap 可能只有 onEnded、没有 onChanged：
            // 没发过 Down 就先补 Down 再 Up，保证对方
            // 收到完整一次点击，而不是孤零零的 Up。
            if !dragPointerDown {
                state.enqueueRemoteInput(event: pointerEvent(
                    "pointerDown", x: start.x, y: start.y, button: 1))
            }
            dragPointerDown = false
            lastPointerPoint = current
            state.enqueueRemoteInput(event: pointerEvent(
                "pointerUp", x: current.x, y: current.y, button: 1))
            state.enqueueRemoteInputFlush()
            return
        }
        // 首个 onChanged 无条件先发 Down（落点用
        // startLocation），之后才轮到节流的 Move；
        // Down 不受节流窗口影响、永不被吞。
        if !dragPointerDown {
            dragPointerDown = true
            lastPointerPoint = start
            lastDragSent = Date()
            state.enqueueRemoteInput(event: pointerEvent(
                "pointerDown", x: start.x, y: start.y, button: 1))
            return
        }
        let now = Date()
        guard now.timeIntervalSince(lastDragSent) > 0.05 else {
            return
        }
        lastDragSent = now
        lastPointerPoint = current
        state.enqueueRemoteInput(event: pointerEvent(
            "pointerMove", x: current.x, y: current.y, button: 1))
    }

    private func movePointer(_ x: Double, _ y: Double) {
        lastPointerPoint = (min(1, max(0, x)), min(1, max(0, y)))
        state.enqueueRemoteInput(event: pointerEvent("pointerMove", x: lastPointerPoint.x, y: lastPointerPoint.y, button: dragPointerDown ? 1 : 0))
    }

    #if os(macOS)
    private func handlePad(_ value: DragGesture.Value, in viewport: RemoteViewport, ended: Bool) {
        guard viewport.fitted.width > 0, viewport.fitted.height > 0 else { return }
        if dragOrigin == nil {
            dragOrigin = CGPoint(x: lastPointerPoint.x, y: lastPointerPoint.y)
            padStarted = value.time
            scrolled = 0
        }
        guard let start = dragOrigin else { return }
        let delta = value.translation
        if scrolling {
            let step = Int(delta.height / 18)
            if step != scrolled {
                sendWheel(deltaY: min(8, max(-8, step - scrolled)))
                scrolled = step
            }
        } else if hypot(delta.width, delta.height) > 4 {
            if ended || value.time.timeIntervalSince(lastDragSent) >= 0.016 {
                lastDragSent = value.time
                movePointer(Double(start.x) + Double(delta.width / (viewport.fitted.width * zoom)) * speed,
                            Double(start.y) + Double(delta.height / (viewport.fitted.height * zoom)) * speed)
            }
        } else if ended && !dragPointerDown && lastDragSent < padStarted {
            click(value.time.timeIntervalSince(padStarted) > 0.45 ? 2 : 1)
        }
        if ended { dragOrigin = nil; state.enqueueRemoteInputFlush() }
    }

    #endif

    @ViewBuilder private var qualityMenuItems: some View {
        Picker("画质", selection: $qualityHeight) {
            Text("480p").tag(480)
            Text("720p").tag(720)
            Text("1080p").tag(1080)
            Text("1440p").tag(1440)
        }
        .onChange(of: qualityHeight) { _, height in
            requestQuality(width: height * 16 / 9, height: height, fps: qualityFps)
        }
        Picker("帧率", selection: $qualityFps) {
            Text("15fps").tag(15)
            Text("30fps").tag(30)
            Text("60fps").tag(60)
        }
        .onChange(of: qualityFps) { _, fps in
            requestQuality(width: qualityHeight * 16 / 9, height: qualityHeight, fps: fps)
        }
        ForEach(0..<4, id: \.self) { index in
            Button("显示器 \(index + 1)") {
                state.enqueueRemoteInput(event: ["kind": .string("displaySelect"), "index": .number(Double(index))])
                state.enqueueRemoteInputFlush()
            }
        }
    }

    private func requestQuality(width: Int, height: Int, fps: Int) {
        qualityHeight = height; qualityFps = fps
        state.enqueueRemoteInput(event: [
            "kind": .string("mediaQuality"),
            "width": .number(Double(width)),
            "height": .number(Double(height)),
            "fps": .number(Double(fps)),
        ])
        state.enqueueRemoteInputFlush()
    }

    private func comboKey(_ keys: Int...) {
        for key in keys { state.enqueueRemoteInput(event: ["kind": .string("keyDown"), "key": .number(Double(key))]) }
        for key in keys.reversed() { state.enqueueRemoteInput(event: ["kind": .string("keyUp"), "key": .number(Double(key))]) }
        state.enqueueRemoteInputFlush()
    }

    private func click(_ button: Int) {
        releasePointerIfNeeded()
        for kind in ["pointerDown", "pointerUp"] {
            state.enqueueRemoteInput(event: pointerEvent(kind, x: lastPointerPoint.x, y: lastPointerPoint.y, button: button))
        }
        state.enqueueRemoteInputFlush()
    }

    /// 特殊键发 Qt::Key 数字码（与 Qt 发送端 e->key()
    /// 一致）：接收端 toInt() 读数字映射 VK，字符串
    /// "Return" 解析成 0、无映射被丢弃。码值对照
    /// Qt input_inject 的 qtKeyToVk 表。
    private static let specialKeyCodes: [String: Int] = [
        "Home": 0x01000010, "Recent": 0x01000001,
        "Escape": 0x01000000,
        "Tab": 0x01000001,
        "Backspace": 0x01000003,
        "Return": 0x01000004,
        "Left": 0x01000012,
        "Up": 0x01000013,
        "Right": 0x01000014,
        "Down": 0x01000015,
    ]

    private func shortcut(_ key: Int, cycle: Bool = false) {
        let platform = state.peers.first { $0.deviceId == state.remoteState.peerId }?.platform?.lowercased()
        let mac = platform == "macos" || platform == "darwin"
        let modifier = mac ? 0x01000022 : cycle ? 0x01000023 : 0x01000021
        for code in [modifier, key] {
            state.enqueueRemoteInput(event: ["kind": .string("keyDown"), "key": .number(Double(code))])
        }
        for code in [key, modifier] {
            state.enqueueRemoteInput(event: ["kind": .string("keyUp"), "key": .number(Double(code))])
        }
        state.enqueueRemoteInputFlush()
    }

    private func sendSpecialKey(_ key: String) {
        guard let code = Self.specialKeyCodes[key] else { return }
        state.enqueueRemoteInput(event: [
            "kind": .string("keyDown"),
            "key": .number(Double(code)),
        ])
        state.enqueueRemoteInput(event: [
            "kind": .string("keyUp"),
            "key": .number(Double(code)),
        ])
        state.enqueueRemoteInputFlush()
    }

    private func sendWheel(deltaY: Int) {
        state.enqueueRemoteInput(event: [
            "kind": .string("wheel"),
            "x": .number(lastPointerPoint.x), "y": .number(lastPointerPoint.y),
            "deltaYMilli": .number(Double(deltaY * 1000)),
            "deltaXMilli": .number(0),
        ])
        state.enqueueRemoteInputFlush()
    }

    private func sendKeyboardText() {
        let text = keyboardText
        guard !text.isEmpty else { return }
        keyboardText = ""
        state.enqueueRemoteInput(event: [
            "kind": .string("textInput"),
            "text": .string(text),
        ])
        state.enqueueRemoteInputFlush()
    }
}

#if os(iOS)
/// Keep the finger count for the whole gesture. Lifting the second finger
/// must never turn a scroll into a left click.
private struct RemoteTrackpad: UIViewRepresentable {
    var move: (CGPoint) -> Void
    var wheel: (Int) -> Void
    var tap: (Int) -> Void
    var finish: () -> Void
    var scrollOnly: Bool

    func makeUIView(context: Context) -> Pad {
        let pad = Pad()
        pad.isMultipleTouchEnabled = true
        pad.backgroundColor = .clear
        return pad
    }

    func updateUIView(_ view: Pad, context: Context) { view.actions = self }

    final class Pad: UIView {
        var actions: RemoteTrackpad?
        private var primary: UITouch?
        private var start = CGPoint.zero
        private var previous = CGPoint.zero
        private var began: TimeInterval = 0
        private var lastSent: TimeInterval = 0
        private var multiple = false
        private var moved = false
        private var remainder: CGFloat = 0

        override func touchesBegan(_ touches: Set<UITouch>, with event: UIEvent?) {
            if primary != nil { multiple = true; return }
            guard let touch = touches.first else { return }
            primary = touch
            start = touch.location(in: self)
            previous = start
            began = touch.timestamp
            lastSent = 0
            moved = false
            multiple = touches.count > 1
            remainder = 0
        }

        private func update(_ touch: UITouch, final: Bool) {
            guard let actions else { return }
            let p = touch.location(in: self)
            if !moved && hypot(p.x - start.x, p.y - start.y) <= 4 { return }
            moved = true
            if !final && touch.timestamp - lastSent < 0.016 { return }
            let d = CGPoint(x: p.x - previous.x, y: p.y - previous.y)
            previous = p
            lastSent = touch.timestamp
            if multiple || actions.scrollOnly {
                remainder += d.y
                let steps = Int(remainder / 18)
                remainder -= CGFloat(steps * 18)
                if steps != 0 { actions.wheel(max(-8, min(8, steps))) }
            } else if d != .zero {
                actions.move(d)
            }
        }

        override func touchesMoved(_ touches: Set<UITouch>, with event: UIEvent?) {
            if let primary, touches.contains(primary) { update(primary, final: false) }
        }

        override func touchesEnded(_ touches: Set<UITouch>, with event: UIEvent?) {
            guard let touch = primary, touches.contains(touch) else { return }
            update(touch, final: true)
            if moved { actions?.finish() }
            if !moved { actions?.tap(multiple || touch.timestamp - began >= 0.45 ? 2 : 1) }
            primary = nil
        }

        override func touchesCancelled(_ touches: Set<UITouch>, with event: UIEvent?) {
            primary = nil
        }
    }
}
#endif

#if os(macOS)
/// Let SwiftUI keep left-button dragging and hover. Handle secondary clicks
/// and wheel events only inside the remote canvas.
private struct DesktopMouseExtras: NSViewRepresentable {
    let send: (CGPoint, Int?) -> Void

    func makeNSView(context: Context) -> Surface { Surface(frame: .zero) }
    func updateNSView(_ view: Surface, context: Context) { view.send = send }

    final class Surface: NSView {
        var send: ((CGPoint, Int?) -> Void)?
        private var remainder: CGFloat = 0
        override var isFlipped: Bool { true }
        override func hitTest(_ point: NSPoint) -> NSView? {
            switch NSApp.currentEvent?.type {
            case .rightMouseDown, .scrollWheel: return super.hitTest(point)
            default: return nil
            }
        }
        override func rightMouseDown(with event: NSEvent) {
            send?(convert(event.locationInWindow, from: nil), nil)
        }
        override func scrollWheel(with event: NSEvent) {
            remainder += event.scrollingDeltaY / (event.hasPreciseScrollingDeltas ? 18 : 1)
            let steps = Int(remainder)
            guard steps != 0 else { return }
            remainder -= CGFloat(steps)
            send?(convert(event.locationInWindow, from: nil), min(8, max(-8, steps)))
        }
    }
}
#endif

/// 被控邀请弹窗（全局，任意页面）：接受前勾选权限
/// （操作/剪贴板/文件），拒绝直接回绝。iOS 系统禁止
/// 注入触控，操作项如实禁用标注「只能看屏指导」。
struct RemoteInviteView: View {
    @EnvironmentObject private var state: AppState
    let incoming: RemoteIncoming
    let isPublic: Bool
    @State private var responding = false
    @State private var grant = RemotePermissions(input: false, clipboard: false, file: false)
    @State private var now = Date()

    private var remaining: Int? {
        incoming.deadlineMs.map { max(0, Int(ceil(Double($0) / 1000 - now.timeIntervalSince1970))) }
    }

    private var hasOptionalPermissions: Bool {
        #if os(macOS)
        if incoming.requested?.input == true { return true }
        #endif
        return isPublic || incoming.requested?.clipboard == true || incoming.requested?.file == true
    }

    private var canShare: Bool {
        #if os(macOS)
        if !isPublic && !state.screenAllowed { return false }
        #endif
        return !responding && remaining != 0
    }

    var body: some View {
        VStack(spacing: 14) {
            HStack {
                Text(isPublic ? "临时协助" : "共享你的屏幕？").font(.title2.bold())
                Spacer()
                if let remaining {
                    Text("\(remaining) 秒").monospacedDigit().foregroundStyle(.secondary)
                }
            }
            ScrollView {
                VStack(alignment: .leading, spacing: 14) {
                    Text(incoming.peerName).font(.headline)
                    if !incoming.safetyCode.isEmpty {
                        LabeledContent("核对安全码") {
                            Text(incoming.safetyCode).font(.title3.monospacedDigit().bold())
                        }
                        .padding(12)
                        .background(Color.secondary.opacity(0.09), in: RoundedRectangle(cornerRadius: 12))
                    }
                    if !incoming.reason.isEmpty {
                        Text(incoming.reason).font(.callout).foregroundStyle(.secondary).lineLimit(3)
                    }
                    if isPublic {
                        Text("临时连接目前不支持传输画面。").foregroundStyle(.secondary)
                    } else {
                        #if os(macOS)
                        MacPermissionPanel()
                        #else
                        Text("iOS 仅共享应用内画面。请在系统弹窗中确认录制。")
                            .font(.footnote).foregroundStyle(.secondary)
                        #endif
                    }
                    Divider()
                    if !isPublic, let requested = incoming.requested {
                        let allowed = availableRequest(requested)
                        if allowed.input != grant.input || allowed.clipboard != grant.clipboard || allowed.file != grant.file {
                            Button("按申请允许 · " + ["屏幕", allowed.input ? "操作" : "",
                                allowed.clipboard ? "剪贴板" : "", allowed.file ? "文件" : ""]
                                .filter { !$0.isEmpty }.joined(separator: "、")) {
                                respond(accept: true, selected: allowed)
                            }.disabled(!canShare)
                        }
                    }
                    Text(hasOptionalPermissions ? "本次允许对方" : "仅查看屏幕")
                        .font(.subheadline.bold())
                    #if os(macOS)
                    if incoming.requested?.input == true || isPublic {
                        Toggle("操作鼠标和键盘", isOn: $grant.input)
                            .disabled(!state.inputAllowed)
                    }
                    #endif
                    if incoming.requested?.clipboard == true || isPublic {
                        Toggle("共享剪贴板", isOn: $grant.clipboard)
                    }
                    if incoming.requested?.file == true || isPublic {
                        Toggle("传输文件", isOn: $grant.file)
                    }
                    Text(hasOptionalPermissions ? "可随时断开，本次选择不会修改默认权限。" : "对方无法操作设备、读取剪贴板或传输文件。")
                        .font(.caption).foregroundStyle(.secondary)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
            }
            HStack(spacing: 12) {
                Button(role: .destructive) { respond(accept: false) } label: {
                    Text("拒绝").frame(maxWidth: .infinity)
                }
                .buttonStyle(.bordered)
                .disabled(responding)
                Button { respond(accept: true) } label: {
                    Text(responding ? "处理中…" : (remaining == 0 ? "已过期" : isPublic ? "允许连接" :
                        (grant.input ? "允许操作" : "共享屏幕"))).frame(maxWidth: .infinity)
                }
                .buttonStyle(.borderedProminent)
                .disabled(!canShare)
            }
            .controlSize(.large)
        }
        .padding(22)
        .task(id: incoming.id) {
            #if os(macOS)
            state.checkMacPermissions()
            grant.input = !isPublic && state.inputAllowed && state.permInput && incoming.requested?.input == true
            #endif
            grant.clipboard = !isPublic && state.permClipboard && incoming.requested?.clipboard == true
            grant.file = !isPublic && state.permFile && incoming.requested?.file == true
            while !Task.isCancelled, remaining != nil, remaining != 0 {
                try? await Task.sleep(nanoseconds: 500_000_000)
                now = Date()
            }
        }
    }

    private func availableRequest(_ requested: RemotePermissions) -> RemotePermissions {
        var result = requested
        #if os(macOS)
        result.input = result.input && state.inputAllowed
        #else
        result.input = false
        #endif
        return result
    }

    private func respond(accept: Bool, selected: RemotePermissions? = nil) {
        responding = true
        Task {
            if isPublic {
                await state.publicRespond(accept: accept, permissions: grant)
            } else {
                await state.remoteRespond(incoming, accept: accept, permissions: selected ?? grant)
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
            Button("稍后在设备页处理") {
                state.pairAlert = nil
            }
            .font(.footnote)
        }
        .padding(24)
    }
}

/// 独立远控界面（iOS 全屏 cover / macOS sheet，任意
/// 页面可达），主控/被控严格分开，不混排重复区：
/// - 主控：只有画面（全屏优先，横屏自然撑满）+ 可收起
///   操作工具栏（画质/帧率/剪贴板/文件/键盘/断开）。
/// - 被控：只有状态 + 本次权限开关 + 断开。
/// - 等待授权：只有等待状态 + 取消。
/// 全状态自带不透明背景（主控黑、其余系统背景）：
/// iOS 26 呈现层默认半透明，无背景时下层设备页/tab
/// 会透出来与工具栏/等待层重叠（界面破碎）。
/// 收起不中断会话，根视图悬浮条可再打开。
struct RemoteSessionView: View {
    @EnvironmentObject private var state: AppState
    @Environment(\.dismiss) private var dismiss
    @Environment(\.colorScheme) private var systemColorScheme
    @State private var now = Date()
    @State private var showingFileImporter = false
    @State private var toolbarExpanded = true
    @State private var keyboardShown = false

    private var isControlling: Bool {
        state.remoteState.state == "active" && state.remoteState.role == "controller"
    }

    private var isHost: Bool {
        state.remoteState.state == "active" && state.remoteState.role != "controller"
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

    /// 全状态不透明背景：主控黑（画面 letterbox 融为
    /// 一体），被控/等待/空状态用系统背景。
    private var sessionBackground: Color {
        if isControlling { return .black }
        #if os(iOS)
        return Color(uiColor: .systemBackground)
        #else
        return Color(nsColor: .windowBackgroundColor)
        #endif
    }

    var body: some View {
        ZStack {
            // 背景铺满含安全区外；内容 GeometryReader
            // 仍在安全区内，工具栏不压 tab/Home 条。
            sessionBackground.ignoresSafeArea()
            GeometryReader { geometry in
                VStack(spacing: geometry.size.height < 440 ? 4 : 10) {
                        if !isControlling || (toolbarExpanded && !keyboardShown) { header }
                        if isControlling {
                            controllingBody
                        } else if isHost {
                            hostBody
                        } else if state.showingTemporarySession {
                            temporaryStatus
                        } else if isWaiting {
                            waitingStatus
                        } else {
                            EmptyStateView(
                                title: "暂无进行中的远控会话",
                                message: "在协助页申请或接受协助后，这里显示画面与控制")
                            Spacer()
                        }
                    }
                .padding(isControlling ? 8 : 16)
            }
        }
        // 主控黑底配深色方案：标题/工具栏/键盘区文字
        // 与材质按深色渲染，不出现黑底黑字。
        .environment(
            \.colorScheme,
            isControlling ? .dark : systemColorScheme)
        // 呈现层本身也设不透明背景（cover/sheet 边缘、
        // 转场期间不透出下层页面）。
        .presentationBackground(sessionBackground)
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

    // MARK: - 主控（画面 + 可收起工具栏）

    private var controllingBody: some View {
        RemoteFrameView(showKeyboard: $keyboardShown, showControls: $toolbarExpanded,
                        pickFile: { showingFileImporter = true })
    }

    private var disconnectButton: some View {
        Button("断开", role: .destructive) {
            Task { await disconnect() }
        }
        .buttonStyle(.bordered)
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
            fpsButton(5)
            fpsButton(10)
            fpsButton(15)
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

    // MARK: - 被控（状态 + 权限 + 断开）

    @ViewBuilder
    private var hostBody: some View {
        ScrollView {
            VStack(spacing: 14) {
                hostStatus
                permissionSection
                #if os(macOS)
                MacPermissionPanel()
                #endif
                HStack {
                    qualityMenu
                    fpsMenu
                }
            }
        }
    }

    /// 被控标题按采集阶段说实话：没真共享时不宣称
    /// 「对方正在查看你的屏幕」。
    private var hostTitle: String {
        switch state.screenCaptureStatus?.phase {
        case .capturing:
            return "对方正在查看你的屏幕"
        case .awaitingAuthorization:
            return "等待你允许录制屏幕"
        case .backgroundPaused:
            return "画面已暂停（App 在后台）"
        case .blocked, .unavailable, .failed:
            return "画面未共享，对方看不到"
        case .idle, nil:
            return "正在准备共享画面…"
        }
    }

    @ViewBuilder
    private var hostStatus: some View {
        VStack(spacing: 10) {
            Image(systemName: state.screenCaptureStatus?.phase == .capturing
                ? "eye" : "eye.slash")
                .font(.system(size: 36))
                .foregroundStyle(.primary)
            Text(hostTitle)
                .font(.headline)
            #if os(iOS)
            Text("iOS 只能看屏指导：对方不能注入触控，可在画面上标注指引。画面仅在 App 内采集，切到后台/锁屏会停帧，回前台自动恢复。你可随时断开")
                .font(.footnote)
                .foregroundStyle(.secondary)
                .multilineTextAlignment(.center)
            #else
            Text(state.remoteState.grantedInput == true
                ? "已授予操作权限：对方可移动鼠标与输入。你可随时断开"
                : "仅查看：对方不能操作你的电脑。你可随时断开")
                .font(.footnote)
                .foregroundStyle(.secondary)
                .multilineTextAlignment(.center)
            #endif
            if let status = state.screenCaptureStatus {
                Text(status.message)
                    .font(.footnote)
                    .foregroundStyle(
                        status.phase == .capturing ? Color.green : Color.orange)
                    .multilineTextAlignment(.center)
                if let guidance = status.guidance {
                    Text(guidance)
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                        .multilineTextAlignment(.center)
                }
                if status.canRetry {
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
                    .controlSize(.large)
                }
                if let rawError = status.rawError {
                    Text("原始错误：\(rawError)")
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                        .multilineTextAlignment(.center)
                        .textSelection(.enabled)
                }
            }
            if state.screenFramesSent > 0 {
                Text("已发送 H264 帧 \(state.screenFramesSent)")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
            if let sendNote = state.screenFrameSendNote {
                Text(sendNote)
                    .font(.footnote)
                    .foregroundStyle(.red)
                    .multilineTextAlignment(.center)
            }
        }
        .frame(maxWidth: .infinity)
        .padding(.vertical, 28)
        .padding(.horizontal, 16)
        .background(
            Color.secondary.opacity(0.08),
            in: RoundedRectangle(cornerRadius: 14))
    }

    @ViewBuilder
    private var permissionSection: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("本次授予权限")
                .font(.subheadline.weight(.semibold))
            if let granted = state.remoteState.grantedInput {
                LabeledContent(
                    "对方操作", value: granted ? "已授予" : "仅查看")
                    .font(.footnote)
            }
            LabeledContent("剪贴板", value: state.remoteState.grantedClipboard == true ? "已允许" : "关闭")
            LabeledContent("文件传输", value: state.remoteState.grantedFile == true ? "已允许" : "关闭")
        }
        .font(.footnote)
        .padding(12)
        .background(Color.secondary.opacity(0.08), in: RoundedRectangle(cornerRadius: 14))
    }

    // MARK: - 等待 / 头部

    @ViewBuilder
    private var temporaryStatus: some View {
        ScrollView {
            VStack(spacing: 12) {
                Image(systemName: "link.circle.fill")
                    .font(.system(size: 44))
                    .foregroundStyle(.teal)
                Text("临时连接已建立").font(.title3.bold())
                Text("此连接不传输屏幕画面。需要看屏或操作时，请断开后在「设备」中配对，再发起远程协助。")
                    .font(.callout)
                    .foregroundStyle(.secondary)
                    .multilineTextAlignment(.center)
            }
            .padding(24)
            .frame(maxWidth: 480)
        }
        .frame(maxWidth: .infinity)
    }

    @ViewBuilder
    private var waitingStatus: some View {
        VStack(spacing: 12) {
            ProgressView()
            Text(state.verifyingAccessKey ? "正在验证预授权密钥" : "已发出协助邀请，等待对方允许")
                .font(.subheadline)
                .multilineTextAlignment(.center)
            if state.remoteState.queuedSignals > 0
                || !state.remoteState.transportRouted {
                Text("中转未连接，正在等待网络恢复。")
                    .font(.footnote)
                    .foregroundStyle(.orange)
                    .multilineTextAlignment(.center)
            } else {
                Text(state.verifyingAccessKey ? "仅在对方已为此设备预授权时直接连接。" : "对方可以在确认时调整权限。")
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
        Spacer()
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
            if isControlling || isHost || state.showingTemporarySession { disconnectButton }
        }
    }

    private var statusText: String {
        if state.showingTemporarySession { return "未共享画面" }
        if isControlling { return state.remoteState.grantedInput == true ? "可操作" : "仅查看" }
        if isHost {
            return state.screenCaptureStatus?.phase == .capturing
                ? "被控中 · 对方正在查看你的屏幕"
                : "被控中 · 画面未共享"
        }
        if isWaiting { return "等待连接授权…" }
        return "未连接"
    }

    private func durationText(since: Date) -> String {
        let seconds = max(0, Int(now.timeIntervalSince(since)))
        return String(format: "%d:%02d", seconds / 60, seconds % 60)
    }

    private func disconnect() async {
        if state.remoteState.state != "idle" {
            await state.remoteEnd()
        } else {
            await state.publicEnd()
        }
        if !state.remoteSessionLive { dismiss() }
    }

    private func handlePickedFile(_ result: Result<[URL], Error>) {
        switch result {
        case .failure(let error):
            state.showNotice(
                "选择文件失败：\(error.localizedDescription)",
                seconds: 6)
        case .success(let urls):
            guard let url = urls.first, state.remoteState.grantedFile == true else { return }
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

#if os(macOS)
struct SharingControls: View {
    @EnvironmentObject private var state: AppState
    @State private var compact = false
    let resize: (Bool) -> Void

    var body: some View {
        let session = state.remoteState
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                Image(systemName: "display").foregroundStyle(.green)
                Text(session.grantedInput == true ? "正在被控" :
                    state.screenCaptureStatus?.phase == .capturing ? "共享中" : "等待共享").bold()
                Text(state.peerName(session.peerId ?? "")).lineLimit(1)
                Spacer()
                Button(compact ? "详情" : "收起") {
                    compact.toggle()
                    resize(compact)
                }
                Button("断开") { Task { await state.remoteEnd() } }
                    .buttonStyle(.borderedProminent).tint(.red)
            }
            if !compact {
                HStack {
                    Text([session.unattended ? "密钥连接" : "本次授权",
                          session.grantedInput == true ? "键鼠" : "仅查看",
                          session.grantedClipboard == true ? "剪贴板" : "",
                          session.grantedFile == true ? "文件" : ""]
                        .filter { !$0.isEmpty }.joined(separator: " · "))
                        .font(.callout).foregroundStyle(.secondary)
                    Spacer()
                    Menu("画质") {
                        ForEach([480, 720, 1080], id: \.self) { height in
                            Button("\(height)p") {
                                Task { await state.applyRemoteMedia(width: height == 480 ? 854 : height * 16 / 9,
                                    height: height, fps: state.remoteMediaFps) }
                            }
                        }
                        Divider()
                        ForEach([5, 10, 15], id: \.self) { fps in
                            Button("\(fps) fps") {
                                Task { await state.applyRemoteMedia(width: state.remoteMediaWidth,
                                    height: state.remoteMediaHeight, fps: fps) }
                            }
                        }
                    }.fixedSize()
                }
            }
        }
        .padding(.horizontal, 14)
        .frame(width: 380, height: compact ? 58 : 104)
        .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 16))
    }
}
#endif
