// AudioToolbox: kAudioFormatMPEG4AAC 的正主模块，不靠传递导入。
import AudioToolbox
import AVFoundation
import AVKit
import LittleLawCore
import PhotosUI
import SwiftUI
import UniformTypeIdentifiers
#if os(iOS)
import UIKit
#elseif os(macOS)
import AppKit
#endif

/// 会话行（工作台最近协作与消息页共用）：名称、预览、时间、未读。
struct ConversationRow: View {
    let item: ConversationItem

    var body: some View {
        NavigationLink {
            ChatView(item: item)
        } label: {
            HStack(spacing: 12) {
                VStack(alignment: .leading, spacing: 2) {
                    Text(item.name)
                        .lineLimit(1)
                    Text(item.preview.isEmpty ? "还没有消息" : item.preview)
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                }
                Spacer()
                VStack(alignment: .trailing, spacing: 2) {
                    if item.atMs > 0 {
                        Text(Format.timeMs(item.atMs))
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    }
                    if item.unread > 0 {
                        Text("\(item.unread)")
                            .font(.caption2)
                            .padding(.horizontal, 6)
                            .padding(.vertical, 1)
                            .background(Color.accentColor, in: Capsule())
                            .foregroundStyle(.white)
                    }
                }
            }
        }
    }
}

/// 消息页：私聊/群聊会话列表（真数据）+ 全局搜索 +
/// 建群 + 收藏。置顶会话排前（本地偏好，左滑置顶）。
struct MessagesView: View {
    @EnvironmentObject private var state: AppState
    @State private var showingScan = false
    @State private var showingCreateGroup = false
    @State private var showingFavorites = false
    @State private var searchQuery = ""
    @State private var searchResults: [ChatMessage] = []
    @State private var searching = false

    var body: some View {
        List {
            if !searchQuery.trimmingCharacters(in: .whitespaces).isEmpty {
                Section("搜索结果") {
                    if searching {
                        Text("搜索中…")
                            .foregroundStyle(.secondary)
                    } else if searchResults.isEmpty {
                        EmptyStateView(title: "没有匹配的消息")
                    } else {
                        ForEach(searchResults) { message in
                            searchRow(message)
                        }
                    }
                }
            } else if state.conversations.isEmpty {
                EmptyStateView(
                    title: "还没有会话",
                    message: state.engineReady
                        ? "配对设备后，这里会出现会话"
                        : "内核未连接，无法读取会话",
                    actionTitle: state.engineReady ? "扫码配对设备" : nil,
                    action: state.engineReady ? { showingScan = true } : nil)
            } else {
                ForEach(state.conversations) { item in
                    ConversationRow(item: item)
                        .swipeActions(edge: .leading) {
                            Button(state.pinnedConversations.contains(item.convKey)
                                ? "取消置顶" : "置顶") {
                                state.togglePinnedConversation(key: item.convKey)
                                Task { await state.refresh() }
                            }
                            .tint(.orange)
                        }
                }
            }
        }
        .navigationTitle("消息")
        .searchable(text: $searchQuery, prompt: "搜索全部消息")
        .onChange(of: searchQuery) { _, query in
            searching = true
            Task {
                let results = await state.searchMessages(query: query)
                if query == searchQuery {
                    searchResults = results
                    searching = false
                }
            }
        }
        .toolbar {
            ToolbarItem {
                Button {
                    showingFavorites = true
                } label: {
                    Image(systemName: "star")
                }
                .accessibilityLabel("收藏")
            }
            ToolbarItem {
                Button {
                    showingCreateGroup = true
                } label: {
                    Image(systemName: "person.2.badge.plus")
                }
                .accessibilityLabel("建群")
                .disabled(state.peers.isEmpty)
            }
        }
        .refreshable { await state.refresh() }
        .sheet(isPresented: $showingScan) {
            ScanPairView()
                .environmentObject(state)
        }
        .sheet(isPresented: $showingCreateGroup) {
            CreateGroupView()
                .environmentObject(state)
        }
        .sheet(isPresented: $showingFavorites) {
            FavoritesView()
                .environmentObject(state)
        }
    }

    @ViewBuilder
    private func searchRow(_ message: ChatMessage) -> some View {
        if let item = state.conversation(forConvId: message.convId) {
            NavigationLink {
                ChatView(item: item, highlightMsgId: message.msgId)
            } label: {
                VStack(alignment: .leading, spacing: 2) {
                    Text(item.name)
                        .font(.subheadline.weight(.semibold))
                    Text(message.text ?? message.fileName ?? "")
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                        .lineLimit(2)
                    Text(Format.timeMs(message.createdAtMs))
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                }
            }
        } else {
            VStack(alignment: .leading, spacing: 2) {
                Text(message.text ?? message.fileName ?? "")
                    .lineLimit(2)
                Text("会话已不存在 · \(Format.timeMs(message.createdAtMs))")
                    .font(.caption2)
                    .foregroundStyle(.secondary)
            }
        }
    }
}

/// 建群成员行（独立 View，类型显式，避免 ForEach 闭包推断级联）。
private struct CreateGroupMemberRow: View {
    let peer: Peer
    let isSelected: Bool
    let toggle: () -> Void

    var body: some View {
        Button(action: toggle) {
            HStack {
                Text(peer.displayName)
                    .foregroundStyle(.primary)
                Spacer()
                if isSelected {
                    Image(systemName: "checkmark")
                        .foregroundStyle(Color.accentColor)
                }
            }
        }
    }
}

/// 建群：选已配对成员 + 群名（engine.createGroup 真建群，
/// 群同步给成员）。
struct CreateGroupView: View {
    @EnvironmentObject private var state: AppState
    @Environment(\.dismiss) private var dismiss
    @State private var name = ""
    @State private var selected: Set<String> = []
    @State private var creating = false

