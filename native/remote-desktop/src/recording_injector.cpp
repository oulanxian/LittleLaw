// Recording/Log 注入器:loopback 联调与审计用,不产生真实输入。
// 真注入在平台实现(linux_x11.cpp XTest / windows.cpp SendInput)。
#include "llremote/injector.h"

namespace llremote {

bool RecordingInjector::inject(const InputEvent& event,
                               const std::optional<ResolvedPoint>& point) {
  if (!started_) {
    error_ = "injector not started";
    return false;
  }
  if (requires_input_capability(event) && !allows_input(capability_)) {
    error_ = "capability forbids input injection";
    return false;
  }
  events_.push_back(event);
  points_.push_back(point);
  return true;
}

bool LogInjector::inject(const InputEvent& event,
                         const std::optional<ResolvedPoint>&) {
  if (!started_) {
    error_ = "injector not started";
    return false;
  }
  if (requires_input_capability(event) && !allows_input(capability_)) {
    error_ = "capability forbids input injection";
    return false;
  }
  lines_.push_back(log_summary(event));
  return true;
}

}  // namespace llremote
