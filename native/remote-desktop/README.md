# remote-desktop — 远控桌面管线骨架

被控端媒体管线与输入注入的平台层,对应方案
`LittleLaw-原生分端与远控方案.md` §5。信令/授权状态机在内核
`native/llcore/src/remote.rs`(Rust,sans-IO);本目录是 C++17
平台层:截屏帧不进内核、不进 UI 框架,原生编码直推 WebRTC
视频轨,键鼠事件走 DataChannel(坐标归一化、多显示器映射)。

## 分工

| 层 | 职责 |
|---|---|
| 内核 `remote.rs` | 配对校验、弹窗授权、无人值守密码证明、能力协商(只降不升)、权限交集、序号/节流、信令编解码、注入日志 |
| 内核 `remote_media.rs` + `remote_pipeline.rs` | 编解码协商、QoS 自适应(码率/帧率/缩放/丢帧档位)、帧封装/分片/背压、DataChannel trait + loopback、键鼠序列化→解码→注入抽象、授权门控 |
| 内核 `facade_ffi.rs` `remote.*` | request/respond/end/sendInput/state/configure/handleSignal,信令 `{kind:"remote",messageBase64}` 经 rendezvous signal 通道,事件 module=remote(remoteRequested 触发授权弹窗、remoteInput 交平台注入层) |
| 本目录 `SessionController` | 授权门控(授权前不启动截屏/注入)、常驻指示回调、一键断开、能力/权限/序号二次校验(纵深防御)、帧源→编码器→包出口媒体泵、QoS 应用口、操作日志 |
| 本目录 `data_channel.*` | DataChannel 抽象(真 WebRTC 接缝)+ loopback、媒体信封/分片/重组、背压丢帧出口、键鼠线格式编解码→门控→注入,与内核同一线格式 |
| 平台实现 | 截屏、注入、显示器枚举;拿不到就返回 `nullptr` + 明确原因,不假装可用 |
| 接入层(各端原生 UI) | 授权弹窗(显示设备名/指纹短码/安全码)、常驻指示条 + 断开按钮、标注覆盖层、WebRTC track/DataChannel,把内核 `HostEvent` 喂给本层 |

## 文件

```
include/llremote/
  types.h        与 remote.rs 对齐的类型:Capability/Permissions/
                 DisplayInfo/InputEvent,坐标为显示器内归一化定点
                 micro(0..=1_000_000),键盘为 HID usage code
  frame.h        FrameSource / Encoder 抽象,Frame/EncodedPacket
  injector.h     InputInjector 抽象(收到已解析像素坐标的事件)
  display_map.h  多显示器布局:micro ↔ 像素 ↔ 虚拟桌面坐标
  session.h      SessionController:授权门控/指示/断开/日志/媒体泵
  data_channel.h DataChannel 抽象+loopback/媒体信封分片背压/
                 键鼠线格式(与 llcore remote_pipeline 同格式)
  platform.h     平台工厂:enumerate_displays/make_frame_source/
                 make_injector/platform_capability
src/
  types.cpp display_map.cpp session.cpp raw_encoder.cpp(直通,仅自测)
  vpx_encoder.cpp    libvpx VP8/VP9 真软编码(dlopen,回退链软档)
  data_channel.cpp recording_injector.cpp(记录/日志注入器)
  linux_x11.cpp      XShm 截屏 + XTest 注入(dlopen libXtst.so.6)
  linux_wayland.cpp  portal 路线占位说明(未实现)
  windows.cpp        DXGI 截屏 + SendInput 注入(#ifdef _WIN32,未验证)
  macos.cpp          ScreenCaptureKit/CGEvent 占位说明(未实现)
tests/
  selftest.cpp      headless 自测(mock 帧源/编码器/注入器)
  x11_selftest.cpp  Xvfb 下真截屏;XTest 有库时真注入并回读指针
```

## 构建与自测

```sh
cmake -S . -B build && cmake --build build
./build/llremote_selftest
xvfb-run -a ./build/llremote_x11_selftest   # Linux X11
```

2026-12-20 在 Linux 无 GUI 环境验证结果:

- `llremote_selftest`:全过(含 libvpx VP8/VP9 真编码段:
  有库时各编 10 帧真码流、首帧关键帧、码率/帧率在线调整;
  无库时 open 明确失败)。原 88 项断言覆盖:覆盖多显示器映射(原点偏移/
  边缘坐标/间隙拒绝)、申请→授权前注入被挡且截屏未启动→授权→
  指示常驻→注入(坐标解析/权限/重放序号/未知显示器门控)→媒体泵
  (关键帧/超时恢复)→日志(全量、不含文本内容、镜像一致)→一键
  断开(指示关/管线停/断开后注入被挡),以及 ViewOnly 降级
  (键鼠全挡、注入器不启动、标注通道放行)与拒绝路径;新增
  DataChannel loopback 段:键鼠线格式往返/畸形拒绝、QoS 反馈与
  关键帧请求信封、未授权媒体包与输入丢弃、授权后
  pump→信封→分片→通道→重组→解码往返、输入解码→门控→记录
  注入、伪造 session 丢弃、背压高水位丢非关键帧→等关键帧恢复、
  revoke 停发、日志注入器不记文本。