    var body: some View {
        NavigationStack {
            List {
                Section("群名") {
                    TextField("输入群名", text: $name)
                }
                Section("成员（已配对设备）") {
                    if state.peers.isEmpty {
                        EmptyStateView(
                            title: "还没有已配对设备",
                            message: "先配对设备，再建群")
                    } else {
                        // 显式 id + 独立行 View：避免编译器误选
                        // ForEach(Binding<C>) 初始化器（CI 实测级联报错）。
                        ForEach(state.peers, id: \.deviceId) { peer in
                            CreateGroupMemberRow(
                                peer: peer,
                                isSelected: selected.contains(peer.deviceId)
                            ) {
                                if selected.contains(peer.deviceId) {
                                    selected.remove(peer.deviceId)
                                } else {
                                    selected.insert(peer.deviceId)
                                }
                            }
                        }
                    }
                }
            }
            .navigationTitle("建群")
            #if os(iOS)
            .navigationBarTitleDisplayMode(.inline)
            #endif
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("取消") { dismiss() }
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button(creating ? "创建中…" : "创建") {
                        creating = true
                        Task {
                            let ok = await state.createGroup(
                                name: name.trimmingCharacters(
                                    in: .whitespacesAndNewlines),
                                memberIds: Array(selected))
                            creating = false
                            if ok { dismiss() }
                        }
                    }
                    .disabled(creating
                        || name.trimmingCharacters(
                            in: .whitespacesAndNewlines).isEmpty
                        || selected.isEmpty)
                }
            }
        }
        #if os(iOS)
        .presentationDetents([.medium, .large])
        #else
        .frame(minWidth: 400, minHeight: 480)
        #endif
    }
}

/// 收藏列表（本地收藏，点按跳回会话定位）。
struct FavoritesView: View {
    @EnvironmentObject private var state: AppState
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            List {
                if state.favorites.isEmpty {
                    EmptyStateView(
                        title: "还没有收藏",
                        message: "在聊天里长按消息可收藏")
                } else {
                    ForEach(state.favorites) { favorite in
                        favoriteRow(favorite)
                    }
                }
            }
            .navigationTitle("收藏")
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
        .presentationDetents([.medium, .large])
        #else
        .frame(minWidth: 400, minHeight: 480)
        #endif
    }

    @ViewBuilder
    private func favoriteRow(_ favorite: FavoriteItem) -> some View {
        let item = state.conversations.first { $0.convKey == favorite.convKey }
        HStack {
            VStack(alignment: .leading, spacing: 2) {
                Text(favorite.title)
                    .font(.subheadline.weight(.semibold))
                Text(favorite.preview)
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                    .lineLimit(2)
                Text(Format.timeMs(favorite.atMs))
                    .font(.caption2)
                    .foregroundStyle(.secondary)
            }
            Spacer()
            if let item {
                NavigationLink {
                    ChatView(item: item, highlightMsgId: favorite.msgId)
                } label: {
                    Text("查看")
                        .font(.footnote)
                }
            }
        }
        .swipeActions {
            Button("删除", role: .destructive) {
                state.removeFavorite(msgId: favorite.msgId)
            }
        }
    }
}

/// 聊天页：store.listMessages 真记录 + sync.sendText/sendGroupText
/// 真落库投递 + transfer.sendFile 附件。发送失败保留输入并报原因，
/// 不假装已发送；所见气泡从 store 重拉，即落库结果。
struct ChatView: View {
    @EnvironmentObject private var state: AppState
    let item: ConversationItem
    /// 搜索/收藏跳转定位的消息（滚动到并高亮）。
    var highlightMsgId: String? = nil
    @State private var messages: [ChatMessage] = []
    @State private var loadError: String?
    @State private var draft = ""
    @State private var sending = false
    @State private var showingFileImporter = false
    @State private var photoItems: [PhotosPickerItem] = []
    @State private var showingPhotoPicker = false
    #if os(iOS)
    @State private var showingCamera = false
    #endif
    @State private var voiceRecorder = VoiceRecorder()
    @State private var recordingVoice = false
    @State private var editing: ChatMessage?
    @State private var showingGroupInfo = false
    @State private var didHighlight = false
    @State private var detailMessage: ChatMessage?

