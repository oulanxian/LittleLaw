// llremote/injector.h — 输入注入抽象(被控端)。
//
// SessionController 已做授权/能力/权限/序号门控并把 micro 坐标
// 解析为像素(ResolvedPoint)后,才调用本接口。实现层只负责把
// 事件翻译成本地 API(XTest / SendInput / CGEvent / 无障碍 /
// Wayland portal),不再做授权判断——但实现层拿到的事件若超出
// 本平台能力(如 ViewOnly 平台收到 Key),必须返回 false 拒绝,
// 不得静默吞掉或降级成别的动作。
#pragma once

#include <optional>
#include <string>
#include <vector>

#include "llremote/display_map.h"
#include "llremote/types.h"

namespace llremote {

class InputInjector {
 public:
  virtual ~InputInjector() = default;
  /// 本平台能力上限(iOS ViewOnly / Android Accessibility / 桌面 FullControl)。
  virtual Capability capability() const = 0;
  virtual bool start() = 0;  // 申请权限/建连接;失败看 last_error()
  virtual void stop() = 0;
  /// 注入一个事件。point 为坐标类事件的解析结果(无坐标事件为 nullopt)。
  /// 返回 false = 未注入(不支持/失败),会话层记日志,不重试可靠类事件。
  virtual bool inject(const InputEvent& event,
                      const std::optional<ResolvedPoint>& point) = 0;
  virtual std::string last_error() const = 0;
  virtual const char* name() const = 0;
};

/// 记录型注入器(loopback/自测断言用,不产生真实输入)。
class RecordingInjector : public InputInjector {
 public:
  explicit RecordingInjector(Capability capability =
                                 Capability::FullControl)
      : capability_(capability) {}
  Capability capability() const override { return capability_; }
  bool start() override {
    started_ = true;
    return true;
  }
  void stop() override { started_ = false; }
  bool inject(const InputEvent& event,
              const std::optional<ResolvedPoint>& point) override;
  std::string last_error() const override { return error_; }
  const char* name() const override { return "recording"; }

  bool started() const { return started_; }
  const std::vector<InputEvent>& events() const { return events_; }
  const std::vector<std::optional<ResolvedPoint>>& points() const {
    return points_;
  }

 private:
  Capability capability_;
  bool started_ = false;
  std::vector<InputEvent> events_;
  std::vector<std::optional<ResolvedPoint>> points_;
  std::string error_;
};

/// 日志型注入器:只记 log_summary(不含文本/剪贴板内容),
/// 供无注入能力平台的联调与审计。
class LogInjector : public InputInjector {
 public:
  explicit LogInjector(Capability capability = Capability::FullControl)
      : capability_(capability) {}
  Capability capability() const override { return capability_; }
  bool start() override {
    started_ = true;
    return true;
  }
  void stop() override { started_ = false; }
  bool inject(const InputEvent& event,
              const std::optional<ResolvedPoint>& point) override;
  std::string last_error() const override { return error_; }
  const char* name() const override { return "log"; }

  const std::vector<std::string>& lines() const { return lines_; }

 private:
  Capability capability_;
  bool started_ = false;
  std::vector<std::string> lines_;
  std::string error_;
};

}  // namespace llremote
