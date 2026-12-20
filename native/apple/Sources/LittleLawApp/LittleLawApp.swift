import LittleLawUI
import SwiftUI

/// App 入口。macOS 可 `swift run LittleLawApp` 预览三栏骨架；
/// iOS 需在 Xcode 建 App target 引用 LittleLawUI 并复用本入口文件，
/// SPM executableTarget 不能直接产出 iOS .app（见 README 真机步骤）。
///
/// 未验证：无 Xcode 环境编写，未编译、未真机运行。
@main
struct LittleLawApp: App {
    @StateObject private var state = AppState()
    @Environment(\.scenePhase) private var scenePhase

    var body: some Scene {
        WindowGroup {
            RootView()
                .environmentObject(state)
                .task {
                    // 传真设备名（iOS 通用名也优于内核自动名
                    // 「苹果-Unknown」）；AppState 内还有兜底。
                    await state.start(
                        dataDirectory: Self.dataDirectory,
                        deviceName: DeviceIdentity.name)
                }
                // transport 前后台策略在 AppState.handleScenePhase：
                // iOS 后台停 tick drain、回前台 pollEvents+重扫+刷新。
                .onChange(of: scenePhase) { _, phase in
                    Task {
                        await state.handleScenePhase(isActive: phase == .active)
                    }
                }
        }
        #if os(macOS)
        // macOS 设置场景与左栏「设置」分区共用同一视图；
        // 菜单栏/托盘、开机自启、全局快捷键待桌面联调阶段补。
        Settings {
            SettingsView()
                .environmentObject(state)
                .frame(minWidth: 420, minHeight: 480)
        }
        #endif
    }

    /// 数据目录：iOS 沙盒 Documents/LittleLaw，
    /// macOS ~/Library/Application Support/LittleLaw。
    /// 身份三文件与 littlelaw.db 由内核在此目录内加载/创建，
    /// 与 Flutter 版同格式直读（旧数据迁移靠内核兼容，不靠壳搬运）。
    private static var dataDirectory: URL {
        let fileManager = FileManager.default
        #if os(iOS)
        let base = fileManager.urls(for: .documentDirectory, in: .userDomainMask).first
        #else
        let base = fileManager.urls(
            for: .applicationSupportDirectory, in: .userDomainMask).first
        #endif
        let directory = (base ?? fileManager.temporaryDirectory)
            .appendingPathComponent("LittleLaw", isDirectory: true)
        try? fileManager.createDirectory(
            at: directory, withIntermediateDirectories: true)
        return directory
    }
}
