# LittleLaw Apple 壳（iOS / macOS Swift 骨架）

方案依据：`~/workspace/your_files/LittleLaw-原生分端与远控方案.md` §3（原创信息架构）/ §5（远程控制）。
内核契约：`native/llcore/include/llcore.h`（C ABI v5，四端共同契约，本目录不复制头文件）。

## 未验证声明（先读）

本骨架在**无 Xcode、无 Swift、无 cargo** 的环境中编写：

- **未编译**：没有任何 Swift 文件被 swiftc 检查过，语法靠人工核对括号与结构。
  `.glassEffect`、ReplayKit 回调签名、SPM systemLibrary 链接方式等
  按 SDK 记忆编写，首次在 Mac 上编译大概率要逐个修正。
- **未真机运行**：UI 效果、液态玻璃、tab/三栏布局、扩展安装均未实测。
- **未联网联调**：transport 配置已在代码层启用（engine create 带
  `transport{enabled,discoveryEnabled,rendezvousUrl,...}`，设置页可填
  中转 URL 并持久化到 UserDefaults，状态认 engine.info 的
  transportRunning/rendezvousConnected/onlinePeerIds），但未编译、
  未真机联网验证，配对/消息真投递是否跑通要等真机联调确认。
- build.sh 从未成功跑完过，只做了工具存在性检查与命令编排。

## 目录结构

```
native/apple/
├── Package.swift                 # SPM：CLlcore / CLlwebrtc / LittleLawCore / LittleLawUI /
│                                 # LittleLawApp(macOS 可执行) / LittleLawBroadcast
├── build.sh                      # cargo 交叉编译 + XCFramework + swift build 入口
├── Sources/
│   ├── CLlcore/module.modulemap  # 直指 ../../../llcore/include/llcore.h
│   ├── CLlwebrtc/module.modulemap # 直指 ../../../llwebrtc/include/llrtc.h
│   ├── LittleLawCore/            # Swift 包装层（不依赖 SwiftUI）
│   │   ├── Engine.swift          # engine create/call/close async 桥、事件分发
│   │   ├── LlcoreError.swift     # 错误码映射（LLCORE_* -> Swift enum）
│   │   ├── JSONValue.swift       # JSON 透传值 + EngineEvent
│   │   ├── Models.swift          # EngineInfo/Peer/会话摘要 + 强类型方法
│   │   ├── LlRtcPeer.swift       # llwebrtc PeerConnection 封装（回调桥/线程安全）
│   │   ├── WebRtcSignaling.swift # webrtc.iceServers + remote.webrtc*/call.local*
│   │   ├── TransportSettings.swift # transport 配置/UserDefaults/状态
│   │   └── ScreenShare.swift     # 协助能力上限 + 标注模型
│   ├── LittleLawUI/              # SwiftUI 界面（双平台共用）
│   │   ├── RootView.swift        # iOS 五 tab / macOS 两栏，条件编译
│   │   ├── AppState.swift        # 全局状态、引擎启动、事件/tick 循环
│   │   ├── Theme.swift           # 皮肤（只染氛围）、液态玻璃守卫、空状态
│   │   ├── WorkbenchDevicesViews.swift   # 工作台 + 设备 + 设备详情
│   │   ├── MessagesFilesViews.swift      # 消息 + 聊天（媒体/语音）+ 文件
│   │   └── AssistSettingsViews.swift     # 协助（含公网远控）+ 设置（备份/恢复）
│   │   ├── CallViews.swift       # 通话界面 + 远控画面/输入区
│   │   ├── H264Codec.swift       # VideoToolbox H264 硬编/硬解（Annex-B）
│   │   └── WebRtcCoordinator.swift # 远控/通话 WebRTC 协调（远控只走 H264；通话回退 JPEG/PCM）
│   ├── LittleLawApp/LittleLawApp.swift   # @main 入口（macOS 可 swift run）
│   └── LittleLawBroadcast/SampleHandler.swift  # ReplayKit 扩展占位（仅 iOS 编译）
├── Support/
│   ├── App-Info.plist                   # 本地网络权限说明键增补模板
│   ├── BroadcastExtension-Info.plist    # 扩展 Info.plist 模板
│   └── LittleLaw.entitlements           # App Group + 组播 entitlement 模板
└── Tests/LittleLawCoreTests/EngineTests.swift
```