    var body: some View {
        VStack(spacing: 0) {
            pinnedBanner
            ScrollViewReader { proxy in
                ScrollView {
                    LazyVStack(spacing: 8) {
                        Text("消息端到端加密，只有你们能看")
                            .font(.caption2)
                            .foregroundStyle(.secondary)
                        if let loadError {
                            EmptyStateView(title: "读取消息失败", message: loadError)
                        } else if messages.isEmpty {
                            EmptyStateView(
                                title: "还没有消息",
                                message: "发一条消息开始协作")
                        }
                        ForEach(messages) { message in
                            MessageBubble(
                                message: message, item: item,
                                onTapFile: { detailMessage = message })
                                .id(message.msgId)
                                .background(
                                    highlightMsgId == message.msgId
                                        ? Color.accentColor.opacity(0.12)
                                        : Color.clear,
                                    in: RoundedRectangle(cornerRadius: 12))
                                // 整行可长按:文本气泡无显式命中形状时
                                // 长按菜单(删除入口)时灵时不灵。
                                .contentShape(Rectangle())
                                .contextMenu {
                                    messageMenu(message)
                                }
                        }
                    }
                    .padding(12)
                }
                .onChange(of: messages.count) { _, _ in
                    if let highlightMsgId, !didHighlight,
                       messages.contains(where: { $0.msgId == highlightMsgId }) {
                        didHighlight = true
                        withAnimation {
                            proxy.scrollTo(highlightMsgId, anchor: .center)
                        }
                    } else if highlightMsgId == nil, let last = messages.last {
                        withAnimation {
                            proxy.scrollTo(last.msgId, anchor: .bottom)
                        }
                    }
                }
            }
            inputBar
        }
        .navigationTitle(item.name)
        #if os(iOS)
        .navigationBarTitleDisplayMode(.inline)
        #endif
        .toolbar { chatToolbar }
        .sheet(isPresented: $showingGroupInfo) {
            if let groupId = item.groupId,
               let group = state.groups.first(where: { $0.id == groupId }) {
                GroupInfoView(group: group)
                    .environmentObject(state)
            }
        }
        .task(id: item.convId) { await reload() }
        .onChange(of: state.conversations) { _, _ in
            // 新消息事件驱动 AppState.refresh 后，会话摘要变化，
            // 聊天记录随之重拉（打开即已读在 loadMessages 内）。
            Task { await reload() }
        }
        .fileImporter(
            isPresented: $showingFileImporter,
            allowedContentTypes: [.item],
            allowsMultipleSelection: true
        ) { result in
            handlePickedFiles(result)
        }
        .photosPicker(
            isPresented: $showingPhotoPicker,
            selection: $photoItems,
            maxSelectionCount: 9,
            matching: .any(of: [.images, .videos]))
        .onChange(of: photoItems) { _, items in
            guard !items.isEmpty else { return }
            photoItems = []
            Task { await sendPhotoItems(items) }
        }
        #if os(iOS)
        .sheet(isPresented: $showingCamera) {
            CameraCaptureView { data in
                showingCamera = false
                if let data {
                    Task { await sendCapturedPhoto(data) }
                }
            }
            .ignoresSafeArea()
        }
        #endif
        .sheet(item: $detailMessage) { message in
            NavigationStack {
                FileDetailView(message: message, peerLabel: item.name)
                    .environmentObject(state)
            }
            #if os(iOS)
            .presentationDetents([.medium, .large])
            #else
            .frame(minWidth: 420, minHeight: 480)
            #endif
        }
    }

    @ToolbarContentBuilder
    private var chatToolbar: some ToolbarContent {
        if item.isGroup {
            ToolbarItem {
                Button {
                    showingGroupInfo = true
                } label: {
                    Image(systemName: "person.2")
                }
                .accessibilityLabel("群信息")
            }
        } else if let peerId = item.peerId,
                  let peer = state.peers.first(
                    where: { $0.deviceId == peerId }) {
            ToolbarItem {
                Button {
                    Task { await state.startCall(peer: peer, video: false) }
                } label: {
                    Image(systemName: "phone")
                }
                .accessibilityLabel("语音通话")
            }
            ToolbarItem {
                Button {
                    Task { await state.startCall(peer: peer, video: true) }
                } label: {
                    Image(systemName: "video")
                }
                .accessibilityLabel("视频通话")
            }
            // 联系人/设备详情入口:解除配对(带确认)在详情页底部,
            // 此前只能从设备页深挖,聊天页无入口被报"不能解除"。
            ToolbarItem {
                NavigationLink {
                    DeviceDetailView(peer: peer)
                        .environmentObject(state)
                } label: {
                    Image(systemName: "info.circle")
                }
                .accessibilityLabel("设备详情")
            }
        }
    }

    /// 相册多选发送：逐个取数据落 staging 后 transfer.sendFile，
    /// 扩展名按内容类型推断供内核识别图片/视频。
    private func sendPhotoItems(_ items: [PhotosPickerItem]) async {
        sending = true
        var sent = 0
        var failures: [String] = []
        for (index, pickerItem) in items.enumerated() {
            do {
                guard let data = try await pickerItem.loadTransferable(
                    type: Data.self) else {
                    failures.append("第 \(index + 1) 项读取失败")
                    continue
                }
                let isVideo = pickerItem.supportedContentTypes
                    .contains { $0.conforms(to: .movie) }
                let ext = pickerItem.supportedContentTypes.first?
                    .preferredFilenameExtension ?? (isVideo ? "mov" : "jpg")
                let outcome = await state.sendData(
                    conversation: item, data: data,
                    fileName: "photo-\(index + 1).\(ext)",
                    caption: index == 0
                        ? draft.trimmingCharacters(
                            in: .whitespacesAndNewlines) : "")
                if outcome.ok {
                    sent += 1
                } else {
                    failures.append(outcome.message)
                }
            } catch {
                failures.append("读取相册失败：\(error.localizedDescription)")
            }
        }
        sending = false
        if sent > 0 {
            draft = ""
            await reload()
            state.showNotice("已发送 \(sent) 个媒体文件")
        }
        if let first = failures.first {
            state.showNotice(first)
        }
    }

    private func sendCapturedPhoto(_ data: Data) async {
        sending = true
        let outcome = await state.sendData(
            conversation: item, data: data, fileName: "camera.jpg",
            caption: draft.trimmingCharacters(
                in: .whitespacesAndNewlines))
        sending = false
        if outcome.ok {
            draft = ""
            await reload()
        }
        state.showNotice(outcome.message)
    }

    /// 语音消息：点按开始录、再点按停止并发送
    /// （kind=4 + durationMs，对方气泡可直接播放）。
    private func toggleVoiceRecording() {
        if recordingVoice {
            recordingVoice = false
            guard let result = voiceRecorder.stop() else {
                state.showNotice("录音太短或失败，未发送")
                return
            }
            sending = true
            Task {
                let outcome = await state.sendData(
                    conversation: item, data: result.data,
                    fileName: "voice.m4a", kind: 4,
                    durationMs: result.durationMs)
                sending = false
                if outcome.ok {
                    await reload()
                }
                state.showNotice(outcome.message)
            }
            return
        }
        Task {
            let granted = await VoiceRecorder.requestPermission()
            guard granted else {
                state.showNotice("麦克风权限未开启，无法录语音（系统设置里开启）")
                return
            }
            do {
                try voiceRecorder.start()
                recordingVoice = true
                state.showNotice("正在录音，再点麦克风停止并发送")
            } catch {
                state.showNotice(
                    "录音启动失败：\(error.localizedDescription)")
            }
        }
    }

