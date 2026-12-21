// swift-tools-version: 5.9
// LittleLaw Apple 壳（iOS / macOS 共用 Swift 代码）。
//
// 未验证声明：本 Package 在无 Xcode/Swift 的环境中编写，未经 swiftc
// 编译、未经真机运行。首次在 Mac 上打开时请先 `swift build` 逐个
// 修正导入与链接问题，再谈功能。详见 README.md「未验证项」。
//
// 链接方式：CLlcore / CLlwebrtc 是 systemLibrary，modulemap
// 直指仓库内 native/llcore/include/llcore.h 与
// native/llwebrtc/include/llrtc.h（共同契约，不复制头文件，避免漂移）。
// 静态库 libllcore.a / libllwebrtc.a 由 build.sh 用 cargo
// 交叉编译后放进 Libs/<triple>/，并生成
// Libs/llcore.xcframework / Libs/llwebrtc.xcframework
// 供 Xcode App target 嵌入。
// SPM 本身不负责找 .a：`swift build`（macOS）需先跑 ./build.sh core，
// 并让链接器能找到库，例如：
//   LIBRARY_PATH="$PWD/Libs/aarch64-apple-darwin" swift build
// iOS 真机/模拟器构建走 Xcode App target + XCFramework，不走 swift build。
import PackageDescription

let package = Package(
    name: "LittleLawApple",
    platforms: [
        // 部署目标取 iOS 17 / macOS 14：@Observable、NavigationSplitView
        // 稳定可用。液态玻璃 .glassEffect 是 iOS 26 / macOS 26 API，
        // 代码里用 #available 守卫 + 系统材质 fallback，不抬部署目标。
        .iOS(.v17),
        .macOS(.v14),
    ],
    products: [
        .library(name: "LittleLawCore", targets: ["LittleLawCore"]),
        .library(name: "LittleLawUI", targets: ["LittleLawUI"]),
        // macOS 可执行入口（swift run LittleLawApp 预览三栏骨架）。
        // iOS App 必须在 Xcode 里建 App target 引用 LittleLawUI，
        // SPM executableTarget 不能直接产出 iOS .app。见 README。
        .executable(name: "LittleLawApp", targets: ["LittleLawApp"]),
    ],
    targets: [
        // C ABI 头的 systemLibrary 包装。modulemap 里 header 路径相对
        // Sources/CLlcore/，指向 ../../../llcore/include/llcore.h。
        // link "llcore" 只是声明库名，搜索路径由 build.sh / Xcode 提供。
        .systemLibrary(
            name: "CLlcore",
            path: "Sources/CLlcore"
        ),
        // llwebrtc C ABI（llrtc.h）同法包装：远控/通话
        // PeerConnection 媒体轨（LlRtcPeer）。
        .systemLibrary(
            name: "CLlwebrtc",
            path: "Sources/CLlwebrtc"
        ),
        // Swift 包装层：engine create/call/close 的 async 桥、事件分发、
        // 错误码映射。不依赖 SwiftUI，可单独单测。
        .target(
            name: "LittleLawCore",
            dependencies: ["CLlcore", "CLlwebrtc"],
            linkerSettings: [
                // 只链 libllwebrtc.a：它内含 llcore/llcrypto/std，
                // 且 Apple 目标在 llwebrtc 内重导出 Swift 调用的
                // llcore C 入口；再链 libllcore.a 会 duplicate
                // symbol（新版 ld 已忽略 -multiply_defined）。
                .linkedLibrary("llwebrtc"),
                // llcore 静态库内含 rusqlite bundled SQLite 与 ring，
                // Apple 平台通常还需链接系统框架；以下为预估清单，未验证，
                // 链接报错时按 ld 提示增删（常见还有 Security/CoreFoundation）。
                .linkedFramework("Security", .when(platforms: [.iOS, .macOS])),
                .linkedFramework("CoreFoundation", .when(platforms: [.iOS, .macOS])),
            ]
        ),
        // SwiftUI 界面：原创信息架构 工作台/设备/消息/文件/协助/设置。
        .target(
            name: "LittleLawUI",
            dependencies: ["LittleLawCore"],
            linkerSettings: [
                // H264 硬编/硬解（VideoToolbox/CoreMedia/
                // CoreVideo）与通话采集播放（AVFoundation）。
                // import 已在源码内，显式声明链接防 Xcode
                // App target 链接期缺框架符号。
                .linkedFramework("ScreenCaptureKit", .when(platforms: [.macOS])),
                .linkedFramework("VideoToolbox", .when(platforms: [.iOS, .macOS])),
                .linkedFramework("CoreMedia", .when(platforms: [.iOS, .macOS])),
                .linkedFramework("CoreVideo", .when(platforms: [.iOS, .macOS])),
                .linkedFramework("AVFoundation", .when(platforms: [.iOS, .macOS])),
            ]
        ),
        .executableTarget(
            name: "LittleLawApp",
            dependencies: ["LittleLawUI", "LittleLawCore"]
        ),
        // ReplayKit Broadcast Upload Extension 的源码占位。
        // 注意：SPM target 不能直接产出 .appex；真机时在 Xcode 建
        // Broadcast Upload Extension target，把 SampleHandler.swift
        // 加入该 target（或引用本 target 的源码），见 README。
        // 非 iOS 平台上文件内容被 #if os(iOS) 全部排除，为空 target。
        .target(
            name: "LittleLawBroadcast",
            dependencies: ["LittleLawCore"]
        ),
        .testTarget(
            name: "LittleLawCoreTests",
            dependencies: ["LittleLawCore"]
        ),
    ]
)
