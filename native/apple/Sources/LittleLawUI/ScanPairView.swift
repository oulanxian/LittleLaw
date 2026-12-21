import CoreImage
import CoreImage.CIFilterBuiltins
import LittleLawCore
import SwiftUI
#if os(iOS)
import AVFoundation
import UIKit
#elseif os(macOS)
import AppKit
#endif

/// 扫码配对弹层：分段「扫一扫 / 我的二维码」。
/// - 扫一扫：iOS 真相机扫 QR（AVFoundation），LLQ3 分片
///   帧逐帧收集、齐套重组；非分片直接当引导码。
///   macOS 无相机扫码实现，给粘贴引导码入口兜底；
///   双平台都有粘贴入口（对方发来的引导码文本）。
/// - 我的二维码：局域网/远程两种可切换。局域网码
///   （LLT1.，IP:47520+指纹+一次性令牌，2 分钟）同网
///   扫码直连不走中转，单帧展示；远程码（LLB. offer，
///   10 分钟）经中转回传应答，qrSplit 分片轮播。
/// - 扫一扫自动识别两种码（LLT1./LLB. 前缀分流）。
/// - 扫到 offer 入账后若应答未能自动回传，切换展示
///   应答码让对方扫（双向配对兜底，不大片空白）。
struct ScanPairView: View {
    @EnvironmentObject private var state: AppState
    @Environment(\.dismiss) private var dismiss

    enum Segment: String, CaseIterable, Identifiable {
        case scan = "扫一扫"
        case myCode = "我的二维码"
        var id: String { rawValue }
    }

    @State private var segment: Segment
    @State private var pasteText = ""
    @State private var statusText: String?
    @State private var errorText: String?
    @State private var processing = false
    /// LLQ3 分片收集：batch -> 已收 seq 集合与帧原文。
    @State private var collectedFrames: [String] = []
    @State private var collectedSeqs: Set<Int> = []
    @State private var collectedTotal = 0
    @State private var collectedBatch: String?
    /// 应答码展示（扫 offer 后自动回传未确认时）。
    @State private var answerBlob: String?
    /// 我的二维码：局域网（默认，同网直连最快）/远程。
    enum CodeKind: String, CaseIterable, Identifiable {
        case lan = "局域网"
        case remote = "远程"
        var id: String { rawValue }
    }
    @State private var codeKind: CodeKind = .lan
    @State private var offerBlob: String?
    @State private var offerError: String?
    @State private var loadingOffer = false
    @State private var lanCode: String?
    @State private var lanAddresses: [String] = []
    @State private var lanError: String?
    @State private var loadingLan = false

    init(initialSegment: Segment = .scan) {
        _segment = State(initialValue: initialSegment)
    }

    var body: some View {
        NavigationStack {
            VStack(spacing: 16) {
                Picker("配对方式", selection: $segment) {
                    ForEach(Segment.allCases) { item in
                        Text(item.rawValue).tag(item)
                    }
                }
                .pickerStyle(.segmented)

                if let answerBlob {
                    answerSection(blob: answerBlob)
                } else if segment == .scan {
                    scanSection
                } else {
                    myCodeSection
                }

                if let statusText {
                    Text(statusText)
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                        .multilineTextAlignment(.center)
                }
                if let errorText {
                    Text(errorText)
                        .font(.footnote)
                        .foregroundStyle(.red)
                        .multilineTextAlignment(.center)
                }
                Spacer(minLength: 0)
            }
            .padding(20)
            .navigationTitle("扫码配对")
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
        .presentationDetents([.large])
        .presentationDragIndicator(.visible)
        #else
        .frame(minWidth: 420, minHeight: 560)
        #endif
        .task(id: segment) {
            if segment == .myCode {
                await loadCurrentKindIfNeeded()
            }
        }
        .task(id: codeKind) {
            if segment == .myCode {
                await loadCurrentKindIfNeeded()
            }
        }
        .onDisappear {
            // 局域网码一次性且短效：关弹层即撤销，不留活码。
            if lanCode != nil {
                state.revokeLanPairCode()
            }
        }
    }

    // MARK: - 扫一扫

    @ViewBuilder
    private var scanSection: some View {
        #if os(iOS)
        CameraScannerView { text in
            handleScanned(text)
        }
        .frame(height: 320)
        .clipShape(RoundedRectangle(cornerRadius: 16))
        Text(collectedTotal > 0
            ? "已扫 \(collectedSeqs.count)/\(collectedTotal) 帧，继续对准对方二维码"
            : "对准对方的配对二维码（局域网/远程码自动识别，分片码逐帧收集）")
            .font(.footnote)
            .foregroundStyle(.secondary)
        #else
        EmptyStateView(
            title: "macOS 请粘贴引导码",
            message: "在对方设备上复制配对引导码，粘贴到下方即可配对；也可以让对方扫本机「我的二维码」")
        #endif
        pasteSection
    }

    private var pasteSection: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("或粘贴配对码（局域网/远程均可）")
                .font(.subheadline.weight(.semibold))
            TextEditor(text: $pasteText)
                .font(.footnote.monospaced())
                .frame(height: 72)
                .overlay {
                    RoundedRectangle(cornerRadius: 8)
                        .strokeBorder(Color.primary.opacity(0.15), lineWidth: 1)
                }
            Button(processing ? "处理中…" : "使用引导码配对") {
                handleScanned(pasteText)
            }
            .buttonStyle(.borderedProminent)
            .disabled(processing
                || pasteText.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
        }
    }