- 内核侧 `cargo test -p llcore remote`:remote/remote_media/
  remote_public/remote_pipeline/facade remote.* 全过,含
  loopback 端到端(帧+键鼠往返、未授权丢弃、背压、QoS 反馈
  闭环)与 facade 双引擎 request/respond/sendInput/end 往返、
  拒绝与 ViewOnly。
- `llremote_x11_selftest`(Xvfb 1280x800):XShm 真截屏通过
  (1280x800、stride 5120、BGRA)。XTest 注入**未验证**:
  环境缺 `libXtst.so.6`,注入器按设计打印原因并跳过
  (`libXtst.so.6 not available (install libxtst6): ...`),
  装上 libxtst6 后同一自测会真注入鼠标并用 XQueryPointer 回读。
- `windows.cpp` / `macos.cpp` 的非本平台 stub 分支、以及
  `linux_x11.cpp` 的无 X11 stub 分支,均已在 Linux 上编译通过。

## 各平台完成度与权限

| 平台 | 截屏 | 注入 | 完成度 | 权限/部署 |
|---|---|---|---|---|
| Linux X11 | XShm 全帧 | XTest(dlopen) | 骨架可跑;单屏枚举 | 无特殊权限;需 libX11/libXext 构建、libXtst6 运行 |
| Linux Wayland | — | — | 占位说明 | xdg-desktop-portal ScreenCast/RemoteDesktop + PipeWire,系统二次授权弹窗;各合成器支持不一,需降级提示 |
| Windows | DXGI Desktop Duplication | SendInput | 代码骨架,**未编译未验证** | 普通进程控当前桌面;UAC/锁屏需 SYSTEM 服务(未含);进程须声明 Per-Monitor DPI v2 |
| macOS | — | — | 占位说明 | ScreenCaptureKit + CGEvent;屏幕录制 + 辅助功能双 TCC 授权,绑定签名身份,需 Developer ID 签名公证 |
| Android | (不在本目录) | 无障碍 | 内核能力位 Accessibility | 无障碍服务授权,易被厂商管家杀,上架审核严 |
| iOS | ReplayKit 看屏 | **系统禁止注入** | 内核能力位 ViewOnly | 只能看屏 + 标注指导,任何 App 同上限 |

## 未验证 / 未实现清单

- Windows:`windows.cpp` 从未在 Windows/MSVC 编译运行。DXGI
  duplication 生命周期、staging 回读、SendInput 绝对坐标归一化、
  HID→扫描码表(F11/F12 等段)、滚轮方向、UAC/锁屏降级,全部待
  真机验证。文本上屏(KEYEVENTF_UNICODE)与剪贴板未实现,明确
  返回失败。
- macOS:只有占位说明,无代码。ScreenCaptureKit 流、CGEvent
  注入、HID→kVK 映射、双 TCC 授权引导、签名公证,全部未做。
- Linux Wayland:只有占位说明。portal + PipeWire 截屏、portal
  RemoteDesktop/libei 注入、restore_token 与"每次单独授权"的
  取舍,全部未做。X11 路径在 Wayland 会话下只覆盖 XWayland,
  工厂检测到 Wayland 且无 DISPLAY 时直接报未实现,不冒充支持。
- Linux X11:XTest 注入代码已写但本环境缺库未跑通(见上);
  多显示器枚举未做(需 XRandR,本环境无头文件),当前只报默认屏,
  多屏映射逻辑本身已自测;无 XDamage 脏区;文本上屏/剪贴板未
  实现(需 X selection 事件循环或 XIM),明确返回失败;缩放
  scale_milli 恒 1000。
- 编码器:只有原始帧直通(`raw_encoder.cpp`,自测用)。硬编
  (VideoToolbox/MediaFoundation/VAAPI/NVENC/MediaCodec)未做;
  `Encoder` 接口与低延迟配置形状已定,原始载荷在内核管线须
  显式 `allow_raw_fallback` 才放行,不冒充协商 codec 码流。
- **真 WebRTC 媒体未接:本仓库无 libwebrtc**,无任何平台
  PeerConnection 实现。`DataChannel`(C++)/`DataChannel`
  trait(Rust)是接缝,生产实现由各端原生壳用平台 WebRTC 栈
  实现(send/bufferedAmount/onmessage);视频走 DataChannel
  只是骨架/低帧率兜底,生产应走 WebRTC 视频轨(RTP+GCC),
  届时信封/分片层被 track sender 替代。facade `remote.*`
  信令已接:sans-IO 模式经 rendezvous signal 真路由;
  transport 模式入站 signal 在 pollEvents 拦截转
  module=remote 事件,**出站因真节点(engine.rs)尚无
  send_signal 公开 API 暂排队**(`transportRouted=false`+
  `signals[]` 如实标注),engine 暴露后改 facade 一处接通。
  facade 内不注入:门控通过的输入以 remoteInput 事件交平台
  注入层(本目录 `pump_input_channel`→SessionController→
  注入器是桌面侧对应路径,X11 真注入经此路)。
- 媒体泵为同步 `pump_once()`;背压丢帧逻辑已做(高水位丢
  非关键帧、等关键帧、硬上限全丢,内核与 C++ 同口径),
  生产接入的独立媒体线程循环泵 + 帧率节流未做。
- 光标:各平台帧均不含光标(`cursor_included=false`),主控侧
  本地绘制或单独传光标形状/位置,未做。