    @ViewBuilder
    private var pinnedBanner: some View {
        if let pinnedId = state.pinnedMessages[item.convKey],
           let pinned = messages.first(where: { $0.msgId == pinnedId }) {
            HStack(spacing: 8) {
                Image(systemName: "pin.fill")
                    .font(.caption)
                    .foregroundStyle(.orange)
                Text(pinned.text ?? pinned.fileName ?? "置顶消息")
                    .font(.footnote)
                    .lineLimit(1)
                Spacer()
                Button("取消置顶") {
                    state.setPinnedMessage(convKey: item.convKey, msgId: nil)
                }
                .font(.footnote)
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 6)
            .background(Color.secondary.opacity(0.08))
        }
    }

    @ViewBuilder
    private func messageMenu(_ message: ChatMessage) -> some View {
        let mine = message.senderId == state.myId
        Menu("反应") {
            ForEach(["👍", "❤️", "😂", "🎉", "😮", "😢"], id: \.self) { emoji in
                Button(emoji) {
                    Task {
                        await state.react(
                            conversation: item, message: message, emoji: emoji)
                        await reload()
                    }
                }
            }
            if message.reactions?[state.myId] != nil {
                Button("取消我的反应") {
                    Task {
                        await state.react(
                            conversation: item, message: message, emoji: "")
                        await reload()
                    }
                }
            }
        }
        Button("引用回复") {
            let quote = (message.kind ?? 0) == 0
                ? (message.text ?? "")
                : (message.fileName ?? "文件")
            let quoted = quote
                .split(separator: "\n", omittingEmptySubsequences: false)
                .map { "> \($0)" }
                .joined(separator: "\n")
            editing = nil
            draft = quoted + "\n" + draft
        }
        if let text = message.text, !text.isEmpty {
            Button("复制") {
                #if os(iOS)
                UIPasteboard.general.string = text
                #elseif os(macOS)
                NSPasteboard.general.clearContents()
                NSPasteboard.general.setString(text, forType: .string)
                #endif
                state.showNotice("已复制")
            }
        }
        Button(state.isFavorite(msgId: message.msgId) ? "取消收藏" : "收藏") {
            state.toggleFavorite(FavoriteItem(
                msgId: message.msgId, convKey: item.convKey, title: item.name,
                preview: (message.kind ?? 0) == 0
                    ? (message.text ?? "")
                    : (message.fileName ?? "文件"),
                atMs: message.createdAtMs ?? 0, kind: message.kind ?? 0))
        }
        Button(state.pinnedMessages[item.convKey] == message.msgId
            ? "取消置顶" : "置顶消息") {
            let pinned = state.pinnedMessages[item.convKey] == message.msgId
            state.setPinnedMessage(
                convKey: item.convKey, msgId: pinned ? nil : message.msgId)
            state.showNotice(pinned ? "已取消置顶" : "已置顶消息")
        }
        if mine, (message.kind ?? 0) == 0 {
            Button("编辑") {
                editing = message
                draft = message.text ?? ""
            }
        }
        if mine, (message.sendState ?? 0) == 2 || (message.sendState ?? 0) == 3 {
            Button("重发") {
                Task {
                    await state.resend(message: message)
                    await reload()
                }
            }
        }
        Button(role: .destructive) {
            Task {
                await state.deleteMessage(conversation: item, message: message)
                await reload()
            }
        } label: {
            Label("删除（同步给对方）", systemImage: "trash")
        }
    }

