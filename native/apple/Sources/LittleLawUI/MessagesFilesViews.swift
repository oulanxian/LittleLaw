import LittleLawCore
import SwiftUI
import UniformTypeIdentifiers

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

/// 消息页：私聊/群聊会话列表（真数据）。小圈子私聊定位，
/// 不做频道/文件夹/全部/未读标签（减法定版）。
struct MessagesView: View {
    @EnvironmentObject private var state: AppState

    var body: some View {
        List {
            if state.conversations.isEmpty {
                EmptyStateView(
                    title: "还没有会话",
                    message: state.engineReady
                        ? "配对设备后，这里会出现会话"
                        : "内核未连接，无法读取会话")
            } else {
                ForEach(state.conversations) { item in
                    ConversationRow(item: item)
                }
            }
        }
        .navigationTitle("消息")
        .refreshable { await state.refresh() }
    }
}

/// 聊天页：store.listMessages 真记录 + sync.sendText/sendGroupText
/// 真落库投递 + transfer.sendFile 附件。发送失败保留输入并报原因，
/// 不假装已发送；所见气泡从 store 重拉，即落库结果。
struct ChatView: View {
    @EnvironmentObject private var state: AppState
    let item: ConversationItem
    @State private var messages: [ChatMessage] = []
    @State private var loadError: String?
    @State private var draft = ""
    @State private var sending = false
    @State private var showingFileImporter = false

    var body: some View {
        VStack(spacing: 0) {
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
                            MessageBubble(message: message, item: item)
                                .id(message.msgId)
                        }
                    }
                    .padding(12)
                }
                .onChange(of: messages.count) { _, _ in
                    if let last = messages.last {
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
    }

    private var inputBar: some View {
        HStack(spacing: 8) {
            Button {
                showingFileImporter = true
            } label: {
                Image(systemName: "plus")
                    .foregroundStyle(.primary)
            }
            .accessibilityLabel("发送文件")
            .disabled(sending || !state.engineReady)
            TextField("发消息…", text: $draft, axis: .vertical)
                .textFieldStyle(.roundedBorder)
                .lineLimit(1...4)
            Button(sending ? "发送中" : "发送") {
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
                Text(metaText)
                    .font(.caption2)
                    .foregroundStyle(
                        message.sendState == 2 && mine ? Color.red : Color.secondary)
            }
            .frame(maxWidth: .infinity, alignment: mine ? .trailing : .leading)
        }
    }

    @ViewBuilder
    private var bubbleContent: some View {
        if message.isFileLike {
            VStack(alignment: .leading, spacing: 2) {
                HStack(spacing: 8) {
                    Image(systemName: "doc")
                        .foregroundStyle(.primary)
                    Text(fileTitle)
                        .font(.subheadline)
                        .lineLimit(2)
                }
                Text(fileMeta)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                if let text = message.text, !text.isEmpty {
                    Text(text)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 9)
            .background(
                mine ? state.skin.ownBubble : Color.secondary.opacity(0.12),
                in: RoundedRectangle(cornerRadius: 14))
        } else {
            Text(message.text ?? "")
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
                            ? "在会话里发送或接收文件后显示在这里"
                            : "内核未连接，无法读取文件")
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
                EmptyStateView(
                    title: "暂无剪贴板记录",
                    message: "本机未保存剪贴板历史；剪贴板只在已配对设备间加密同步")
            }
        }
        .navigationTitle("文件")
        .refreshable { await state.refresh() }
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
        }
        .navigationTitle(message.fileName ?? "文件")
    }
}
