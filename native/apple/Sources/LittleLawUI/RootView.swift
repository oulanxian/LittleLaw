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
            .overlay(alignment: .top) { noticeBanner }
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

    @ViewBuilder
    private var noticeBanner: some View {
        if let notice = state.notice {
            HStack(spacing: 8) {
                Text(notice.text)
                    .font(.footnote)
                    .lineLimit(3)
                Spacer(minLength: 0)
                Button {
                    state.notice = nil
                } label: {
                    Image(systemName: "xmark")
                        .foregroundStyle(.secondary)
                }
                .accessibilityLabel("关闭提示")
            }
            .padding(.horizontal, 14)
            .padding(.vertical, 10)
            .liquidGlass(cornerRadius: 14)
            .padding(.horizontal, 16)
            .padding(.top, 8)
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
        } content: {
            sectionContent(selectedSection)
                .ambientBackground(skin: state.skin)
        } detail: {
            EmptyStateView(
                title: selectedSection.rawValue,
                message: "在中栏选择设备或会话后，详情显示在这里")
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