    private var inputBar: some View {
        HStack(spacing: 8) {
            Menu {
                Button {
                    showingPhotoPicker = true
                } label: {
                    Label("相册", systemImage: "photo")
                }
                #if os(iOS)
                Button {
                    showingCamera = true
                } label: {
                    Label("拍照", systemImage: "camera")
                }
                #endif
                Button {
                    showingFileImporter = true
                } label: {
                    Label("文件", systemImage: "doc")
                }
            } label: {
                Image(systemName: "plus")
                    .foregroundStyle(.primary)
                    .frame(width: 32, height: 32)
                    .contentShape(Rectangle())
            }
            .accessibilityLabel("发送附件")
            .disabled(sending || !state.engineReady)
            Button {
                toggleVoiceRecording()
            } label: {
                Image(systemName: recordingVoice
                    ? "stop.circle.fill" : "mic")
                    .foregroundStyle(recordingVoice ? Color.red : Color.primary)
                    .frame(width: 32, height: 32)
                    .contentShape(Rectangle())
            }
            .accessibilityLabel(recordingVoice ? "停止并发送语音" : "录语音")
            .disabled(sending || !state.engineReady)
            if editing != nil {
                Button("取消编辑") {
                    editing = nil
                    draft = ""
                }
                .font(.footnote)
            }
            TextField(editing == nil ? "发消息…" : "编辑消息…",
                      text: $draft, axis: .vertical)
                .textFieldStyle(.roundedBorder)
                .lineLimit(1...4)
            Button(sending ? "发送中" : (editing == nil ? "发送" : "保存")) {
                sendDraft()
            }
            .disabled(
                sending
                    || draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
        }
        .padding(12)
        .liquidGlass(cornerRadius: 0)
    }

    private func reload() async {
        let result = await state.loadMessages(conversation: item)
        messages = result.messages
        loadError = result.error
    }

    private func sendDraft() {
        let text = draft.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty, !sending else { return }
        if let editing {
            sending = true
            Task {
                let ok = await state.editMessage(message: editing, newText: text)
                sending = false
                if ok {
                    self.editing = nil
                    draft = ""
                    await reload()
                }
            }
            return
        }
        sending = true
        Task {
            let result = await state.sendText(conversation: item, text: text)
            sending = false
            if result.ok {
                draft = ""
                await reload()
            }
            state.showNotice(result.message)
        }
    }

    private func handlePickedFiles(_ result: Result<[URL], Error>) {
        switch result {
        case .failure(let error):
            state.showNotice("选择文件失败：\(error.localizedDescription)")
        case .success(let urls):
            guard !urls.isEmpty else { return }
            let caption = draft.trimmingCharacters(in: .whitespacesAndNewlines)
            sending = true
            Task {
                var sent = 0
                var failures: [String] = []
                for (index, url) in urls.enumerated() {
                    let outcome = await state.sendFile(
                        conversation: item, pickedUrl: url,
                        caption: index == 0 ? caption : "")
                    if outcome.ok {
                        sent += 1
                    } else {
                        failures.append(outcome.message)
                    }
                }
                sending = false
                if sent > 0 {
                    draft = ""
                    await reload()
                    state.showNotice(
                        item.isGroup
                            ? "已发送 \(sent) 个文件给群成员（离线成员上线后拉取）"
                            : "已发送 \(sent) 个文件（对方离线时上线后自动拉取）")
                }
                if let first = failures.first {
                    state.showNotice(
                        failures.count > 1
                            ? "\(first)（另有 \(failures.count - 1) 个失败）"
                            : first)
                }
            }
        }
    }
}

/// 消息气泡：我方染皮肤氛围，对方系统灰；文件为卡片；
/// 系统消息（kind=5）居中弱化；群聊显示发送者名。
struct MessageBubble: View {
    @EnvironmentObject private var state: AppState
    let message: ChatMessage
    let item: ConversationItem
    var onTapFile: (() -> Void)? = nil
    @State private var audioPlayer: AVAudioPlayer?
    @State private var playingAudio = false

    private var mine: Bool { message.senderId == state.myId }

    var body: some View {
        if message.isSystem {
            Text(message.text ?? "")
                .font(.caption2)
                .foregroundStyle(.secondary)
                .frame(maxWidth: .infinity)
        } else {
            VStack(alignment: mine ? .trailing : .leading, spacing: 2) {
                if item.isGroup && !mine {
                    Text(state.peerName(message.senderId))
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                }
                HStack {
                    if mine { Spacer(minLength: 40) }
                    bubbleContent
                    if !mine { Spacer(minLength: 40) }
                }
                if let reactions = message.reactions, !reactions.isEmpty {
                    Text(reactionText(reactions))
                        .font(.caption)
                        .padding(.horizontal, 8)
                        .padding(.vertical, 2)
                        .background(
                            Color.secondary.opacity(0.12), in: Capsule())
                }
                Text(metaText)
                    .font(.caption2)
                    .foregroundStyle(
                        message.sendState == 2 && mine ? Color.red : Color.secondary)
            }
            .frame(maxWidth: .infinity, alignment: mine ? .trailing : .leading)
        }
    }

    /// 本机已有的文件本体路径（已收/已发落库后）。
    private var localFileUrl: URL? {
        guard let path = message.filePath, !path.isEmpty,
              FileManager.default.fileExists(atPath: path) else {
            return nil
        }
        return URL(fileURLWithPath: path)
    }