    // MARK: - 我的二维码 / 应答码

    @ViewBuilder
    private var myCodeSection: some View {
        Picker("二维码种类", selection: $codeKind) {
            ForEach(CodeKind.allCases) { kind in
                Text(kind.rawValue).tag(kind)
            }
        }
        .pickerStyle(.segmented)

        Text(state.localAddresses.isEmpty
            ? "本机局域网地址：未检测到（未连 Wi-Fi/局域网）"
            : "本机局域网地址：\(state.localAddresses.joined(separator: "、"))")
            .font(.caption)
            .foregroundStyle(.secondary)
            .multilineTextAlignment(.center)

        if codeKind == .lan {
            lanCodeSection
        } else {
            remoteCodeSection
        }
    }

    @ViewBuilder
    private var lanCodeSection: some View {
        if loadingLan {
            ProgressView("正在生成局域网二维码…")
                .frame(height: 320)
        } else if let lanCode {
            QrCodeImageView(text: lanCode)
                .frame(width: 280, height: 280)
            Text("同一局域网内扫码直连配对，不走中转；2 分钟内有效、只能用一次")
                .font(.footnote)
                .foregroundStyle(.secondary)
                .multilineTextAlignment(.center)
            if !lanAddresses.isEmpty {
                Text("本机地址：\(lanAddresses.joined(separator: "、"))")
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .multilineTextAlignment(.center)
            }
            HStack(spacing: 12) {
                Button("复制局域网码") { copyToPasteboard(lanCode) }
                    .buttonStyle(.bordered)
                Button("重新生成") {
                    Task { await loadLanCode() }
                }
                .buttonStyle(.bordered)
            }
        } else {
            EmptyStateView(
                title: "局域网二维码生成失败",
                message: (lanError ?? "内核未连接，无法生成局域网二维码")
                    + "。不在同一网络时可切换到「远程」二维码",
                actionTitle: "重试") {
                    Task { await loadLanCode() }
                }
        }
    }

    @ViewBuilder
    private var remoteCodeSection: some View {
        if loadingOffer {
            ProgressView("正在生成远程二维码…")
                .frame(height: 320)
        } else if let offerBlob {
            QrFramesView(blob: offerBlob)
            Text("不在同一网络时用：对方扫码后应答经中转回传；10 分钟内有效，重新生成后旧码失效")
                .font(.footnote)
                .foregroundStyle(.secondary)
                .multilineTextAlignment(.center)
            HStack(spacing: 12) {
                Button("复制引导码") { copyToPasteboard(offerBlob) }
                    .buttonStyle(.bordered)
                Button("重新生成") {
                    Task { await loadOffer() }
                }
                .buttonStyle(.bordered)
            }
        } else {
            EmptyStateView(
                title: "远程二维码生成失败",
                message: offerError ?? "内核未连接，无法生成远程二维码",
                actionTitle: "重试") {
                    Task { await loadOffer() }
                }
        }
    }

    private func answerSection(blob: String) -> some View {
        VStack(spacing: 12) {
            QrFramesView(blob: blob)
            Text("让对方扫这个应答码，或复制引导码发给对方粘贴，即可完成双向配对")
                .font(.footnote)
                .foregroundStyle(.secondary)
                .multilineTextAlignment(.center)
            HStack(spacing: 12) {
                Button("复制应答码") { copyToPasteboard(blob) }
                    .buttonStyle(.bordered)
                Button("完成") { dismiss() }
                    .buttonStyle(.borderedProminent)
            }
        }
    }

