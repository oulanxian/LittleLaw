import LittleLawCore
import SwiftUI

/// 会话行（工作台最近协作与消息页共用）。
struct ConversationRow: View {
    let summary: ConversationSummary

    var body: some View {
        NavigationLink {
            ChatView(summary: summary)
        } label: {
            HStack(spacing: 12) {
                VStack(alignment: .leading, spacing: 2) {
                    Text(summary.fileName ?? summary.text ?? "会话")
                        .lineLimit(1)
                    if let atMs = summary.atMs, atMs > 0 {
                        Text(Date(timeIntervalSince1970: Double(atMs) / 1000)
                            .formatted(date: .abbreviated, time: .shortened))
                            .font(.footnote)
                            .foregroundStyle(.secondary)
                    }
                }
                Spacer()
                if let unread = summary.unread, unread > 0 {
                    Text("\(unread)")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
            }
        }
    }
}

/// 消息页：私聊/群聊会话列表。小圈子私聊定位，不做频道/大群运营，
/// 因此没有频道、文件夹、全部/未读之类标签（减法定版）。
struct MessagesView: View {
    @EnvironmentObject private var state: AppState

    var body: some View {
        List {
            if state.conversations.isEmpty {
                EmptyStateView(
                    title: "暂无会话",
                    message: "到设备页选一台设备开始发消息")
            } else {
                ForEach(state.conversations) { summary in
                    ConversationRow(summary: summary)
                }
            }
        }
        .navigationTitle("消息")
    }
}

/// 聊天页骨架：消息列表与输入框占位。
/// 富文本/媒体/反应/编辑/阅后即焚待 sync 事件与 store.listMessages
/// 联调后填充；我方气泡染皮肤氛围，对方气泡系统灰。
struct ChatView: View {
    @EnvironmentObject private var state: AppState
    let summary: ConversationSummary
    @State private var draft = ""

    var body: some View {
        VStack(spacing: 0) {
            ScrollView {
                EmptyStateView(
                    title: "消息记录待联调",
                    message: "接 store.listMessages 后在此呈现")
            }
            HStack(spacing: 8) {
                TextField("输入消息", text: $draft, axis: .vertical)
                    .textFieldStyle(.roundedBorder)
                Button("发送") {
                    // TODO: sync.sendText{peerId,text}，peerId 由 convId 反查。
                    draft = ""
                }
                .disabled(draft.trimmingCharacters(in: .whitespaces).isEmpty)
            }
            .padding(12)
            .liquidGlass(cornerRadius: 0)
        }
        .navigationTitle("聊天")
        #if os(iOS)
        .navigationBarTitleDisplayMode(.inline)
        #endif
    }
}

/// 文件页：传输任务 / 已收文件 / 剪贴板历史，与设备面板互通。
/// 数据待 transfer progress 事件与 store.listFileMessages 联调。
struct FilesView: View {
    var body: some View {
        List {
            Section("传输任务") {
                EmptyStateView(title: "暂无传输任务")
            }
            Section("已收文件") {
                EmptyStateView(
                    title: "暂无已收文件",
                    message: "收到的文件会按设备归档在这里")
            }
            Section("剪贴板历史") {
                EmptyStateView(title: "暂无剪贴板记录")
            }
        }
        .navigationTitle("文件")
    }
}