    @ViewBuilder
    private var bubbleContent: some View {
        if message.isFileLike {
            VStack(alignment: .leading, spacing: 6) {
                // 媒体内嵌：图片直显、视频可播、语音点按播放；
                // 本体不在本机时只显示卡片信息 + 接收入口（详情页）。
                if message.kind == 1, let url = localFileUrl,
                   let image = Self.platformImage(url) {
                    Image(decorative: image, scale: 1)
                        .resizable()
                        .scaledToFit()
                        .frame(maxWidth: 240, maxHeight: 240)
                        .clipShape(RoundedRectangle(cornerRadius: 10))
                } else if message.kind == 3, let url = localFileUrl {
                    VideoPlayer(player: AVPlayer(url: url))
                        .frame(width: 240, height: 160)
                        .clipShape(RoundedRectangle(cornerRadius: 10))
                } else if message.kind == 4 {
                    Button {
                        toggleAudio()
                    } label: {
                        HStack(spacing: 8) {
                            Image(systemName: playingAudio
                                ? "stop.circle.fill" : "play.circle.fill")
                                .font(.title3)
                            Text(voiceTitle)
                                .font(.subheadline)
                        }
                        .foregroundStyle(.primary)
                    }
                    .buttonStyle(.plain)
                    .disabled(localFileUrl == nil)
                } else {
                    HStack(spacing: 8) {
                        Image(systemName: "doc")
                            .foregroundStyle(.primary)
                        Text(fileTitle)
                            .font(.subheadline)
                            .lineLimit(2)
                    }
                }
                Text(fileMeta)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                if let text = message.text, !text.isEmpty {
                    Text(RichText.attributed(
                        text: text, entitiesJson: message.entities))
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 9)
            .background(
                mine ? state.skin.ownBubble : Color.secondary.opacity(0.12),
                in: RoundedRectangle(cornerRadius: 14))
            .contentShape(RoundedRectangle(cornerRadius: 14))
            .onTapGesture { onTapFile?() }
        } else {
            Text(RichText.attributed(
                text: message.text ?? "", entitiesJson: message.entities))
                .padding(.horizontal, 12)
                .padding(.vertical, 9)
                .background(
                    mine ? state.skin.ownBubble : Color.secondary.opacity(0.12),
                    in: RoundedRectangle(cornerRadius: 14))
        }
    }

    private var fileTitle: String {
        if let name = message.fileName, !name.isEmpty { return name }
        return Format.kindTag(message.kind)
    }

    private var voiceTitle: String {
        if localFileUrl == nil { return "语音（未下载，点按接收）" }
        if let duration = message.durationMs, duration > 0 {
            return "语音 \(duration / 1000) 秒"
        }
        return "语音"
    }

    private func toggleAudio() {
        if playingAudio {
            audioPlayer?.stop()
            playingAudio = false
            return
        }
        guard let url = localFileUrl else { return }
        do {
            #if os(iOS)
            try AVAudioSession.sharedInstance().setCategory(.playback)
            try AVAudioSession.sharedInstance().setActive(true)
            #endif
            audioPlayer = try AVAudioPlayer(contentsOf: url)
            audioPlayer?.play()
            playingAudio = true
            let duration = audioPlayer?.duration ?? 0
            Task {
                try? await Task.sleep(
                    nanoseconds: UInt64(max(0.5, duration) * 1_000_000_000))
                playingAudio = false
            }
        } catch {
            state.showNotice("播放语音失败：\(error.localizedDescription)")
        }
    }

    private static func platformImage(_ url: URL) -> CGImage? {
        #if os(iOS)
        return UIImage(contentsOfFile: url.path)?.cgImage
        #elseif os(macOS)
        guard let image = NSImage(contentsOf: url) else { return nil }
        var rect = CGRect(origin: .zero, size: image.size)
        return image.cgImage(
            forProposedRect: &rect, context: nil, hints: nil)
        #else
        return nil
        #endif
    }

    private var fileMeta: String {
        var meta = "\(Format.size(message.fileSize)) · \(Format.fileStateText(message.fileState))"
        if message.kind == 4, let duration = message.durationMs, duration > 0 {
            meta += " · \(duration / 1000) 秒"
        }
        if let fileId = message.fileId,
           let progress = state.transferProgress[fileId],
           progress.count == 2, progress[1] > 0, message.fileState != 3 {
            meta += " · \(progress[0] * 100 / progress[1])%"
        }
        return meta
    }

    private func reactionText(_ reactions: [String: String]) -> String {
        var counts: [String: Int] = [:]
        for emoji in reactions.values where !emoji.isEmpty {
            counts[emoji, default: 0] += 1
        }
        return counts
            .sorted { $0.value > $1.value }
            .map { $0.value > 1 ? "\($0.key) \($0.value)" : $0.key }
            .joined(separator: " ")
    }

    private var metaText: String {
        var meta = Format.timeMs(message.createdAtMs)
        if mine {
            // 群消息 sendState 不落三态，不冒充已送达。
            let stateText = item.isGroup
                ? "已落库 · 待投递"
                : (message.read == true
                    ? "对方已读"
                    : AppState.sendStateText(message.sendState ?? -1))
            meta += meta.isEmpty ? stateText : " · \(stateText)"
        }
        if message.edited == true {
            meta += " · 已编辑"
        }
        return meta
    }
}

/// 文件页：传输任务 / 文件往来 / 已收占用 / 剪贴板历史。
/// 数据 store.listFileMessages + fileStorageStats + progress 事件；
/// 无实时进度时不编百分比。剪贴板历史内核不落库，如实空状态。
struct FilesView: View {
    @EnvironmentObject private var state: AppState
    @State private var showingScan = false

    private var active: [ChatMessage] {
        state.fileMessages.filter { ($0.fileState ?? 0) != 3 }
    }
    private var receivedDone: [ChatMessage] {
        state.fileMessages.filter {
            $0.senderId != state.myId && ($0.fileState ?? 0) == 3
        }
    }

    var body: some View {
        List {
            Section("传输任务") {
                if active.isEmpty {
                    EmptyStateView(title: "没有进行中的传输")
                } else {
                    ForEach(active) { message in
                        FileRow(message: message)
                    }
                }
            }
            Section("文件往来") {
                if state.fileMessages.isEmpty {
                    EmptyStateView(
                        title: "还没有文件往来",
                        message: state.engineReady
                            ? (state.peers.isEmpty
                                ? "先配对一台设备，再在会话里发送文件"
                                : "在会话里发送或接收文件后显示在这里")
                            : "内核未连接，无法读取文件",
                        actionTitle: state.peers.isEmpty && state.engineReady
                            ? "扫码配对设备" : nil,
                        action: state.peers.isEmpty && state.engineReady
                            ? { showingScan = true } : nil)
                } else {
                    ForEach(state.fileMessages) { message in
                        FileRow(message: message)
                    }
                }
                if let stats = state.fileStats {
                    LabeledContent(
                        "文件占用",
                        value: "\(stats.count) 个 · \(Format.size(stats.bytes))")
                }
            }
            Section("已收文件") {
                if receivedDone.isEmpty {
                    EmptyStateView(title: "暂无已收文件")
                } else {
                    ForEach(receivedDone.prefix(5)) { message in
                        FileRow(message: message)
                    }
                }
            }
            Section("剪贴板历史") {
                if state.clipboardHistory.isEmpty {
                    EmptyStateView(
                        title: "暂无剪贴板记录",
                        message: "与已配对设备同步剪贴板后，记录显示在这里（仅本机保存）")
                } else {
                    ForEach(state.clipboardHistory.prefix(20)) { entry in
                        Button {
                            #if os(iOS)
                            UIPasteboard.general.string = entry.text
                            #elseif os(macOS)
                            NSPasteboard.general.clearContents()
                            NSPasteboard.general.setString(
                                entry.text, forType: .string)
                            #endif
                            state.showNotice("已复制到本机剪贴板")
                        } label: {
                            VStack(alignment: .leading, spacing: 2) {
                                Text(entry.text)
                                    .foregroundStyle(.primary)
                                    .lineLimit(2)
                                Text("\(entry.outgoing ? "发送到" : "来自") \(entry.peerName) · \(Format.timeMs(entry.atMs))")
                                    .font(.caption2)
                                    .foregroundStyle(.secondary)
                            }
                        }
                    }
                    Button("清空剪贴板历史", role: .destructive) {
                        state.clearClipboardHistory()
                    }
                }
            }
        }
        .navigationTitle("文件")
        .refreshable { await state.refresh() }
        .sheet(isPresented: $showingScan) {
            ScanPairView()
                .environmentObject(state)
        }
    }
}

struct FileRow: View {
    @EnvironmentObject private var state: AppState
    let message: ChatMessage