## 设计要点（定版结论的落点）

- **原创信息架构**：工作台 / 设备 / 消息 / 文件 / 协助 / 设置。
  iOS 底部 tab 五项（工作台/设备/消息/文件/设置），协助从工作台
  快捷动作与设备详情双入口进；macOS 三栏左导航六项全放，
  不照搬移动首页。聊天是设备协作的一种动作，入口在设备详情内。
- **皮肤只染氛围**：背景晕染、个人卡、我方气泡；图标 SF Symbols
  线性、无背景、不跟皮肤变色。快捷动作只排一排；空状态无大图标，
  简洁文字 + 动作。
- **液态玻璃**：iOS 26 / macOS 26 用系统 `.glassEffect`，
  `#available` 守卫 + `.ultraThinMaterial` fallback，部署目标
  保持 iOS 17 / macOS 14，不自绘毛玻璃。
- **事件模型**：ABI v5 **没有 C 事件回调**，事件嵌在每次
  `llcore_engine_call` 的 outcome.events 里。包装层解析后分发给
  AsyncStream 订阅者与闭包回调；配对请求另有
  `pairing.pendingRequests` 回放，启动/回前台主动拉，
  防「订阅晚到丢弹窗」。
- **transport**：默认启用内核真节点（局域网发现开、中转预填官方
  `wss://littlelaw.joywiki.cc:9443/ws`，主动清空后尊重空值），
  设置页「网络与中转」可改启用/发现/中转 URL，保存即持久化并重建
  引擎生效；工作台与设置页展示在线台数与中继连接（数据源
  engine.info，不拿配置值冒充）。iOS 后台停 tick drain、回前台
  pollEvents 收割 + rescanDiscovery 重扫；后台送达靠中转离线邮箱。
- **探长重试**：call 先给 64KiB 缓冲，`ERR_BUFFER` 后以逐字节
  相同 request 立即重试（内核回放缓存、不重复副作用）；
  整段在串行队列内完成，期间不插入其他请求。
- **iOS 看屏指导上限**：iOS 系统禁止注入触控/按键，被控只能
  ReplayKit 共享画面 + 主控方标注/语音指导，操作由机主本人完成。
  iOS 采集应用内画面，锁屏后暂停。
- **macOS 协助** 在协助页或授权窗检查「屏幕录制」和「辅助功能」。
  ScreenCaptureKit 采集主显示器，画面经 WebRTC H264 发送。
  仅在对方获准操作且具备辅助功能权限时，使用 CGEvent 处理键鼠。
  仅查看不会授予操作、剪贴板或文件权限。关闭会话窗口会收起画面，
  结束共享请使用「断开」。

## 构建（Mac 上）

```sh
cd native/apple
./build.sh core          # cargo 交叉编译 llcore+llwebrtc 四个 Apple target
./build.sh mac           # + swift build（macOS 骨架预览）
./build.sh test          # + swift test
./build.sh xcframework   # 打 Libs/llcore.xcframework + llwebrtc.xcframework
./build.sh ios           # 打印 iOS 真机步骤（无 .xcodeproj）
```

SwiftPM 链接 macOS 客户端和测试时需要找到 `libllwebrtc.a`（包含 llcore 入口）。
在 `native/apple` 下手动运行时请使用 `swift test -Xlinker "-L$PWD/Libs/<host-triple>"`，
将 `<host-triple>` 替换为 `aarch64-apple-darwin` 或 `x86_64-apple-darwin`。

## iOS 真机步骤

1. `./build.sh xcframework`。
2. Xcode 新建 iOS App 工程（SwiftUI 生命周期），部署目标 iOS 17。
3. 把本目录作为本地 Swift Package 加入工程，App target 依赖
   `LittleLawUI`；`Libs/llcore.xcframework` 加入 App target
   （静态库选 Do Not Embed）。
