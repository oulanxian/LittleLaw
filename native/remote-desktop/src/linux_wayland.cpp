// Linux Wayland 被控:占位(未实现)。
//
// Wayland 协议本身禁止普通客户端截屏与全局注入,正规路线是
// xdg-desktop-portal(D-Bus)+ PipeWire:
//   截屏:org.freedesktop.portal.ScreenCast
//     CreateSession → SelectSources(types=monitor, multiple=true)
//     → Start(系统弹窗授权,用户选屏)→ OpenPipeWireRemote,
//     拿到 PipeWire fd + node id 后用 PipeWire stream 拉帧
//     (SPA 视频格式协商,常见 BGRx/BGRA,需处理 stride 与 DMA-BUF)。
//   注入:org.freedesktop.portal.RemoteDesktop
//     CreateSession → SelectDevices(keyboard|pointer) → Start
//     → NotifyPointerMotionAbsolute / NotifyPointerButton /
//       NotifyKeyboardKeycode(evdev keycode,不是 keysym!)
//     或 ConnectToEIS 走 libei(新合成器支持,事件模型更完整)。
//   剪贴板:portal Clipboard 接口(需 RemoteDesktop 会话)。
// 注意点:
//   * portal 授权弹窗是系统级二次授权,与 LittleLaw 内核的会话
//     授权叠加:顺序应为内核授权先行,portal 授权失败则结束会话,
//     不得在内核授权前先弹 portal(防骚扰/防绕过配对校验)。
//   * restore_token 可免重复选屏,但与"每次会话单独授权"冲突:
//     默认不保存 restore_token,保存须用户显式开启并在设置中可撤销。
//   * 各合成器实现差异大(GNOME/KDE/wlroots),RemoteDesktop 在
//     wlroots 系支持不完整;体验碎,UI 必须给降级提示(方案 §5.1)。
//   * XWayland 应用可被 XTest 注入,但原生 Wayland 窗口不行,
//     不能拿 X11 路径冒充 Wayland 支持。
// 实现依赖:libpipewire + D-Bus(gio/sd-bus)+ 可选 libei,
// 本骨架环境未引入,故只返回明确的不可用原因,不做假实现。
#include "platform_internal.h"

namespace llremote {

std::string wayland_unavailable_reason() {
  return "Wayland capture/injection not implemented yet: requires "
         "xdg-desktop-portal ScreenCast/RemoteDesktop + PipeWire "
         "(see src/linux_wayland.cpp notes); X11 session is supported "
         "via XShm/XTest";
}

}  // namespace llremote