    private var received: Bool { message.senderId != state.myId }
    private var peerLabel: String {
        if message.convId.hasPrefix("g:") {
            let groupId = String(message.convId.dropFirst(2))
            return state.groups.first { $0.id == groupId }?.name ?? "群聊"
        }
        let parts = message.convId.split(separator: ":").map(String.init)
        if parts.count == 2 {
            return state.peerName(parts[0] == state.myId ? parts[1] : parts[0])
        }
        return state.peerName(message.senderId)
    }

    var body: some View {
        NavigationLink {
            FileDetailView(message: message, peerLabel: peerLabel)
        } label: {
            HStack(spacing: 12) {
                Image(systemName: "doc")
                    .foregroundStyle(.primary)
                VStack(alignment: .leading, spacing: 2) {
                    Text(message.fileName ?? Format.kindTag(message.kind))
                        .lineLimit(1)
                    Text("\(received ? "接收" : "发送") · \(peerLabel) · \(Format.fileStateText(message.fileState))")
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                }
                Spacer()
                Text(progressText)
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
        }
    }

    private var progressText: String {
        if let fileId = message.fileId,
           let progress = state.transferProgress[fileId],
           progress.count == 2, progress[1] > 0, message.fileState != 3 {
            return "\(progress[0] * 100 / progress[1])%"
        }
        return Format.timeMs(message.createdAtMs)
    }
}

struct FileDetailView: View {
    @EnvironmentObject private var state: AppState
    let message: ChatMessage
    let peerLabel: String

    var body: some View {
        List {
            Section {
                LabeledContent(
                    "方向", value: message.senderId == state.myId ? "发送" : "接收")
                LabeledContent("对方", value: peerLabel)
                LabeledContent("大小", value: Format.size(message.fileSize))
                LabeledContent("状态", value: Format.fileStateText(message.fileState))
                LabeledContent("时间", value: Format.timeMs(message.createdAtMs))
                if let fileId = message.fileId,
                   let progress = state.transferProgress[fileId],
                   progress.count == 2, progress[1] > 0 {
                    LabeledContent(
                        "进度",
                        value: "\(Format.size(progress[0])) / \(Format.size(progress[1]))")
                }
                if let path = message.filePath, !path.isEmpty {
                    LabeledContent("本机路径") {
                        Text(path)
                            .font(.footnote)
                            .monospaced()
                    }
                } else {
                    Text("文件本体不在本机（未下载或已清理）")
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                }
            }
            Section {
                if let path = message.filePath, !path.isEmpty,
                   FileManager.default.fileExists(atPath: path) {
                    ShareLink(item: URL(fileURLWithPath: path)) {
                        IconLabel(title: "打开 / 分享文件", systemImage: "square.and.arrow.up")
                    }
                    #if os(macOS)
                    Button {
                        NSWorkspace.shared.activateFileViewerSelecting(
                            [URL(fileURLWithPath: path)])
                    } label: {
                        IconLabel(title: "在访达中显示", systemImage: "folder")
                    }
                    #endif
                }
                if message.senderId != state.myId,
                   (message.fileState ?? 0) != 3 {
                    Button {
                        Task { await state.receiveFile(message: message) }
                    } label: {
                        IconLabel(title: "接收 / 重试下载", systemImage: "arrow.down.circle")
                    }
                    if (message.fileState ?? 0) == 2 {
                        Button(role: .destructive) {
                            Task { await state.cancelReceive(message: message) }
                        } label: {
                            IconLabel(title: "取消接收", systemImage: "xmark.circle")
                        }
                    }
                }
            }
        }
        .navigationTitle(message.fileName ?? "文件")
    }
}

/// 群信息：成员、改群名、退群/解散（engine.*Group 真动作）。
struct GroupInfoView: View {
    @EnvironmentObject private var state: AppState
    @Environment(\.dismiss) private var dismiss
    let group: GroupInfo
    @State private var nameDraft = ""
    @State private var showingLeaveConfirm = false
    @State private var showingDissolveConfirm = false

    private var liveGroup: GroupInfo {
        state.groups.first { $0.id == group.id } ?? group
    }

