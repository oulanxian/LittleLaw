# LittleLaw Android 原生壳(Compose)

Kotlin + Jetpack Compose 原生壳,共用 Rust 内核 `native/llcore`(C ABI v5,
`llcore_engine_*` 门面)。方案见 `workspace/your_files/LittleLaw-原生分端与远控方案.md`
§3(原创信息架构)/§5(远程控制)。Flutter 现版在验收前继续维护发版。

## 状态:功能已接通,真机未验证

扫码配对、聊天/群/文件/剪贴板、通话、远控画面、公网临时协助、
备份恢复、通知均已接 facade(见下)。Kotlin/Compose 已用
Kotlin 2.0.21 + Compose 编译插件对真实依赖 AAR 全量编译通过,
JNI 桥已用 NDK clang 编译通过,资源已用 aapt2 编译/链接通过;
但 Gradle 全量构建在本机因出口代理重置 Java TLS 未跑通
(CI 云编译为准),真机行为仍未验证,不要当作可用版本。

已落地的骨架:

- Gradle 工程:`settings/build.gradle.kts` + `app` 模块,Compose Material3,
  minSdk 26 / compile·targetSdk 35,applicationId 与现版相同
  (`dev.littlelaw.littlelaw`,覆盖安装延续),namespace 独立。
- JNI 薄层:Kotlin `external fun`(`core/LlCore.kt`)+ C++ 桥
  (`cpp/llcore_jni.cpp`)绑 `llcore_engine_create/call/close` 与 ABI 版本校验;
  变长输出探长重试在桥内完成(逐字节相同 request 连续重试,满足内核
  回放约定);失败带错误码与详细原因抛 `LlCoreException`,不报未知错误。
  CMake 链接预编译 `jniLibs/<abi>/libllcore.so`,`externalNativeBuild` 接入。
- Compose UI:原创 IA 工作台/设备/消息/文件/协助/设置,底栏五项
  (协助从工作台与设备页双入口进);皮肤只染背景晕染/个人卡/我方气泡
  并持久化,图标线性无背景不跟皮肤变色;快捷动作一排;空状态无大图标。
  全页真数据:扫码配对(Camera2 取帧 + ZXing core 解码,约 0.5MB
  纯 Java,不用 CameraX/embedded;LLQ3 分片重组、我的二维码轮播、
  粘贴/图片导入/手动 IP 兜底)、群创建/管理、消息搜索/编辑/删除/
  反应/重发、文件打开/接收/取消、通话(call.* 信令 +
  AudioRecord PCM16/Camera2 前摄 JPEG 真媒体)、远控画面
  (只走 WebRTC:被控 MediaProjection 截屏 H264 硬编上行,
  主控硬解/I420 显示,失败如实诊断无 JPEG 回退;公网临时
  协助无配对会话时画面不可用并明示)、公网临时协助
  (remote.public*)、备份恢复(LLBK,与 Flutter/Qt 同格式)、
  通知偏好持久化 + 后台事件通知。本地 API 内核尚无入口,
  设置页如实说明不可用,不放假开关;无人值守密码未接,
  开关禁用并说明。
- transport 配置:engine create 带 `transport{enabled,discoveryEnabled,
  rendezvousUrl,...}` 默认启用内核真节点,设置页「网络与中转」可填
  中转 URL 并持久化到 SharedPreferences,保存即重建引擎生效;工作台与
  设置页展示在线台数与中继连接(数据源 engine.info)。前台持有组播锁
  并 drain 事件,后台按「后台保活」开关决定前台服务常驻或释放组播锁。
- 无障碍远控骨架:`RemoteAccessibilityService`(点/滑/全局按键/文本注入)、
  `ScreenCaptureService`(MediaProjection,每次系统授权、常驻通知一键断开)、
  `KeepAliveService`(前台服务 + 组播锁 + WakeLock)、`RemoteGate`
  (仅已配对 + 每次授权 60 秒窗口 + 无人值守默认关且须密码校验 +
  sessionId 门控 + 操作日志,纯逻辑带单测)。

## 构建

前置:JDK 17、Android SDK(platform 35)+ NDK、Rust + cargo-ndk +
三个 Android target(见 `build.sh` 头注释)。首次需生成 Gradle 包装器
(骨架未随仓提交 jar):

```bash
gradle wrapper --gradle-version 8.9   # 生成 gradlew 等,生成后入库
./build.sh                            # cargo-ndk 构建 .so + assembleDebug
./build.sh --core-only                # 只构建 libllcore.so
./gradlew testDebugUnitTest           # RemoteGate 单测
```

`build.sh` 缺前置时逐项报缺什么,不假装成功。

## 未验证项(诚实清单)

构建与工具链:

- [x] Kotlin/Compose 全量编译通过(Kotlin 2.0.21 + Compose
      编译插件 + 真实依赖 AAR 手工 classpath);JNI 桥 NDK
      clang -Wall -Wextra -Werror 编译通过;aapt2 资源编译/
      链接通过。Gradle 全量构建本机未跑通(出口代理重置
      Java TLS,非代码问题),以 CI 为准。
- [ ] 版本组合 AGP 8.7.3 / Kotlin 2.0.21 / Compose BOM 2024.12.01 /
      compileSdk 35 是已知稳定搭配,但与现版(AGP 9.1.1 / Kotlin 2.3.20 /
      compileSdk 36)不一致;升级对齐需连同真机回归,未做。
