// llremote/types.h — 与内核 native/llcore/src/remote.rs 对齐的平台无关类型。
//
// 对齐约定(改一处必须同步另一处):
//   * Capability / Permissions / MouseButton / ClipboardFormat / DragPhase /
//     AnnotationKind 的数值与 remote.rs 的线格式判别值一致。
//   * 坐标为目标显示器内归一化定点 micro,取值 0..=kNormMax(1.0),
//     与 remote.rs::norm_to_micro / NORM_MAX 一致;按 display_id 选显示器。
//   * 键盘 code = (USB HID usage page << 16) | usage id,键盘页 0x07,
//     布局无关,平台注入层映射到本地键码。
//   * 滚轮增量为千分之一行(正 = 向下/向右),平台层换算。
//   * 日志摘要不含剪贴板/文本内容(只记字节数),但含按键码,
//     与 remote.rs::InputEvent::log_summary 同口径,日志按敏感数据保管。
//
// 本层不做信令编解码、不做配对/密码校验:那是内核 remote 状态机的事。
// 平台层只接收内核已校验通过的 HostEvent::Input 等事件;本目录的
// SessionController 再做一遍能力/权限门控是纵深防御,不替代内核校验。
#pragma once

#include <cstdint>
#include <string>
#include <variant>
#include <vector>

namespace llremote {

inline constexpr uint32_t kNormMax = 1'000'000;  // remote.rs NORM_MAX
inline constexpr size_t kMaxDisplays = 16;       // remote.rs MAX_DISPLAYS
inline constexpr size_t kMaxTextBytes = 4096;    // remote.rs MAX_TEXT_BYTES
inline constexpr size_t kMaxClipboardBytes = 512 * 1024;

/// 平台被控能力,排序即强弱(协商取 min)。iOS 被控恒 ViewOnly,
/// Android 无障碍为 Accessibility,桌面真控制为 FullControl。
enum class Capability : uint8_t {
  ViewOnly = 0,       // 只能看屏 + 标注指导,禁止键鼠注入
  Accessibility = 1,  // 无障碍注入(点/滑/按键)
  FullControl = 2,    // 真控制(SendInput/CGEvent/XTest 等)
};

inline bool allows_input(Capability c) { return c != Capability::ViewOnly; }
const char* capability_name(Capability c);

/// 会话权限位(与能力正交,协商取交集)。数值与 remote.rs 一致。
struct Permissions {
  uint8_t bits = 0;
  static constexpr uint8_t kClipboardToHost = 0b0001;
  static constexpr uint8_t kClipboardToController = 0b0010;
  static constexpr uint8_t kFileDrop = 0b0100;
  static constexpr uint8_t kAnnotate = 0b1000;
  static constexpr uint8_t kMask = 0b1111;

  bool contains(uint8_t p) const { return (bits & p) == p; }
  Permissions intersect(Permissions o) const {
    return Permissions{static_cast<uint8_t>(bits & o.bits)};
  }
  bool valid() const { return (bits & ~kMask) == 0; }
};

/// 显示器描述(与 remote.rs::DisplayInfo 一致,Accept 携带)。
/// 注意:内核描述不含桌面原点坐标;多显示器原点只在被控本机
/// DisplayLayout 中有(见 display_map.h),主控侧不需要原点。
struct DisplayInfo {
  uint16_t id = 0;
  uint32_t width_px = 0;
  uint32_t height_px = 0;
  uint32_t scale_milli = 1000;  // 缩放千分比,1000 = 1.0
  bool primary = false;
  bool valid() const {
    return width_px > 0 && width_px <= 65535 && height_px > 0 &&
           height_px <= 65535 && scale_milli > 0 && scale_milli <= 8000;
  }
};

enum class MouseButton : uint8_t { Left = 0, Right = 1, Middle = 2, Back = 3, Forward = 4 };

/// 键盘修饰键位,数值与 remote.rs::Modifiers 一致。
struct Modifiers {
  uint16_t bits = 0;
  static constexpr uint16_t kShift = 1 << 0;
  static constexpr uint16_t kCtrl = 1 << 1;
  static constexpr uint16_t kAlt = 1 << 2;
  static constexpr uint16_t kMeta = 1 << 3;
  static constexpr uint16_t kCapsLock = 1 << 4;
  static constexpr uint16_t kNumLock = 1 << 5;
  static constexpr uint16_t kMask = 0b111111;
  bool valid() const { return (bits & ~kMask) == 0; }
};

enum class ClipboardFormat : uint8_t { Text = 0, Html = 1, Png = 2 };
enum class DragPhase : uint8_t { Enter = 0, Over = 1, Drop = 2, Leave = 3 };
enum class AnnotationKind : uint8_t {
  Pointer = 0, DrawStart = 1, DrawPoint = 2, DrawEnd = 3, Clear = 4
};

// ---- 输入事件(与 remote.rs::InputEvent 一一对应) ----

struct MouseMove { uint16_t display_id; uint32_t x; uint32_t y; };
struct MouseButtonEvent {
  uint16_t display_id; uint32_t x; uint32_t y;
  MouseButton button; bool pressed;
  uint8_t click_count;  // 1..=3,释放事件可为 0
};
struct Wheel {
  uint16_t display_id; uint32_t x; uint32_t y;
  int32_t delta_x_milli; int32_t delta_y_milli;  // 千分之一行
};
struct Key {
  uint32_t code;  // (HID usage page << 16) | usage id
  bool pressed;
  Modifiers modifiers;
};
struct TextInput { std::string text; };  // IME 上屏,内容不进日志
struct Clipboard { ClipboardFormat format; std::vector<uint8_t> data; };
struct FileDrag {
  DragPhase phase; uint16_t display_id; uint32_t x; uint32_t y;
  uint16_t file_count; uint64_t total_bytes;  // 本体走 transfer 通道
};
struct Annotation {
  AnnotationKind kind; uint16_t display_id; uint32_t x; uint32_t y;
  uint32_t color_rgba;
};

using InputEvent = std::variant<MouseMove, MouseButtonEvent, Wheel, Key,
                                TextInput, Clipboard, FileDrag, Annotation>;

/// 可丢弃过期的指针类事件(移动/滚轮/标注),可走不可靠通道;
/// 其余为可靠类,必须有序不丢。与 remote.rs 同口径。
bool is_pointer_class(const InputEvent& e);
/// 是否需要注入能力(ViewOnly 禁止;标注/剪贴板由权限位单独把关)。
bool requires_input_capability(const InputEvent& e);
/// 所需权限位(主控→被控方向);0 表示仅能力把关。
uint8_t required_permission(const InputEvent& e);
/// 事件携带的 display_id;无坐标事件返回 -1。
int32_t event_display_id(const InputEvent& e);
const char* event_kind_name(const InputEvent& e);
/// 字段级校验,规则与 remote.rs::InputEvent::validate 一致。
/// 返回空串 = 合法,否则为原因(供日志/丢弃说明)。
std::string validate_event(const InputEvent& e);
/// 日志摘要:不含剪贴板/文本内容(只记字节数)。
std::string log_summary(const InputEvent& e);

/// 归一化 f32(0..=1)→ 定点 micro;越界/非有限返回 false。
bool norm_to_micro(float v, uint32_t* out);
float micro_to_norm(uint32_t v);

}  // namespace llremote
