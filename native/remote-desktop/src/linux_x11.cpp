// Linux X11 被控:XShm 截屏 + XTest 注入。
//
// 条件编译:CMake 探测到 X11+Xext 时定义 LLREMOTE_HAVE_X11 /
// LLREMOTE_HAVE_XSHM 并链接;缺失时本文件退化为 stub,工厂返回
// nullptr 并说明缺什么。XTest 头文件/链接库不作构建依赖:
// 运行时 dlopen("libXtst.so.6") 按 XTest 扩展 ABI 声明原型
// (与 X11/extensions/XTest.h 一致),缺库时注入器 start() 失败
// 并给出安装提示,截屏不受影响。
//
// 已知局限(骨架):
//   * 显示器枚举只报默认屏一台;多显示器需 XRandR
//     (XRRGetMonitors 取原点/尺寸/主屏),本环境无 Xrandr 头,
//     未实现——多屏映射逻辑本身在 display_map 已自测。
//   * XShm 全帧拷贝,无脏区(XDamage 可补);帧率靠调用方节流。
//   * 文本上屏/剪贴板未实现:XTest 逐字 keysym 对 IME/中文不可靠,
//     正规做法是 X11 selection 剪贴板 + 粘贴键,或 XIM;骨架明确
//     返回 false,不假装成功。
//   * Wayland 会话下 X11 路径只能覆盖 XWayland,不能冒充原生支持:
//     工厂检测到 Wayland 且无 DISPLAY 时直接返回 portal 未实现原因。
#include "llremote/platform.h"

#include <cstdlib>
#include <cstring>

#include "platform_internal.h"

#if defined(LLREMOTE_HAVE_X11) && defined(LLREMOTE_HAVE_XSHM)

#include <X11/Xlib.h>
#include <X11/Xutil.h>
#include <X11/extensions/XShm.h>
#include <X11/keysym.h>
#include <dlfcn.h>
#include <sys/ipc.h>
#include <sys/shm.h>

#include <chrono>

namespace llremote {
namespace {

int64_t steady_ms() {
  return std::chrono::duration_cast<std::chrono::milliseconds>(
             std::chrono::steady_clock::now().time_since_epoch())
      .count();
}

bool is_wayland_session() {
  const char* s = std::getenv("XDG_SESSION_TYPE");
  if (s && std::strcmp(s, "wayland") == 0) return true;
  return std::getenv("WAYLAND_DISPLAY") != nullptr &&
         std::getenv("DISPLAY") == nullptr;
}

// ---------------- XShm 帧源 ----------------

class X11FrameSource : public FrameSource {
 public:
  X11FrameSource() { shm_.shmid = -1; }
  ~X11FrameSource() override { stop(); }

  std::vector<DisplayInfo> displays() const override {
    Display* d = XOpenDisplay(nullptr);
    if (!d) return {};
    int screen = DefaultScreen(d);
    DisplayInfo info;
    info.id = 0;
    info.width_px = static_cast<uint32_t>(DisplayWidth(d, screen));
    info.height_px = static_cast<uint32_t>(DisplayHeight(d, screen));
    info.scale_milli = 1000;  // X11 无统一缩放概念;HiDPI 靠应用层
    info.primary = true;
    XCloseDisplay(d);
    return {info};
  }

  bool set_display(uint16_t display_id) override {
    if (display_id != 0) {
      error_ = "X11 skeleton only enumerates the default screen (XRandR TODO)";
      return false;
    }
    return true;
  }

