// macOS 被控:占位接口说明(未实现)。
//
// 正规路线(方案 §5.1:真控制,需双权限):
//   截屏:ScreenCaptureKit(macOS 12.3+)
//     SCShareableContent 取 SCDisplay → SCContentFilter →
//     SCStream + SCStreamConfiguration(pixelFormat=kCVPixelFormatType_32BGRA,
//     showsCursor 按需)→ SCStreamOutput 回调 CMSampleBuffer,
//     CVPixelBuffer 锁内存即 BGRA 帧;硬编走 VideoToolbox
//     (VTCompressionSession,H.264/H.265),帧可零拷贝直喂。
//     旧系统回退 CGDisplayStream(已弃用,不建议新写)。
//   注入:CGEvent
//     CGEventCreateMouseEvent / CGEventCreateKeyboardEvent /
//     CGEventCreateScrollWheelEvent → CGEventPost(kCGHIDEventTap)。
//     键盘用虚拟键码(kVK_*,布局相关):HID usage → kVK 映射表
//     需按 ANSI 布局建表并真机验证;文本上屏用
//     CGEventKeyboardSetUnicodeString。
//   剪贴板:NSPasteboard(主线程)。
// 权限(双授权,缺一不可,UI 必须分别引导):
//   * 屏幕录制:TCC kTCCServiceScreenCapture,首次 SCStream 启动
//     触发系统弹窗;拒绝后只能引导用户去系统设置手动开,App 内
//     无法再次弹窗。CGPreflightScreenCaptureAccess 预检。
//   * 辅助功能:TCC kTCCServiceAccessibility,CGEventPost 注入
//     必需;AXIsProcessTrustedWithOptions 触发引导弹窗。
//   两权限都与代码签名身份绑定:ad-hoc 签名每次构建身份变化,
//     授权会失效——分发必须 Developer ID 签名 + 公证,否则用户
//     反复授权。锁屏/登录界面同样不可控(无系统级守护进程路线
//     给普通 App),降级提示同 Windows。
// 实现形态:本文件将来改为 macos.mm(Objective-C++),CMake 在
// APPLE 时链接 ScreenCaptureKit/CoreGraphics/AppKit 框架;
// 当前骨架只返回明确不可用原因,不做假实现。
#include "llremote/platform.h"

namespace llremote {
namespace {
std::string reason() {
#ifdef __APPLE__
  return "macOS pipeline not implemented yet: requires ScreenCaptureKit "
         "capture + CGEvent injection with Screen Recording and "
         "Accessibility TCC permissions (see src/macos.cpp notes)";
#else
  return "macOS pipeline only available on macOS";
#endif
}
}  // namespace

DisplayLayout enumerate_displays(std::string* error) {
  if (error) *error = reason();
  return DisplayLayout({});
}
std::unique_ptr<FrameSource> make_frame_source(std::string* error) {
  if (error) *error = reason();
  return nullptr;
}
std::unique_ptr<InputInjector> make_injector(std::string* error) {
  if (error) *error = reason();
  return nullptr;
}
Capability platform_capability() { return Capability::FullControl; }
std::string platform_description() { return reason(); }

}  // namespace llremote