4. App 入口复用 `Sources/LittleLawApp/LittleLawApp.swift`
   （删掉 Xcode 模板自带的 @main，避免重复入口）。
5. 新建 Broadcast Upload Extension target，把
   `Sources/LittleLawBroadcast/SampleHandler.swift` 加入该 target，
   Info.plist 参考 `Support/BroadcastExtension-Info.plist`
   （`NSExtensionPrincipalClass` 的模块名与扩展 target 一致）。
6. 主 App 与扩展配同一 App Group（`Support/LittleLaw.entitlements`
   为模板，group id 改成开发者后台注册的真实值）。
7. 把 `Support/App-Info.plist` 的 `NSLocalNetworkUsageDescription`
   合并进主 App Info.plist（本地网络权限说明；发现走自有 UDP 组播、
   不用 Bonjour，不加 `NSBonjourServices`）。
8. 组播发现需要 `com.apple.developer.networking.multicast`
   entitlement，须向 Apple 申请批准；未批前先从 entitlements
   删掉该项再签名，局域网发现靠广播/单播探测降级（待联调确认）。
9. 真机签名运行，先验证：引擎启动、身份指纹显示、空列表空状态、
   五 tab 切换、协助入口双路径；再验证本地网络弹窗、局域网发现、
   设置页填中转 URL 后中继连接状态与消息投递。

## 未验证项清单

| 项 | 状态 | 首次验证方式 |
|---|---|---|
| Swift 语法/类型 | 未编译，人工核对 | Mac 上 `./build.sh mac` 看报错逐个修 |
| `.glassEffect` 签名 | 按 iOS 26 SDK 记忆 | Xcode 26 SDK 头文件核对 |
| CLlcore modulemap 相对路径 | 未验证 SPM 是否接受 `../../../` | `swift build` 看 module 导入报错 |
| libllcore.a 链接（含 ring/rusqlite 系统框架清单） | 预估 Security/CoreFoundation | ld 报错按提示增删 Package.swift |
| cargo Apple target 交叉编译 | 未跑（无 cargo/Xcode） | `./build.sh core` |
| XCFramework 打包与 Xcode 嵌入 | 未跑 | `./build.sh xcframework` + 真机工程 |
| 引擎本地链路（info/allPeers/pending） | 代码已接，未运行 | `swift test` + macOS 预览看首屏 |
| transport 配置/状态/前后台 | 代码已接，未编译未联网 | 真机看发现/中继状态/消息投递，改中转 URL 后重启引擎是否生效 |
| 扫码配对 | 已接：AVFoundation 相机 + LLQ3 分片收集/重组 + 粘贴兜底 + 我的二维码轮播；offer 入账后中转/直连回传 answer，应答码兜底。未真机验证 | 真机双机扫码（含分片帧）+ 粘贴引导码 |
| 聊天富文本/反应/编辑/删除/搜索/收藏/置顶 | 已接 facade（entities 与 Dart 互通）；本地收藏/置顶存 UserDefaults。未编译验证 | 真机与现版互发富文本/反应/编辑 |
| 群聊建群/成员/改名/退群/解散 | 已接 engine.*Group。未编译验证 | 真机建群与现版互通 |
| 发文件/接收/进度/打开分享 | 已接 transfer + ShareLink。未真机验证 | 真机互传大文件看进度 |
| 剪贴板同步 | 已接发送+接收落本机剪贴板+本地历史。未真机验证 | 双机互同步 |
| 语音/视频通话 | 信令 call.* + WebRTC 媒体轨（callActions 建 PC，H264 硬编/硬解 + PCM16，ICE 经 webrtc.iceServers）；接通前/8 秒无连接回退 call.sendMediaFrame JPEG/PCM 信令帧。未编译未真机验证 | 真机双机联调音质/延迟/回退 |
| 协助远控 | 信令/授权/输入/标注 + 公网远控全接；已配对会话 WebRTC H264 媒体轨（被控 offer/主控 answer，输入优先 DataChannel ll-input/ll-pointer，本地复核权限门控），编解码持续失败自恢复并界面/日志报错、8 秒无连接判定失败，均不回退 JPEG；公网远控无 webrtc 信令，画面不可用并如实报错。未编译未真机验证 | 真机联调帧率/权限/失败诊断 |
| llrtc.h 签名对照 | LlRtcPeer 按契约 + llwebrtc ffi.rs 实现推定类型（event_cb NUL JSON、media_cb 九参、duration/sampleRate uint32），llrtc.h 落地后须逐项对照 | 头文件落地后 diff 本文件 C 调用 |
| libllwebrtc.a 链接 | build.sh 四 target 同编 llwebrtc 并打 XCFramework；系统框架 VideoToolbox/CoreMedia/CoreVideo/AVFoundation 已在 Package.swift 与 project.yml 声明 | `./build.sh xcframework` + ld 报错核对 |
| App 图标 | 现版 base64 源解码生成 AppIcon/AppIconMac，package.sh 自动解码 | 打包后看主屏/Dock 图标 |
| ReplayKit 扩展安装与推流 | 占位计数丢帧，未推流 | 真机建扩展 target 后实测内存与帧率 |
| 备份/恢复 | 壳侧数据目录导出/导入（停引擎拷贝、恢复留底回滚）已接，未真机验证 | 真机导出后删数据再恢复核对身份 |
| macOS 共享和操作权限 | 已接入，待真机测试 | 拒绝录屏、仅查看、授权操作、拖动时断开和重连 |
| macOS 托盘/自启/快捷键 | 未实现 | 桌面联调阶段 |
| 组播 entitlement 与本地网络权限 | 模板，未申请未实测 | Apple 申请 + 真机发现测试 |

