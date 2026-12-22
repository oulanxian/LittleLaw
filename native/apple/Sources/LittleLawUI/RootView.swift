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
    /// sheet / 远控 cover 当前是否真的在屏（onAppear/
    /// onDisappear 维护）。两者交接时靠它串行化：高优先
    /// sheet 要上时先收 cover、cover 真消失后再弹 sheet，
    /// 反之亦然；同一更新里一收一弹，SwiftUI 会吞掉后弹
    /// 的那个且不再重试（来电无提示/远控回不来）。
    // 计数而非 Bool：sheet 内容切换（配对->来电）时
    // 旧内容 onDisappear 与新内容 onAppear 顺序不定，
    // Bool 会被误清成「不在屏」。
    @State private var sheetAppearCount = 0
    @State private var remoteCoverAppearCount = 0
    private var sheetVisible: Bool { sheetAppearCount > 0 }
    private var remoteCoverVisible: Bool {
        remoteCoverAppearCount > 0
    }

    public init() {}

    /// 全局呈现优先级：来电 > 远控邀请 > 公网邀请 >
    /// 配对请求 > 远控会话。此前根视图叠三个 .alert +
    /// 一个 .sheet，SwiftUI 同层多 alert/sheet 互相吞
    /// 呈现，是「对方无提示」的一大来源；现高优先四项
    /// 统一单 sheet(item:) 驱动，任意页面都能弹。
    /// iOS 远控会话不走 sheet：iOS 26 的 .large sheet
    /// 背景半透明，下层设备页/tab 会透出来与工具栏重叠
    /// （界面破碎真机反馈），改独立 fullScreenCover；
    /// macOS 无 fullScreenCover，远控仍是同一 sheet 的
    /// 最低优先项。
    private enum RootSheet: String, Identifiable {
        case call, remoteInvite, publicInvite, pair, remoteSession
        var id: String { rawValue }
    }

    private var activeSheet: RootSheet? {
        if state.callState.state != "idle" { return .call }
        if state.remoteAlert != nil { return .remoteInvite }
        if state.publicAlert != nil { return .publicInvite }
        if state.pairAlert != nil { return .pair }
        #if os(macOS)
        if state.remoteSessionPresented, state.remoteSessionLive,
           !(state.remoteState.role == "host" && state.remoteState.state == "active") {
            return .remoteSession
        }
        #endif
        return nil
    }

    #if os(iOS)
    /// iOS 远控 cover 是否应呈现：优先级最低，高优先
    /// sheet 在场（或还没收完）时让位，收完自动回来；
    /// presented 不清，会话不断、不用点悬浮条重开。
    private var remoteSessionCoverPresented: Bool {
        activeSheet == nil && !sheetVisible
            && state.remoteSessionPresented
            && state.remoteSessionLive
    }
    #endif

    public var body: some View {
        rootContent
            // toast 置顶且只覆盖 banner 本体：overlay 内容
            // 之外的区域不拦截触摸（此前 glassEffect 的
            // 命中区异常导致点穿/关不掉，真机反馈）。
            .overlay(alignment: .top) {
                if activeSheet == nil && !remoteCoverVisible { noticeBanner }
            }
            .safeAreaInset(edge: .bottom, spacing: 0) { sessionPill }
            .zIndex(1)
            .sheet(item: Binding<RootSheet?>(
                // 远控 cover 还在屏时先不弹 sheet：cover 因
                // 高优先项到达而收起、onDisappear 后这里才
                // 放行，避免一收一弹互相吞（见 sheetVisible）。
                get: { remoteCoverVisible ? nil : activeSheet },
                set: { newValue in
                    if newValue == nil {
                        handleSheetDismiss()
                    }
                })
            ) { sheet in
                sheetContent(sheet)
                    .environmentObject(state)
                    .safeAreaInset(edge: .top, spacing: 0) { noticeBanner }
                    .onAppear { sheetAppearCount += 1 }
                    .onDisappear { sheetAppearCount -= 1 }
            }
            #if os(iOS)
            .fullScreenCover(isPresented: Binding<Bool>(
                get: { remoteSessionCoverPresented },
                set: { newValue in
                    // 只认用户收起/断开（dismiss()）：高优先
                    // sheet 抢占导致的收起不清 presented，
                    // sheet 收完 cover 自动回来。
                    if !newValue, activeSheet == nil {
                        state.remoteSessionPresented = false
                    }
                })
            ) {
                RemoteSessionView()
                    .environmentObject(state)
                    .safeAreaInset(edge: .top, spacing: 0) { noticeBanner }
                    .onAppear { remoteCoverAppearCount += 1 }
                    .onDisappear { remoteCoverAppearCount -= 1 }
            }
            #endif
    }

    @ViewBuilder
    private func sheetContent(_ sheet: RootSheet) -> some View {
        switch sheet {
        case .call:
            CallView()
                #if os(iOS)
                .presentationDetents([.large])
                .interactiveDismissDisabled()
                #else
                .frame(minWidth: 420, minHeight: 560)
                #endif
        case .remoteInvite:
            if let incoming = state.remoteAlert {
                RemoteInviteView(incoming: incoming, isPublic: false)
                    .id(incoming.id)
                    #if os(iOS)
                    .presentationDetents([.large])
                    .presentationBackground(.background)
                    .interactiveDismissDisabled()
                    #else
                    .frame(minWidth: 440, minHeight: 520)
                    #endif
            }
        case .publicInvite:
            if let incoming = state.publicAlert {
                RemoteInviteView(incoming: incoming, isPublic: true)
                    .id(incoming.safetyCode)
                    #if os(iOS)
                    .presentationDetents([.large])
                    .presentationBackground(.background)
                    .interactiveDismissDisabled()
                    #else
                    .frame(minWidth: 440, minHeight: 520)
                    #endif
            }
        case .pair:
            if let request = state.pairAlert {
                PairConfirmView(request: request)
                    #if os(iOS)
                    .presentationDetents([.medium])
                    #else
                    .frame(minWidth: 420, minHeight: 380)
                    #endif
            }
        case .remoteSession:
            // 仅 macOS 走这里（sheet）；iOS 走根视图的
            // 独立 fullScreenCover，不再用 .large sheet +
            // presentationCompactAdaptation（半透明透底）。
            RemoteSessionView()
                #if os(macOS)
                .frame(minWidth: 720, minHeight: 640)
                #endif
        }
    }

    /// sheet 被系统关闭（macOS 关窗/下滑）时的收尾：
    /// 通话=挂断、邀请=拒绝、配对=稍后、远控=收起不断开。
    private func handleSheetDismiss() {
        switch activeSheet {
        case .call:
            Task { await state.endCall() }
        case .remoteInvite:
            if let incoming = state.remoteAlert {
                Task {
                    await state.remoteRespond(incoming, accept: false)
                }
            }
        case .publicInvite:
            Task { await state.publicRespond(accept: false) }
        case .pair:
            state.pairAlert = nil
        case .remoteSession:
            state.remoteSessionPresented = false
        case nil:
            break
        }
    }

    /// 远控会话悬浮条：界面收起后会话继续，任意页面
    /// 可见状态并一键再打开/断开。
    @ViewBuilder
    private var sessionPill: some View {
        if state.remoteSessionLive, !state.remoteSessionPresented,
           state.callState.state == "idle" {
            HStack(spacing: 10) {
                Circle()
                    .fill(Color.green)
                    .frame(width: 8, height: 8)
                Text(sessionPillText)
                    .font(.footnote.weight(.medium))
                    .lineLimit(1)
                Button("打开") {
                    state.remoteSessionPresented = true
                }
                .font(.footnote.weight(.semibold))
                Button("断开", role: .destructive) {
                    Task {
                        if state.remoteState.state != "idle" {
                            await state.remoteEnd()
                        } else {
                            await state.publicEnd()
                        }
                    }
                }
                .font(.footnote)
            }
            .padding(.horizontal, 14)
            .padding(.vertical, 10)
            .background(.regularMaterial, in: Capsule())
            .overlay {
                Capsule().strokeBorder(
                    Color.primary.opacity(0.12), lineWidth: 1)
            }
            .shadow(color: Color.black.opacity(0.12), radius: 8, y: 2)
            .padding(.vertical, 6)
            .padding(.horizontal, 16)
        }
    }

    private var sessionPillText: String {
        if state.remoteState.state == "requesting"
            || ["dialing", "requesting"]
                .contains(state.publicRemote.controllerState) {
            return "协助申请中，等待对方授权"
        }
        if state.showingTemporarySession { return "临时连接中 · 未共享画面" }
        if state.remoteState.role == "controller" {
            return "远控会话进行中（主控）"
        }
        return state.screenCaptureStatus?.phase == .capturing ? "正在共享屏幕" : "协助中 · 未共享画面"
    }

    /// 顶部 toast：系统材质背景 + 描边（不用 glassEffect，
    /// 其命中区在真机上出现点穿下层、X 关不掉）。
    /// X 给 44pt 命中区，点 banner 本体也关闭；
    /// 约 4 秒自动消失（AppState.showNotice 计时）。
    @ViewBuilder
    private var noticeBanner: some View {
        if let notice = state.notice {
            HStack(spacing: 8) {
                Image(systemName: "info.circle.fill")
                    .foregroundStyle(.secondary)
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
            .frame(maxWidth: 480)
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