    private func loadOffer() async {
        loadingOffer = true
        offerError = nil
        do {
            offerBlob = try await state.makeOfferBlob()
        } catch let error as LlcoreError {
            offerError = "生成失败：\(error.userMessage)"
        } catch {
            offerError = "生成失败：\(error)"
        }
        loadingOffer = false
    }

    private func loadCurrentKindIfNeeded() async {
        switch codeKind {
        case .lan:
            if lanCode == nil, !loadingLan {
                await loadLanCode()
            }
        case .remote:
            if offerBlob == nil, !loadingOffer {
                await loadOffer()
            }
        }
    }

    private func loadLanCode() async {
        loadingLan = true
        lanError = nil
        do {
            let made = try await state.makeLanPairCode()
            lanCode = made.code
            lanAddresses = made.addresses
        } catch let error as LlcoreError {
            lanError = "生成失败：\(error.userMessage)"
        } catch {
            lanError = "生成失败：\(error)"
        }
        loadingLan = false
    }

    private func copyToPasteboard(_ text: String) {
        #if os(iOS)
        UIPasteboard.general.string = text
        #elseif os(macOS)
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(text, forType: .string)
        #endif
        state.showNotice("引导码已复制")
    }

    // MARK: - 扫码结果处理

    /// 相机/粘贴统一入口：先试分片帧解析，齐套重组；
    /// 非分片（invalidFormat）直接当完整引导码。
    private func handleScanned(_ raw: String) {
        guard !processing else { return }
        let text = raw
            .replacingOccurrences(of: "\r", with: "")
            .replacingOccurrences(of: "\n", with: "")
            .replacingOccurrences(of: "\t", with: "")
        guard !text.isEmpty else { return }
        do {
            let frame = try LittleLawEngine.qrParseFrame(frame: text)
            collect(frame: frame, rawText: text)
        } catch LlcoreError.invalidFormat {
            processBlob(text)
        } catch let error as LlcoreError {
            errorText = "二维码解析失败：\(error.userMessage)"
        } catch {
            errorText = "二维码解析失败：\(error)"
        }
    }

    private func collect(frame: QrFrameInfo, rawText: String) {
        // 换了一份引导包（batch/total 变化）则重置收集，
        // 不把两份帧拼成杂糅体（digest 终检也会拦）。
        if collectedBatch != frame.batch || collectedTotal != frame.total {
            collectedFrames = []
            collectedSeqs = []
            collectedBatch = frame.batch
            collectedTotal = frame.total
        }
        guard !collectedSeqs.contains(frame.seq) else { return }
        collectedSeqs.insert(frame.seq)
        collectedFrames.append(rawText)
        errorText = nil
        statusText = "已扫 \(collectedSeqs.count)/\(frame.total) 帧"
        guard collectedSeqs.count >= frame.total else { return }
        let frames = collectedFrames
        collectedFrames = []
        collectedSeqs = []
        collectedTotal = 0
        collectedBatch = nil
        do {
            let blob = try LittleLawEngine.qrReassemble(frames: frames)
            processBlob(blob)
        } catch let error as LlcoreError {
            errorText = "分片重组失败：\(error.userMessage)，请重新扫一遍"
            statusText = nil
        } catch {
            errorText = "分片重组失败：\(error)，请重新扫一遍"
            statusText = nil
        }
    }

    private func processBlob(_ blob: String) {
        processing = true
        errorText = nil
        Task {
            do {
                let outcome = try await state.acceptScannedBlob(blob)
                processing = false
                statusText = outcome.message
                if let answer = outcome.answerBlob {
                    answerBlob = answer
                } else {
                    dismiss()
                }
            } catch let error as LlcoreError {
                processing = false
                errorText = "配对失败：\(error.userMessage)"
            } catch {
                processing = false
                errorText = "配对失败：\(error)"
            }
        }
    }
}

/// 引导码二维码展示：qrSplit 分片轮播（1.2 秒一帧），
/// 单帧时静止；可暂停/手动切帧，帧号如实标注。
struct QrFramesView: View {
    let blob: String
    @State private var frames: [String] = []
    @State private var index = 0
    @State private var paused = false
    @State private var splitError: String?