## 打包（iOS 未签名 IPA / macOS .app）

工程不手工建：`App/project.yml`（XcodeGen spec）定义 iOS App
`LittleLaw`、Broadcast 扩展、macOS App `LittleLawMac` 三个 target，
依赖本目录本地 Swift Package 的 `LittleLawUI`，入口复用
`Sources/LittleLawApp/LittleLawApp.swift`，生成的
`App/LittleLaw.xcodeproj` 不入库。

```sh
brew install xcodegen
bash package.sh all   # dist/LittleLaw-unsigned.ipa
                      # dist/LittleLaw-macOS-unsigned.zip
```

签名边界：IPA **未签名**，需 AltStore/Sideloadly 重签（免费账号
7 天过期）或 Xcode 选 Team 正式签名才能装真机，重签会剥掉
App Group/组播 entitlements；macOS .app 仅 ad-hoc 签名、未公证，
下载后首次打开需右键「打开」或去 quarantine。正式签名补
`Support/LittleLaw.entitlements`（组播需 Apple 批准）。

**未验证**：`project.yml`/`package.sh` 编写环境无 Xcode/XcodeGen，
只做过 YAML/`bash -n` 静态检查，未真生成工程、未真打包；首次
Mac/CI 运行按报错修正（本地包引用、LIBRARY_SEARCH_PATHS、
扩展 Info.plist 生成是重点）。

## CI 云编译（GitHub Actions）

`.github/workflows/native-apple.yml`：macOS runner 上交叉编译
llcore + XCFramework → `swift build` + `swift test`（已在远程
跑通）→ 装 XcodeGen 后 `bash package.sh all`，上传三个 artifact：
`littlelaw-ios-unsigned-ipa`、`littlelaw-macos-unsigned-app`、
`llcore-xcframework-unsigned`。真机正式签名需开发者证书与
provisioning profile 走 Secrets，尚未接入。

**启用方法**：workflow 文件 Muse 的 GitHub App 无写入权限，
改动需用户本人 commit + push（或 GitHub 网页粘贴）。无需 Secrets。

<!-- 3.1.0: Apple 只链 libllwebrtc.a(内含 llcore 符号锚点),防双 Rust 静态库 duplicate symbol。 -->
