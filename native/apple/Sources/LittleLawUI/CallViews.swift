import LittleLawCore
import SwiftUI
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
        .frame(height: 260)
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
