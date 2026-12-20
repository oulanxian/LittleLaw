import LittleLawCore
import SwiftUI

/// 根视图：同一套分区代码，平台条件编译分导航形态。
/// - iOS：底部五 tab（工作台/设备/消息/文件/设置），
///   协助从工作台快捷动作与设备详情双入口进，不占 tab。
/// - macOS：三栏 NavigationSplitView（左六项导航 / 中列表 / 右详情），
///   桌面单独设计、不照搬移动首页。
/// 配对请求弹窗、协助授权弹窗、一次性提示横幅挂在根视图，
/// 任何页面都能收到（事件驱动，见 AppState.handleEvent）。
public struct RootView: View {
    @EnvironmentObject private var state: AppState
    @State private var selectedSection: AppSection = .workbench

    public init() {}

    public var body: some View {
        rootContent
            // toast 置顶且只覆盖 banner 本体：overlay 内容
            // 之外的区域不拦截触摸（此前 glassEffect 的
            // 命中区异常导致点穿/关不掉，真机反馈）。
            .overlay(alignment: .top) { noticeBanner }
            .zIndex(1)
            .alert(
                "配对请求",
                isPresented: Binding(
                    get: { state.pairAlert != nil },
                    set: { if !$0 { state.pairAlert = nil } })
            ) {
                if let request = state.pairAlert {
                    Button("确认配对") {
                        Task { await state.respondPair(request: request, accept: true) }
                    }
                    Button("拒绝", role: .cancel) {
                        Task { await state.respondPair(request: request, accept: false) }
                    }
                }
            } message: {
                if let request = state.pairAlert {
                    Text("「\(request.displayName)」请求与你配对。\n安全码 \(Format.pin(request.pin))，请与对方核对一致后再确认。")
                }
            }
            .alert(
                "协助请求",
                isPresented: Binding(
                    get: { state.remoteAlert != nil },
                    set: { if !$0 { state.remoteAlert = nil } })
            ) {
                if let incoming = state.remoteAlert {
                    Button("允许") {
                        Task {
                            await state.remoteRespond(
                                peerId: incoming.peerId, accept: true)
                        }
                    }
                    Button("拒绝", role: .cancel) {
                        Task {
                            await state.remoteRespond(
                                peerId: incoming.peerId, accept: false)
                        }
                    }
                }
            } message: {
                if let incoming = state.remoteAlert {
                    Text(assistAlertText(incoming))
                }
            }
            .alert(
                "公网远控请求",
                isPresented: Binding(
                    get: { state.publicAlert != nil },
                    set: { if !$0 { state.publicAlert = nil } })
            ) {
                if state.publicAlert != nil {
                    Button("允许") {
                        Task { await state.publicRespond(accept: true) }
                    }
                    Button("拒绝", role: .cancel) {
                        Task { await state.publicRespond(accept: false) }
                    }
                }
            } message: {
                if let incoming = state.publicAlert {
                    Text("「\(incoming.peerName)」凭验证码请求协助你的屏幕。\n安全码 \(incoming.safetyCode)，请与对方核对一致后再允许。允许后可随时在协助页断开。")
                }
            }
            // 通话界面：来电/呼叫/通话中全屏呈现，挂断后自动关。
            .sheet(isPresented: Binding(
                get: { state.callState.state != "idle" },
                set: { if !$0 { Task { await state.endCall() } } })
            ) {
                CallView()
                    .environmentObject(state)
                    #if os(iOS)
                    .presentationDetents([.large])
                    .interactiveDismissDisabled()
                    #else
                    .frame(minWidth: 420, minHeight: 560)
                    #endif
            }
    }

    private func assistAlertText(_ incoming: RemoteIncoming) -> String {
        var text = "「\(incoming.peerName)」请求\(state.permInput ? "查看并操作" : "查看")你的屏幕。"
        if !incoming.safetyCode.isEmpty {
            text += "\n安全码 \(incoming.safetyCode)，请与对方核对。"
        }
        if !incoming.reason.isEmpty {
            text += "\n对方说明：\(incoming.reason)"
        }
        text += "\n允许后你可随时在协助页断开。"
        return text
    }

