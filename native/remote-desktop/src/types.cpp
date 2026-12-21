#include "llremote/types.h"

#include <cmath>
#include <type_traits>
#include <utility>
#include <cstdio>

namespace llremote {

const char* capability_name(Capability c) {
  switch (c) {
    case Capability::ViewOnly: return "view_only";
    case Capability::Accessibility: return "accessibility";
    case Capability::FullControl: return "full_control";
  }
  return "unknown";
}

bool is_pointer_class(const InputEvent& e) {
  return std::holds_alternative<MouseMove>(e) ||
         std::holds_alternative<Wheel>(e) ||
         std::holds_alternative<Annotation>(e);
}

bool requires_input_capability(const InputEvent& e) {
  return !std::holds_alternative<Clipboard>(e) &&
         !std::holds_alternative<Annotation>(e);
}

uint8_t required_permission(const InputEvent& e) {
  if (std::holds_alternative<Clipboard>(e)) return Permissions::kClipboardToHost;
  if (std::holds_alternative<FileDrag>(e)) return Permissions::kFileDrop;
  if (std::holds_alternative<Annotation>(e)) return Permissions::kAnnotate;
  return 0;
}

namespace {
template <typename T, typename = void>
struct HasDisplayId : std::false_type {};
template <typename T>
struct HasDisplayId<T, std::void_t<decltype(std::declval<T>().display_id)>>
    : std::true_type {};
}  // namespace

int32_t event_display_id(const InputEvent& e) {
  return std::visit(
      [](const auto& v) -> int32_t {
        if constexpr (HasDisplayId<std::decay_t<decltype(v)>>::value)
          return v.display_id;
        return -1;
      },
      e);
}

const char* event_kind_name(const InputEvent& e) {
  return std::visit(
      [](const auto& v) -> const char* {
        using T = std::decay_t<decltype(v)>;
        if constexpr (std::is_same_v<T, MouseMove>) return "mouse_move";
        if constexpr (std::is_same_v<T, MouseButtonEvent>) return "mouse_button";
        if constexpr (std::is_same_v<T, Wheel>) return "wheel";
        if constexpr (std::is_same_v<T, Key>) return "key";
        if constexpr (std::is_same_v<T, TextInput>) return "text_input";
        if constexpr (std::is_same_v<T, Clipboard>) return "clipboard";
        if constexpr (std::is_same_v<T, FileDrag>) return "file_drag";
        return "annotation";
      },
      e);
}

namespace {
bool coord_ok(uint32_t v) { return v <= kNormMax; }
}  // namespace

std::string validate_event(const InputEvent& e) {
  return std::visit(
      [](const auto& v) -> std::string {
        using T = std::decay_t<decltype(v)>;
        if constexpr (std::is_same_v<T, MouseMove>) {
          if (!coord_ok(v.x) || !coord_ok(v.y)) return "coordinate out of range";
        } else if constexpr (std::is_same_v<T, MouseButtonEvent>) {
          if (!coord_ok(v.x) || !coord_ok(v.y)) return "coordinate out of range";
          if (v.click_count > 3 || (v.pressed && v.click_count == 0))
            return "invalid click count";
        } else if constexpr (std::is_same_v<T, Wheel>) {
          if (!coord_ok(v.x) || !coord_ok(v.y)) return "coordinate out of range";
          if ((v.delta_x_milli == 0 && v.delta_y_milli == 0) ||
              v.delta_x_milli > 100000 || v.delta_x_milli < -100000 ||
              v.delta_y_milli > 100000 || v.delta_y_milli < -100000)
            return "invalid wheel delta";
        } else if constexpr (std::is_same_v<T, Key>) {
          if (v.code == 0) return "invalid key code";
          if (!v.modifiers.valid()) return "reserved modifier bits set";
        } else if constexpr (std::is_same_v<T, TextInput>) {
          if (v.text.empty() || v.text.size() > kMaxTextBytes ||
              v.text.find('\0') != std::string::npos)
            return "invalid text input";
        } else if constexpr (std::is_same_v<T, Clipboard>) {
          if (v.data.empty() || v.data.size() > kMaxClipboardBytes)
            return "invalid clipboard size";
          // 文本剪贴板须为 UTF-8(与内核一致);此处只做粗校验:
          // 拒绝明显非法的续字节序列,完整校验由内核解码时完成。
          if (v.format == ClipboardFormat::Text) {
            for (size_t i = 0; i < v.data.size();) {
              uint8_t c = v.data[i];
              size_t n = (c < 0x80) ? 1 : (c >> 5) == 0b110 ? 2
                         : (c >> 4) == 0b1110 ? 3 : (c >> 3) == 0b11110 ? 4 : 0;
              if (n == 0 || i + n > v.data.size()) return "clipboard text not utf-8";
              for (size_t k = 1; k < n; ++k)
                if ((v.data[i + k] >> 6) != 0b10) return "clipboard text not utf-8";
              i += n;
            }
          }
        } else if constexpr (std::is_same_v<T, FileDrag>) {
          if (!coord_ok(v.x) || !coord_ok(v.y)) return "coordinate out of range";
          if (v.phase != DragPhase::Leave && v.file_count == 0)
            return "drag without files";
        } else if constexpr (std::is_same_v<T, Annotation>) {
          if (!coord_ok(v.x) || !coord_ok(v.y)) return "coordinate out of range";
        }
        return "";
      },
      e);
}

std::string log_summary(const InputEvent& e) {
  char buf[192];
  return std::visit(
      [&](const auto& v) -> std::string {
        using T = std::decay_t<decltype(v)>;
        if constexpr (std::is_same_v<T, MouseMove>) {
          std::snprintf(buf, sizeof buf, "mouse_move d%u (%u,%u)", v.display_id, v.x, v.y);
        } else if constexpr (std::is_same_v<T, MouseButtonEvent>) {
          std::snprintf(buf, sizeof buf, "mouse_button d%u (%u,%u) btn%u %s x%u",
                        v.display_id, v.x, v.y, static_cast<unsigned>(v.button),
                        v.pressed ? "down" : "up", v.click_count);
        } else if constexpr (std::is_same_v<T, Wheel>) {
          std::snprintf(buf, sizeof buf, "wheel d%u (%d,%d)", v.display_id,
                        v.delta_x_milli, v.delta_y_milli);
        } else if constexpr (std::is_same_v<T, Key>) {
          std::snprintf(buf, sizeof buf, "key %#x %s mods=%#x", v.code,
                        v.pressed ? "down" : "up", v.modifiers.bits);
        } else if constexpr (std::is_same_v<T, TextInput>) {
          std::snprintf(buf, sizeof buf, "text_input %zuB", v.text.size());
        } else if constexpr (std::is_same_v<T, Clipboard>) {
          const char* f = v.format == ClipboardFormat::Text ? "text"
                          : v.format == ClipboardFormat::Html ? "html" : "png";
          std::snprintf(buf, sizeof buf, "clipboard %s %zuB", f, v.data.size());
        } else if constexpr (std::is_same_v<T, FileDrag>) {
          std::snprintf(buf, sizeof buf, "file_drag phase%u d%u %u files %lluB",
                        static_cast<unsigned>(v.phase), v.display_id, v.file_count,
                        static_cast<unsigned long long>(v.total_bytes));
        } else {
          std::snprintf(buf, sizeof buf, "annotation kind%u d%u (%u,%u)",
                        static_cast<unsigned>(v.kind), v.display_id, v.x, v.y);
        }
        return buf;
      },
      e);
}

bool norm_to_micro(float v, uint32_t* out) {
  if (!std::isfinite(v) || v < 0.0f || v > 1.0f) return false;
  *out = static_cast<uint32_t>(std::lround(v * static_cast<float>(kNormMax)));
  return true;
}

float micro_to_norm(uint32_t v) {
  return static_cast<float>(v > kNormMax ? kNormMax : v) /
         static_cast<float>(kNormMax);
}

}  // namespace llremote