    var body: some View {
        VStack(spacing: 8) {
            if let splitError {
                EmptyStateView(title: "二维码生成失败", message: splitError)
                    .frame(height: 280)
            } else if frames.isEmpty {
                ProgressView()
                    .frame(height: 280)
            } else {
                QrCodeImageView(text: frames[index % frames.count])
                    .frame(width: 280, height: 280)
                if frames.count > 1 {
                    HStack(spacing: 16) {
                        Button {
                            index = (index - 1 + frames.count) % frames.count
                        } label: {
                            Image(systemName: "chevron.left")
                        }
                        .accessibilityLabel("上一帧")
                        Text("第 \(index % frames.count + 1)/\(frames.count) 帧")
                            .font(.footnote)
                            .foregroundStyle(.secondary)
                            .monospacedDigit()
                        Button {
                            index = (index + 1) % frames.count
                        } label: {
                            Image(systemName: "chevron.right")
                        }
                        .accessibilityLabel("下一帧")
                        Button(paused ? "继续轮播" : "暂停") {
                            paused.toggle()
                        }
                        .font(.footnote)
                    }
                }
            }
        }
        .task(id: blob) {
            index = 0
            do {
                frames = try LittleLawEngine.qrSplit(payload: blob)
                splitError = nil
            } catch let error as LlcoreError {
                splitError = error.userMessage
            } catch {
                splitError = "\(error)"
            }
        }
        .task(id: paused) {
            guard !paused else { return }
            while !Task.isCancelled {
                try? await Task.sleep(nanoseconds: 1_200_000_000)
                if Task.isCancelled || paused { return }
                if frames.count > 1 {
                    index = (index + 1) % frames.count
                }
            }
        }
    }
}

/// 单帧 QR 图片（CoreImage CIQRCodeGenerator，纠错 M）。
struct QrCodeImageView: View {
    let text: String

    var body: some View {
        if let image = Self.makeImage(text: text) {
            Image(decorative: image, scale: 1)
                .interpolation(.none)
                .resizable()
                .scaledToFit()
                .padding(12)
                .background(Color.white, in: RoundedRectangle(cornerRadius: 12))
        } else {
            EmptyStateView(title: "二维码生成失败", message: "内容过长或系统不支持")
        }
    }

    private static func makeImage(text: String) -> CGImage? {
        let filter = CIFilter.qrCodeGenerator()
        filter.message = Data(text.utf8)
        filter.correctionLevel = "M"
        guard let output = filter.outputImage else { return nil }
        let scaled = output.transformed(
            by: CGAffineTransform(scaleX: 10, y: 10))
        let context = CIContext()
        return context.createCGImage(scaled, from: scaled.extent)
    }
}

#if os(iOS)
/// iOS 相机扫码预览（AVFoundation）。
/// 权限：未决定时请求；拒绝/受限时给去系统设置引导；
/// 无相机（模拟器）时提示用粘贴入口。不假装能扫。
struct CameraScannerView: UIViewRepresentable {
    var onScan: (String) -> Void

    func makeCoordinator() -> Coordinator {
        Coordinator(onScan: onScan)
    }

    func makeUIView(context: Context) -> ScannerUIView {
        let view = ScannerUIView()
        context.coordinator.attach(to: view)
        return view
    }

    func updateUIView(_ uiView: ScannerUIView, context: Context) {
        context.coordinator.onScan = onScan
    }

    static func dismantleUIView(_ uiView: ScannerUIView, coordinator: Coordinator) {
        coordinator.stop()
    }

    final class Coordinator: NSObject, AVCaptureMetadataOutputObjectsDelegate {
        var onScan: (String) -> Void
        private let session = AVCaptureSession()
        private var previewLayer: AVCaptureVideoPreviewLayer?
        private weak var hostView: ScannerUIView?
        private var lastText: String?
        private var lastAt = Date.distantPast
        private let queue = DispatchQueue(label: "cc.joywiki.littlelaw.scanner")

        init(onScan: @escaping (String) -> Void) {
            self.onScan = onScan
        }

        func attach(to view: ScannerUIView) {
            hostView = view
            switch AVCaptureDevice.authorizationStatus(for: .video) {
            case .authorized:
                start()
            case .notDetermined:
                AVCaptureDevice.requestAccess(for: .video) { [weak self] granted in
                    DispatchQueue.main.async {
                        if granted {
                            self?.start()
                        } else {
                            self?.showMessage(
                                "相机权限未开启，无法扫码。可在系统设置中开启，或粘贴引导码配对",
                                showSettings: true)
                        }
                    }
                }
            case .denied, .restricted:
                showMessage(
                    "相机权限未开启，无法扫码。可在系统设置中开启，或粘贴引导码配对",
                    showSettings: true)
            @unknown default:
                showMessage("相机不可用，请粘贴引导码配对", showSettings: false)
            }
        }

