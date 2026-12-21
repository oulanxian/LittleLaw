import SwiftUI

/// 皮肤：只染氛围——背景晕染、个人卡、我方气泡。
/// 图标是普通线性 SF Symbols、无背景、不跟皮肤变色（定版审美）。
/// 不要把皮肤色用在按钮底、图标底、tab 选中底等功能元素上，
/// 那正是已否掉的高饱和塑料感来源。
public enum Skin: String, CaseIterable, Identifiable, Sendable {
    case plain = "素净"
    case iceBlue = "冰蓝"
    case warmGray = "暖灰"

    public var id: String { rawValue }

    /// 背景氛围色（低透明度晕染用，不是大面积实色背景）。
    var ambient: Color {
        switch self {
        case .plain: return Color.secondary
        case .iceBlue: return Color(red: 0.45, green: 0.65, blue: 0.90)
        case .warmGray: return Color(red: 0.75, green: 0.65, blue: 0.55)
        }
    }

    /// 个人卡氛围色。
    var personalCard: Color { ambient.opacity(0.18) }

    /// 我方消息气泡氛围色（对方气泡保持系统灰，不染）。
    var ownBubble: Color { ambient.opacity(0.25) }
}

private struct SkinKey: EnvironmentKey {
    static let defaultValue: Skin = .plain
}

extension EnvironmentValues {
    var skin: Skin {
        get { self[SkinKey.self] }
        set { self[SkinKey.self] = newValue }
    }
}

extension View {
    /// 页面背景：系统背景 + 顶部一层淡淡的皮肤晕染。
    /// 晕染只做氛围，浓度压低，避免满屏花哨。
    func ambientBackground(skin: Skin) -> some View {
        background {
            ZStack {
                Color.clear
                LinearGradient(
                    colors: [skin.ambient.opacity(0.14), Color.clear],
                    startPoint: .top,
                    endPoint: .center)
            }
            .ignoresSafeArea()
        }
    }

    /// 液态玻璃：iOS 26 / macOS 26 用系统 .glassEffect，
    /// 低版本 fallback 到系统材质（.ultraThinMaterial）。
    /// 用系统原生材质而非自绘毛玻璃——Flutter 版玻璃灰闪的教训。
    /// 未验证：.glassEffect 签名按 iOS 26 SDK 记忆编写，
    /// 首次在 Xcode 编译时若签名不符，以 SDK 头文件为准修正。
    @ViewBuilder
    func liquidGlass(cornerRadius: CGFloat = 16) -> some View {
        if #available(iOS 26.0, macOS 26.0, *) {
            glassEffect(.regular, in: RoundedRectangle(cornerRadius: cornerRadius))
        } else {
            background(.ultraThinMaterial, in: RoundedRectangle(cornerRadius: cornerRadius))
        }
    }

    /// 液态玻璃胶囊（聊天输入栏）：iOS 26 / macOS 26 系统
    /// glassEffect 胶囊，低版本 ultraThinMaterial 胶囊 + 描边。
    @ViewBuilder
    func liquidGlassCapsule() -> some View {
        if #available(iOS 26.0, macOS 26.0, *) {
            glassEffect(.regular, in: Capsule())
                .overlay {
                    Capsule().strokeBorder(
                        Color.primary.opacity(0.08), lineWidth: 1)
                }
        } else {
            background(.ultraThinMaterial, in: Capsule())
                .overlay {
                    Capsule().strokeBorder(
                        Color.primary.opacity(0.12), lineWidth: 1)
                }
                .shadow(color: Color.black.opacity(0.08), radius: 6, y: 2)
        }
    }
}

/// 连接模式徽标：色点 + 中文名，让用户一眼知道当前走
/// 局域网直连 / P2P / 中继 / 离线排队（route 契约，
/// 见 Peer.route）。颜色只表状态，不染皮肤。
struct RouteBadge: View {
    let route: String
    let label: String
    var compact: Bool = false

    var body: some View {
        HStack(spacing: 4) {
            Circle()
                .fill(dotColor)
                .frame(width: compact ? 6 : 7, height: compact ? 6 : 7)
            Text(label)
                .font(compact ? .caption2 : .caption)
                .foregroundStyle(.secondary)
                .lineLimit(1)
        }
        .padding(.horizontal, compact ? 0 : 7)
        .padding(.vertical, compact ? 0 : 3)
        .background(
            compact ? Color.clear : Color.secondary.opacity(0.10),
            in: Capsule())
        .accessibilityLabel("连接模式：\(label)")
    }

    private var dotColor: Color {
        switch route {
        case "lan", "direct": return .green
        case "p2p": return .blue
        case "relay", "mailbox": return .orange
        default: return Color.secondary.opacity(0.6)
        }
    }
}

/// 空状态：简洁文字 + 可选动作，不放大图标（定版减法）。
struct EmptyStateView: View {
    let title: String
    var message: String?
    var actionTitle: String?
    var action: (() -> Void)?

    var body: some View {
        VStack(spacing: 8) {
            Text(title)
                .font(.headline)
            if let message {
                Text(message)
                    .font(.subheadline)
                    .foregroundStyle(.secondary)
                    .multilineTextAlignment(.center)
            }
            if let actionTitle, let action {
                Button(actionTitle, action: action)
                    .padding(.top, 4)
            }
        }
        .frame(maxWidth: .infinity)
        .padding(.vertical, 32)
        .padding(.horizontal, 24)
    }
}

/// 线性图标行：SF Symbol 无背景、不染皮肤色，颜色走系统前景。
struct IconLabel: View {
    let title: String
    let systemImage: String

    var body: some View {
        Label {
            Text(title)
        } icon: {
            Image(systemName: systemImage)
                .foregroundStyle(.primary)
        }
    }
}