  bool start() override {
    if (display_) return true;
    display_ = XOpenDisplay(nullptr);
    if (!display_) {
      error_ = "cannot open X display (DISPLAY unset or unreachable)";
      return false;
    }
    int major = 0, minor = 0;
    Bool pixmaps = False;
    if (!XShmQueryVersion(display_, &major, &minor, &pixmaps)) {
      error_ = "XShm extension not available on this X server";
      stop();
      return false;
    }
    screen_ = DefaultScreen(display_);
    width_ = DisplayWidth(display_, screen_);
    height_ = DisplayHeight(display_, screen_);
    Visual* visual = DefaultVisual(display_, screen_);
    int depth = DefaultDepth(display_, screen_);
    image_ = XShmCreateImage(display_, visual, depth, ZPixmap, nullptr,
                             &shm_, width_, height_);
    if (!image_) {
      error_ = "XShmCreateImage failed";
      stop();
      return false;
    }
    shm_.shmid = shmget(IPC_PRIVATE, image_->bytes_per_line * image_->height,
                        IPC_CREAT | 0600);
    if (shm_.shmid < 0) {
      error_ = "shmget failed";
      stop();
      return false;
    }
    shm_.shmaddr = image_->data =
        static_cast<char*>(shmat(shm_.shmid, nullptr, 0));
    shm_.readOnly = False;
    if (shm_.shmaddr == reinterpret_cast<char*>(-1) ||
        !XShmAttach(display_, &shm_)) {
      error_ = "shmat/XShmAttach failed";
      stop();
      return false;
    }
    XSync(display_, False);
    // 像素格式按掩码判定:小端 32bpp 下 red_mask=0xff0000 → 内存 BGRA。
    format_ = (image_->red_mask == 0xff0000) ? PixelFormat::Bgra8888
                                             : PixelFormat::Rgba8888;
    if (image_->bits_per_pixel != 32) {
      error_ = "only 32bpp X11 visuals supported by skeleton";
      stop();
      return false;
    }
    return true;
  }

  void stop() override {
    if (display_ && image_) XShmDetach(display_, &shm_);
    if (image_) {
      image_->data = nullptr;  // data 是 shm 映射,防 XDestroyImage free 它
      XDestroyImage(image_);
      image_ = nullptr;
    }
    if (shm_.shmaddr && shm_.shmaddr != reinterpret_cast<char*>(-1))
      shmdt(shm_.shmaddr);
    if (shm_.shmid >= 0) shmctl(shm_.shmid, IPC_RMID, nullptr);
    shm_ = XShmSegmentInfo{};
    shm_.shmid = -1;
    if (display_) XCloseDisplay(display_);
    display_ = nullptr;
  }

  CaptureResult capture(Frame* out) override {
    if (!display_ || !image_) {
      error_ = "frame source not started";
      return CaptureResult::Error;
    }
    if (!XShmGetImage(display_, RootWindow(display_, screen_), image_, 0, 0,
                      AllPlanes)) {
      error_ = "XShmGetImage failed";
      return CaptureResult::Error;
    }
    out->display_id = 0;
    out->width = static_cast<uint32_t>(width_);
    out->height = static_cast<uint32_t>(height_);
    out->stride = static_cast<uint32_t>(image_->bytes_per_line);
    out->format = format_;
    out->data = reinterpret_cast<const uint8_t*>(image_->data);
    out->data_size = static_cast<size_t>(image_->bytes_per_line) * height_;
    out->timestamp_ms = steady_ms();
    out->sequence = ++seq_;
    out->damage.clear();  // 无 XDamage:全帧
    out->cursor_included = false;  // XShm 不含光标,主控侧本地绘制
    return CaptureResult::Ok;
  }

  std::string last_error() const override { return error_; }
  const char* name() const override { return "x11-xshm"; }

 private:
  Display* display_ = nullptr;
  int screen_ = 0;
  int width_ = 0, height_ = 0;
  XImage* image_ = nullptr;
  XShmSegmentInfo shm_{};
  PixelFormat format_ = PixelFormat::Bgra8888;
  uint64_t seq_ = 0;
  std::string error_;
};

// ---------------- XTest 注入器(dlopen) ----------------

// XTest 扩展 ABI(与 X11/extensions/XTest.h 原型一致)。
using XTestQueryExtensionFn = Bool (*)(Display*, int*, int*, int*, int*);
using XTestFakeMotionEventFn = int (*)(Display*, int, int, int, unsigned long);
using XTestFakeButtonEventFn = int (*)(Display*, unsigned int, Bool, unsigned long);
using XTestFakeKeyEventFn = int (*)(Display*, unsigned int, Bool, unsigned long);

/// HID usage(键盘页 0x07)→ X keysym。0 = 不支持。
KeySym hid_to_keysym(uint32_t code) {
  if ((code >> 16) != 0x07) return 0;
  uint32_t u = code & 0xffff;
  if (u >= 0x04 && u <= 0x1d) return XK_a + (u - 0x04);
  if (u >= 0x1e && u <= 0x26) return XK_1 + (u - 0x1e);
  switch (u) {
    case 0x27: return XK_0;
    case 0x28: return XK_Return;
    case 0x29: return XK_Escape;
    case 0x2a: return XK_BackSpace;
    case 0x2b: return XK_Tab;
    case 0x2c: return XK_space;
    case 0x2d: return XK_minus;
    case 0x2e: return XK_equal;
    case 0x2f: return XK_bracketleft;
    case 0x30: return XK_bracketright;
    case 0x31: return XK_backslash;
    case 0x33: return XK_semicolon;
    case 0x34: return XK_apostrophe;
    case 0x35: return XK_grave;
    case 0x36: return XK_comma;
    case 0x37: return XK_period;
    case 0x38: return XK_slash;
    case 0x39: return XK_Caps_Lock;
    case 0x46: return XK_Print;
    case 0x47: return XK_Scroll_Lock;
    case 0x48: return XK_Pause;
    case 0x49: return XK_Insert;
    case 0x4a: return XK_Home;
    case 0x4b: return XK_Page_Up;
    case 0x4c: return XK_Delete;
    case 0x4d: return XK_End;
    case 0x4e: return XK_Page_Down;
    case 0x4f: return XK_Right;
    case 0x50: return XK_Left;
    case 0x51: return XK_Down;
    case 0x52: return XK_Up;
    case 0x53: return XK_Num_Lock;
    case 0xe0: return XK_Control_L;
    case 0xe1: return XK_Shift_L;
    case 0xe2: return XK_Alt_L;
    case 0xe3: return XK_Super_L;
    case 0xe4: return XK_Control_R;
    case 0xe5: return XK_Shift_R;
    case 0xe6: return XK_Alt_R;
    case 0xe7: return XK_Super_R;
    default:
      if (u >= 0x3a && u <= 0x45) return XK_F1 + (u - 0x3a);
      return 0;
  }
}

class X11Injector : public InputInjector {
 public:
  ~X11Injector() override { stop(); }
  Capability capability() const override { return Capability::FullControl; }

