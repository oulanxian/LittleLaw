import SwiftUI

/// 根视图：同一套分区代码，平台条件编译分导航形态。
/// - iOS：底部五 tab（工作台/设备/消息/文件/设置），
///   协助从工作台快捷动作与设备详情双入口进，不占 tab。
/// - macOS：三栏 NavigationSplitView（左六项导航 / 中列表 / 右详情），
///   桌面单独设计、不照搬移动首页。
public struct RootView: View {
    @EnvironmentObject private var state: AppState
    @State private var selectedSection: AppSection = .workbench

    public init() {}

    public var body: some View {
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
                .tag(section)
            }
        }
        .environment(\.skin, state.skin)
    }

    // MARK: - macOS 三栏

    #if os(macOS)
    @State private var selectedPeerId: String?

    private var macRoot: some View {
        NavigationSplitView {
            // List 单选 selection 须为 Binding<AppSection?>，
            // 与 TabView 的非可选绑定不同，故用计算 Binding 桥接。
            List(AppSection.allCases, selection: Binding(
                get: { selectedSection },
                set: { if let newValue = $0 { selectedSection = newValue } }
            )) { section in
                Label(section.rawValue, systemImage: section.systemImage)
                    .tag(section)
            }
            .navigationTitle("LittleLaw")
        } content: {
            sectionContent(selectedSection)
                .ambientBackground(skin: state.skin)
        } detail: {
            // 右栏详情：骨架先给分区级说明，
            // 设备/会话选中态联调后在此呈现协作面板/聊天/远控画面。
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