    /// 顶部 toast：系统材质背景 + 描边（不用 glassEffect，
    /// 其命中区在真机上出现点穿下层、X 关不掉）。
    /// X 给 44pt 命中区，点 banner 本体也关闭；
    /// 约 4 秒自动消失（AppState.showNotice 计时）。
    @ViewBuilder
    private var noticeBanner: some View {
        if let notice = state.notice {
            HStack(spacing: 4) {
                Text(notice.text)
                    .font(.footnote)
                    .lineLimit(3)
                    .frame(maxWidth: .infinity, alignment: .leading)
                Button {
                    state.dismissNotice()
                } label: {
                    Image(systemName: "xmark")
                        .font(.footnote.weight(.semibold))
                        .foregroundStyle(.secondary)
                        .frame(width: 44, height: 44)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityLabel("关闭提示")
            }
            .padding(.leading, 14)
            .padding(.trailing, 2)
            .padding(.vertical, 2)
            .background(
                .regularMaterial,
                in: RoundedRectangle(cornerRadius: 14))
            .overlay {
                RoundedRectangle(cornerRadius: 14)
                    .strokeBorder(Color.primary.opacity(0.12), lineWidth: 1)
            }
            .shadow(color: Color.black.opacity(0.12), radius: 8, y: 2)
            .contentShape(RoundedRectangle(cornerRadius: 14))
            .onTapGesture { state.dismissNotice() }
            .allowsHitTesting(true)
            .padding(.horizontal, 16)
            .padding(.top, 8)
            .transition(.move(edge: .top).combined(with: .opacity))
            .animation(.easeInOut(duration: 0.2), value: notice.id)
        }
    }

    @ViewBuilder
    private var rootContent: some View {
        #if os(macOS)
        macRoot
        #else
        phoneRoot
        #endif
    }

    // MARK: - iOS 底部 tab

    private var phoneRoot: some View {
        TabView(selection: $selectedSection) {
            ForEach(AppSection.phoneTabs) { section in
                NavigationStack {
                    sectionContent(section)
                        .ambientBackground(skin: state.skin)
                }
                .tabItem {
                    Label(section.rawValue, systemImage: section.systemImage)
                }
                .badge(badgeCount(section))
                .tag(section)
            }
        }
        .environment(\.skin, state.skin)
    }

    private func badgeCount(_ section: AppSection) -> Int {
        switch section {
        case .messages: return state.totalUnread
        case .workbench, .devices:
            return state.pendingPairRequests.count + state.unpairedDiscovered.count
        default: return 0
        }
    }

    // MARK: - macOS 三栏

    #if os(macOS)
    private var macRoot: some View {
        // 两栏：左六项导航 / 右分区内容（内含 NavigationStack，
        // 设备详情/聊天在右栏内 push）。此前三栏的右栏恒为
        // 空状态占位、点什么都不进详情，已去掉假栏。
        NavigationSplitView {
            List(AppSection.allCases, selection: Binding(
                get: { selectedSection },
                set: { if let newValue = $0 { selectedSection = newValue } }
            )) { section in
                Label(section.rawValue, systemImage: section.systemImage)
                    .badge(badgeCount(section))
                    .tag(section)
            }
            .navigationTitle("LittleLaw")
            .navigationSplitViewColumnWidth(min: 180, ideal: 220)
        } detail: {
            NavigationStack {
                sectionContent(selectedSection)
                    .ambientBackground(skin: state.skin)
            }
        }
        .environment(\.skin, state.skin)
    }
    #endif

    // MARK: - 分区内容（双平台共用）

    @ViewBuilder
    private func sectionContent(_ section: AppSection) -> some View {
        switch section {
        case .workbench: WorkbenchView()
        case .devices: DevicesView()
        case .messages: MessagesView()
        case .files: FilesView()
        case .assist: AssistView()
        case .settings: SettingsView()
        }
    }
}