    var body: some View {
        NavigationStack {
            List {
                Section("群名") {
                    HStack {
                        TextField("群名", text: $nameDraft)
                        Button("保存") {
                            Task {
                                await state.renameGroup(
                                    group: liveGroup,
                                    name: nameDraft.trimmingCharacters(
                                        in: .whitespacesAndNewlines))
                            }
                        }
                        .disabled(nameDraft.trimmingCharacters(
                            in: .whitespacesAndNewlines).isEmpty
                            || nameDraft == liveGroup.name)
                    }
                }
                Section("成员（\((liveGroup.memberIds ?? []).count)）") {
                    ForEach(liveGroup.memberIds ?? [], id: \.self) { memberId in
                        HStack {
                            Text(memberId == state.myId
                                ? "\(state.info?.deviceName ?? "本机")（我）"
                                : state.peerName(memberId))
                            Spacer()
                            if memberId != state.myId {
                                Text(state.linkText(peerId: memberId))
                                    .font(.caption)
                                    .foregroundStyle(.secondary)
                            }
                        }
                    }
                }
                Section {
                    Button("退出群聊", role: .destructive) {
                        showingLeaveConfirm = true
                    }
                    Button("解散群聊", role: .destructive) {
                        showingDissolveConfirm = true
                    }
                }
            }
            .navigationTitle(liveGroup.name.isEmpty ? "群聊" : liveGroup.name)
            #if os(iOS)
            .navigationBarTitleDisplayMode(.inline)
            #endif
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("关闭") { dismiss() }
                }
            }
            .onAppear { nameDraft = liveGroup.name }
            .confirmationDialog(
                "退出群「\(liveGroup.name)」？",
                isPresented: $showingLeaveConfirm, titleVisibility: .visible
            ) {
                Button("退出", role: .destructive) {
                    dismiss()
                    Task { await state.leaveGroup(group: liveGroup) }
                }
                Button("取消", role: .cancel) {}
            }
            .confirmationDialog(
                "解散群「\(liveGroup.name)」？全体成员都会收到解散通知。",
                isPresented: $showingDissolveConfirm, titleVisibility: .visible
            ) {
                Button("解散", role: .destructive) {
                    dismiss()
                    Task { await state.dissolveGroup(group: liveGroup) }
                }
                Button("取消", role: .cancel) {}
            }
        }
        #if os(iOS)
        .presentationDetents([.medium, .large])
        #else
        .frame(minWidth: 400, minHeight: 480)
        #endif
    }
}

/// 语音录制（AVAudioRecorder，m4a/AAC）。权限：iOS 需
/// NSMicrophoneUsageDescription（project.yml 已声明），
/// macOS 需麦克风权限（系统弹窗）。录音文件在临时目录，
/// 停止后读数据交 sendData 落 staging 发送。
final class VoiceRecorder {
    private var recorder: AVAudioRecorder?
    private var fileUrl: URL?
    private var startedAt: Date?

    static func requestPermission() async -> Bool {
        #if os(iOS)
        // 部署目标 iOS 17，AVAudioApplication 直接可用；
        // 不留 AVAudioSession.requestRecordPermission
        // （iOS 17 已弃用，新 SDK 移除时 iOS 构建会挂）。
        return await AVAudioApplication.requestRecordPermission()
        #else
        return await withCheckedContinuation { continuation in
            AVCaptureDevice.requestAccess(for: .audio) {
                continuation.resume(returning: $0)
            }
        }
        #endif
    }

    func start() throws {
        #if os(iOS)
        try AVAudioSession.sharedInstance().setCategory(
            .playAndRecord, mode: .default)
        try AVAudioSession.sharedInstance().setActive(true)
        #endif
        let url = FileManager.default.temporaryDirectory
            .appendingPathComponent(
                "littlelaw-voice-\(UUID().uuidString).m4a")
        let settings: [String: Any] = [
            AVFormatIDKey: Int(kAudioFormatMPEG4AAC),
            AVSampleRateKey: 44100,
            AVNumberOfChannelsKey: 1,
            AVEncoderAudioQualityKey: AVAudioQuality.medium.rawValue,
        ]
        let recorder = try AVAudioRecorder(url: url, settings: settings)
        recorder.record()
        self.recorder = recorder
        fileUrl = url
        startedAt = Date()
    }

    /// 停止并返回 (数据, 时长毫秒)；太短（<0.5 秒）返回 nil。
    func stop() -> (data: Data, durationMs: Int64)? {
        guard let recorder, let fileUrl, let startedAt else { return nil }
        recorder.stop()
        self.recorder = nil
        let durationMs = Int64(Date().timeIntervalSince(startedAt) * 1000)
        defer { try? FileManager.default.removeItem(at: fileUrl) }
        guard durationMs >= 500,
              let data = try? Data(contentsOf: fileUrl), !data.isEmpty else {
            return nil
        }
        return (data, durationMs)
    }
}

#if os(iOS)
/// iOS 拍照（UIImagePickerController 相机源）。
/// 权限 NSPhotoLibrary/NSCamera 说明在 project.yml；
/// 无相机（模拟器）时回 nil 并由调用方提示。
struct CameraCaptureView: UIViewControllerRepresentable {
    var onCapture: (Data?) -> Void

    func makeCoordinator() -> Coordinator {
        Coordinator(onCapture: onCapture)
    }

    func makeUIViewController(context: Context) -> UIImagePickerController {
        let picker = UIImagePickerController()
        picker.sourceType = UIImagePickerController
            .isSourceTypeAvailable(.camera) ? .camera : .photoLibrary
        picker.delegate = context.coordinator
        return picker
    }

    func updateUIViewController(
        _ uiViewController: UIImagePickerController, context: Context
    ) {}

    final class Coordinator: NSObject, UIImagePickerControllerDelegate,
        UINavigationControllerDelegate {
        var onCapture: (Data?) -> Void

        init(onCapture: @escaping (Data?) -> Void) {
            self.onCapture = onCapture
        }

        func imagePickerController(
            _ picker: UIImagePickerController,
            didFinishPickingMediaWithInfo info: [UIImagePickerController.InfoKey: Any]
        ) {
            let image = info[.originalImage] as? UIImage
            onCapture(image?.jpegData(compressionQuality: 0.85))
        }

        func imagePickerControllerDidCancel(
            _ picker: UIImagePickerController
        ) {
            onCapture(nil)
        }
    }
}
#endif