  bool start() override {
    if (display_) return true;
    display_ = XOpenDisplay(nullptr);
    if (!display_) {
      error_ = "cannot open X display (DISPLAY unset or unreachable)";
      return false;
    }
    lib_ = dlopen("libXtst.so.6", RTLD_NOW | RTLD_LOCAL);
    if (!lib_) {
      error_ = std::string("libXtst.so.6 not available (install libxtst6): ") +
               dlerror();
      stop();
      return false;
    }
    query_ = reinterpret_cast<XTestQueryExtensionFn>(
        dlsym(lib_, "XTestQueryExtension"));
    motion_ = reinterpret_cast<XTestFakeMotionEventFn>(
        dlsym(lib_, "XTestFakeMotionEvent"));
    button_ = reinterpret_cast<XTestFakeButtonEventFn>(
        dlsym(lib_, "XTestFakeButtonEvent"));
    key_ = reinterpret_cast<XTestFakeKeyEventFn>(
        dlsym(lib_, "XTestFakeKeyEvent"));
    int ev = 0, err = 0, major = 0, minor = 0;
    if (!query_ || !motion_ || !button_ || !key_ ||
        !query_(display_, &ev, &err, &major, &minor)) {
      error_ = "XTest extension not available on this X server";
      stop();
      return false;
    }
    screen_ = DefaultScreen(display_);
    return true;
  }

  void stop() override {
    if (display_) XCloseDisplay(display_);
    display_ = nullptr;
    if (lib_) dlclose(lib_);
    lib_ = nullptr;
  }