- [ ] `gradlew`/`gradle-wrapper.jar` 未生成入库(无 JDK),`build.sh` 会明确报错指引。
- [x] cargo-ndk 三 ABI 构建已本地跑通并校验 APK 内
      `lib/<abi>/libllcore.so`+`libllcore_jni.so` 齐全。
      真机 code=-100 根因:Rust cdylib 无 SONAME + CMake 绝对
      路径链接,使 llcore_jni 的 DT_NEEDED 记构建机路径,APK
      有 .so 也 dlopen 失败;已改 CMake `-l:libllcore.so` +
      build.sh 打 SONAME/写死 `--platform 26`/校验 SONAME,
      gradle 打包前校验三 ABI 齐全。16KB page size 对齐与
      真机加载仍待真机复测。
- [ ] 发布签名未接(沿用现版 key.properties 方案待抄),release 包未验 R8 后 JNI 符号。

功能与联调:

- [ ] 引擎快照的 outcome 形状按 llcore.h 注释解析
      (`store.allPeers` 裸数组在 LlCore.call 包成 result),未与真实
      .so 联调收紧。
- [ ] transport 已在代码层启用(配置/持久化/状态展示/前后台组播锁与
      前台服务生命周期/engine.pollEvents drain),但未编译、未真机
      联网验证:发现/配对/消息真投递、中转连接、后台保活与厂商杀
      服务表现都要真机确认。
- [ ] 数据目录迁移未做:Flutter 版数据在 `app_flutter` 目录,
      本壳用 `filesDir/littlelaw`;覆盖安装后旧 identity/DB 的
      一次性搬运或指认未实现,直接装会生成新身份。
- [x] 扫码配对、聊天、文件传输、剪贴板、通话、备份、通知
      均已接 facade;本地 API 内核无入口,如实标注不可用。
- [x] 皮肤选择已持久化(SharedPreferences)。

远控:

- [ ] 无障碍注入、MediaProjection 截屏、前台服务保活、组播锁
      均未真机验证;厂商 ROM 杀服务、银行类 App 屏蔽、Android 14+
      授权单次使用与前台服务类型、Android 15 dataSync 6 小时上限
      的实际表现都未测。
- [ ] 远控信令已接内核 remote 状态机;远控画面只走
      WebRTC(被控截屏 H264 硬编、主控硬解/I420,无 JPEG
      上行/拉帧/回退,失败上屏诊断);通话音频 PCM16 16k +
      前摄 JPEG 经 call.sendMediaFrame,对端 callMediaFrame
      播放/显示。均未真机验证帧率与回声表现。
- [ ] 无人值守独立密码的设置与校验未接(门控只收校验结论)。
- [ ] `RemoteGateTest` 未运行(无 JDK)。

## 目录

```
native/android/
├── settings.gradle.kts / build.gradle.kts / gradle.properties
├── build.sh                  # cargo-ndk + assembleDebug,缺前置明确报错
└── app/
    ├── build.gradle.kts      # Compose/Material3/minSdk26/externalNativeBuild
    └── src/
        ├── main/AndroidManifest.xml
        ├── main/cpp/         # CMakeLists + llcore_jni.cpp(JNI 桥)
        ├── main/jniLibs/     # cargo-ndk 产物(不入库)
        ├── main/java/dev/littlelaw/android/
        │   ├── MainActivity.kt / LittleLawApp.kt
        │   ├── core/         # LlCore(JNI)+ EngineRepository
        │   ├── ui/           # App(导航)+ Screens(六页)+ theme(皮肤)
        │   └── remote/       # RemoteGate/无障碍/截屏/保活/通知/总控
        └── test/             # RemoteGateTest
```

## CI 云编译(GitHub Actions,未启用、未真跑)

`.github/workflows/native-android.yml`:ubuntu runner 上装 JDK 17 +
Android SDK(platform 35 / build-tools 35.0.0 / NDK 27.0.12077973 /
CMake 3.22.1)+ Rust 三个 Android target + cargo-ndk →
`./build.sh --core-only` 交叉编译 `libllcore.so`(arm64-v8a /
armeabi-v7a / x86_64)→ `./gradlew testDebugUnitTest assembleDebug`,
debug APK 作为 artifact 上传。**debug 密钥签名**,可装真机自测、
不能上架;release 签名未接,接入时走 Secrets,勿把 keystore 入库。
`gradlew` 仍未入库:CI 用 Gradle 8.9 临时生成 wrapper(不回写
仓库),不算关闭上面「gradlew 未生成入库」一项,本地仍应生成后入库。

**启用方法**:该文件目前只在本地 `feat/rust-core` 分支。Muse 的
GitHub App 无 workflows 写入权限、推不上去,需用户本人
`git add .github/workflows/native-android.yml` 后 commit + push
(或在 GitHub 网页新建同名文件粘贴内容)。推到 `feat/rust-core` 后
push/PR 路径触发即可验证;`workflow_dispatch` 手动按钮通常要文件
进默认分支 `main` 后才在 Actions 页出现。无需 Secrets。

**未验证**:workflow 从未真跑过 CI。Kotlin/Compose/CMake/Gradle
首次编译与 cargo-ndk 三 ABI 构建都可能报错,按上方未验证清单逐项
排障,不要把 CI 配置当作已编译通过。
