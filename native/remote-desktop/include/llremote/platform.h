// llremote/platform.h — 平台实现工厂。
//
// 每个平台一个 src 文件,编译期按宏选入(见 CMakeLists.txt):
//   Linux X11     src/linux_x11.cpp      XShm 截屏 + XTest 注入(dlopen)
//   Linux Wayland src/linux_wayland.cpp  portal 占位(未实现,返回原因)
//   Windows       src/windows.cpp        DXGI 截屏 + SendInput 注入
//   macOS         src/macos.cpp          ScreenCaptureKit/CGEvent 占位说明
// 非本平台文件只产出 stub:工厂返回 nullptr 并经 error 出参说明原因,
// 绝不静默假装可用。接入层拿到 nullptr 必须把原因展示给用户
// (降级提示),不得以 ViewOnly 之外的方式继续会话。
#pragma once

#include <memory>
#include <string>

#include "llremote/display_map.h"
#include "llremote/frame.h"
#include "llremote/injector.h"

namespace llremote {

/// 本机显示器布局枚举。失败返回空布局,error 说明原因。
DisplayLayout enumerate_displays(std::string* error);
std::unique_ptr<FrameSource> make_frame_source(std::string* error);
std::unique_ptr<InputInjector> make_injector(std::string* error);
/// 本平台被控能力上限(方案 §5.1 能力矩阵)。
Capability platform_capability();
/// 人类可读的平台管线说明(完成度/权限),供 UI 降级提示与诊断页。
std::string platform_description();

}  // namespace llremote