  bool inject(const InputEvent& event,
              const std::optional<ResolvedPoint>& point) override {
    if (!display_) {
      error_ = "injector not started";
      return false;
    }
    auto move_to = [&]() -> bool {
      if (!point) {
        error_ = "coordinate event without resolved point";
        return false;
      }
      motion_(display_, screen_, point->virtual_x, point->virtual_y, 0);
      return true;
    };
    bool ok = std::visit(
        [&](const auto& v) -> bool {
          using T = std::decay_t<decltype(v)>;
          if constexpr (std::is_same_v<T, MouseMove>) {
            return move_to();
          } else if constexpr (std::is_same_v<T, MouseButtonEvent>) {
            if (!move_to()) return false;
            unsigned int b = v.button == MouseButton::Left    ? 1
                             : v.button == MouseButton::Middle ? 2
                             : v.button == MouseButton::Right  ? 3
                             : v.button == MouseButton::Back   ? 8
                                                               : 9;
            button_(display_, b, v.pressed ? True : False, 0);
            return true;
          } else if constexpr (std::is_same_v<T, Wheel>) {
            if (!move_to()) return false;
            // 千分之一行 → X11 滚轮按钮点击,余数累积不丢。
            wheel_accum_y_ += v.delta_y_milli;
            wheel_accum_x_ += v.delta_x_milli;
            auto clicks = [&](int32_t& acc, unsigned int pos_btn,
                              unsigned int neg_btn) {
              while (acc >= 1000) { click(pos_btn); acc -= 1000; }
              while (acc <= -1000) { click(neg_btn); acc += 1000; }
            };
            clicks(wheel_accum_y_, 5 /*down*/, 4 /*up*/);
            clicks(wheel_accum_x_, 7 /*right*/, 6 /*left*/);
            return true;
          } else if constexpr (std::is_same_v<T, Key>) {
            KeySym ks = hid_to_keysym(v.code);
            if (!ks) {
              error_ = "unsupported HID key code";
              return false;
            }
            KeyCode kc = XKeysymToKeycode(display_, ks);
            if (!kc) {
              error_ = "keysym not mapped in current X keymap";
              return false;
            }
            // 修饰键以独立 Key 事件到达;v.modifiers 仅作状态提示,
            // 不在此合成(避免修饰键卡死)。
            key_(display_, kc, v.pressed ? True : False, 0);
            return true;
          } else if constexpr (std::is_same_v<T, TextInput>) {
            error_ = "text input not implemented on X11 skeleton "
                     "(needs clipboard-paste or XIM path)";
            return false;
          } else if constexpr (std::is_same_v<T, Clipboard>) {
            error_ = "clipboard sync not implemented on X11 skeleton "
                     "(needs X selection ownership event loop)";
            return false;
          } else {
            error_ = "annotation/file-drag handled by UI layer, not injector";
            return false;
          }
        },
        event);
    if (ok) XFlush(display_);
    return ok;
  }

  std::string last_error() const override { return error_; }
  const char* name() const override { return "x11-xtest"; }

 private:
  void click(unsigned int b) {
    button_(display_, b, True, 0);
    button_(display_, b, False, 0);
  }
  Display* display_ = nullptr;
  void* lib_ = nullptr;
  int screen_ = 0;
  int32_t wheel_accum_x_ = 0, wheel_accum_y_ = 0;
  XTestQueryExtensionFn query_ = nullptr;
  XTestFakeMotionEventFn motion_ = nullptr;
  XTestFakeButtonEventFn button_ = nullptr;
  XTestFakeKeyEventFn key_ = nullptr;
  std::string error_;
};

}  // namespace

DisplayLayout enumerate_displays(std::string* error) {
  if (is_wayland_session()) {
    if (error) *error = wayland_unavailable_reason();
    return DisplayLayout({});
  }
  X11FrameSource probe;
  auto infos = probe.displays();
  if (infos.empty()) {
    if (error) *error = "cannot open X display (DISPLAY unset or unreachable)";
    return DisplayLayout({});
  }
  return DisplayLayout::from_infos_side_by_side(infos);
}

std::unique_ptr<FrameSource> make_frame_source(std::string* error) {
  if (is_wayland_session()) {
    if (error) *error = wayland_unavailable_reason();
    return nullptr;
  }
  return std::make_unique<X11FrameSource>();
}

std::unique_ptr<InputInjector> make_injector(std::string* error) {
  if (is_wayland_session()) {
    if (error) *error = wayland_unavailable_reason();
    return nullptr;
  }
  return std::make_unique<X11Injector>();
}

Capability platform_capability() { return Capability::FullControl; }

std::string platform_description() {
  if (is_wayland_session()) return "Linux Wayland: " + wayland_unavailable_reason();
  return "Linux X11: XShm capture + XTest injection (dlopen libXtst.so.6); "
         "single-display enumeration (XRandR TODO); text/clipboard TODO";
}

}  // namespace llremote

#else  // 缺 X11/XShm 头或库:stub,说明原因

namespace llremote {
namespace {
std::string missing_reason() {
  return "built without X11/XShm support (libx11-dev/libxext-dev not found "
         "at configure time); Linux capture/injection unavailable";
}
}  // namespace

DisplayLayout enumerate_displays(std::string* error) {
  if (error) *error = missing_reason();
  return DisplayLayout({});
}
std::unique_ptr<FrameSource> make_frame_source(std::string* error) {
  if (error) *error = missing_reason();
  return nullptr;
}
std::unique_ptr<InputInjector> make_injector(std::string* error) {
  if (error) *error = missing_reason();
  return nullptr;
}
Capability platform_capability() { return Capability::FullControl; }
std::string platform_description() { return "Linux: " + missing_reason(); }

}  // namespace llremote

#endif