        private func start() {
            guard let device = AVCaptureDevice.default(
                for: .video) else {
                showMessage("本机没有可用相机，请粘贴引导码配对",
                            showSettings: false)
                return
            }
            queue.async { [weak self] in
                guard let self else { return }
                do {
                    let input = try AVCaptureDeviceInput(device: device)
                    let output = AVCaptureMetadataOutput()
                    self.session.beginConfiguration()
                    if self.session.canAddInput(input) {
                        self.session.addInput(input)
                    }
                    if self.session.canAddOutput(output) {
                        self.session.addOutput(output)
                    }
                    output.setMetadataObjectsDelegate(self, queue: .main)
                    output.metadataObjectTypes = [.qr]
                    self.session.commitConfiguration()
                    DispatchQueue.main.async { [weak self] in
                        guard let self, let hostView = self.hostView else { return }
                        let layer = AVCaptureVideoPreviewLayer(session: self.session)
                        layer.videoGravity = .resizeAspectFill
                        hostView.previewLayer = layer
                        hostView.layer.addSublayer(layer)
                        hostView.setNeedsLayout()
                    }
                    if !self.session.isRunning {
                        self.session.startRunning()
                    }
                } catch {
                    DispatchQueue.main.async { [weak self] in
                        self?.showMessage(
                            "相机启动失败：\(error.localizedDescription)。请粘贴引导码配对",
                            showSettings: false)
                    }
                }
            }
        }

        func stop() {
            queue.async { [weak self] in
                guard let self, self.session.isRunning else { return }
                self.session.stopRunning()
            }
        }

        private func showMessage(_ text: String, showSettings: Bool) {
            hostView?.showMessage(text, showSettings: showSettings)
        }

        func metadataOutput(
            _ output: AVCaptureMetadataOutput,
            didOutput metadataObjects: [AVMetadataObject],
            from connection: AVCaptureConnection
        ) {
            for object in metadataObjects {
                guard let readable = object as? AVMetadataMachineReadableCodeObject,
                      readable.type == .qr,
                      let text = readable.stringValue, !text.isEmpty else {
                    continue
                }
                // 同一帧 1 秒内不重复上报，分片轮播靠不同帧推进。
                let now = Date()
                if text == lastText, now.timeIntervalSince(lastAt) < 1 {
                    continue
                }
                lastText = text
                lastAt = now
                onScan(text)
            }
        }
    }
}

/// 相机预览宿主视图：预览层铺满 + 权限/无相机时的
/// 文字与去设置按钮（不留大片空白）。
final class ScannerUIView: UIView {
    var previewLayer: AVCaptureVideoPreviewLayer?
    private let messageLabel = UILabel()
    private let settingsButton = UIButton(type: .system)

    override init(frame: CGRect) {
        super.init(frame: frame)
        backgroundColor = .secondarySystemBackground
        messageLabel.numberOfLines = 0
        messageLabel.textAlignment = .center
        messageLabel.font = .preferredFont(forTextStyle: .subheadline)
        messageLabel.textColor = .secondaryLabel
        messageLabel.isHidden = true
        settingsButton.setTitle("打开系统设置", for: .normal)
        settingsButton.isHidden = true
        settingsButton.addTarget(
            self, action: #selector(openSettings), for: .touchUpInside)
        addSubview(messageLabel)
        addSubview(settingsButton)
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        previewLayer?.frame = bounds
        let inset = bounds.insetBy(dx: 24, dy: 24)
        messageLabel.frame = CGRect(
            x: inset.minX, y: inset.minY,
            width: inset.width, height: 80)
        settingsButton.frame = CGRect(
            x: inset.minX, y: inset.minY + 88,
            width: inset.width, height: 44)
    }

    func showMessage(_ text: String, showSettings: Bool) {
        messageLabel.text = text
        messageLabel.isHidden = false
        settingsButton.isHidden = !showSettings
        setNeedsLayout()
    }

    @objc private func openSettings() {
        if let url = URL(string: UIApplication.openSettingsURLString) {
            UIApplication.shared.open(url)
        }
    }
}
#endif
