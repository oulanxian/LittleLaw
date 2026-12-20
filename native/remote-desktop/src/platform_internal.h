// 平台实现内部共享声明(不对外)。
#pragma once
#include <string>
namespace llremote {
// linux_wayland.cpp:Wayland portal 路线未实现的原因说明。
std::string wayland_unavailable_reason();
}  // namespace llremote
