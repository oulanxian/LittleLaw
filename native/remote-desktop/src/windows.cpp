// Windows 被控:DXGI Desktop Duplication 截屏 + SendInput 注入。
//
// ⚠️ 未验证:本骨架在 Linux 环境编写,从未在 Windows 上编译/运行。
// 代码按 DXGI/SendInput 公开 API 形状写,接入时须在 Windows +
// MSVC 上逐项验证(见 README 未验证清单)。CMake 仅在 WIN32 时
// 编译本文件;非 Windows 下整文件退化为 stub 以便交叉检查包含关系。
//
// 权限/部署要点(方案 §5.1):
//   * 普通用户进程即可截屏+注入当前桌面;UAC 安全桌面、锁屏、
//     登录界面需要以 SYSTEM 运行的系统服务 + 会话切换处理,
//     本骨架不含服务,遇到安全桌面时 DXGI 返回
//     DXGI_ERROR_ACCESS_LOST / WaitForNextFrame 超时,应降级提示
//     "对方在 UAC/锁屏界面,画面暂停",不得黑屏假装正常。
//   * 进程必须声明 Per-Monitor DPI awareness(v2),否则
//     SendInput 坐标与 DXGI 像素在高 DPI 下不一致被系统虚拟化。
//   * SendInput 注入的事件带 LLMHF_INJECTED 标记,部分反作弊/
//     安全软件会拦截;这是平台上限,UI 需说明。
//   * 多显示器:IDXGIOutput1::DuplicateOutput 按 output 枚举,
//     每台一个 duplication;本骨架只开主 output,枚举函数报全部。
#include "llremote/platform.h"

#ifdef _WIN32

#define WIN32_LEAN_AND_MEAN
#define NOMINMAX
#include <d3d11.h>
#include <dxgi1_2.h>
#include <windows.h>
#include <wrl/client.h>

#include <chrono>

#pragma comment(lib, "d3d11.lib")
#pragma comment(lib, "dxgi.lib")

namespace llremote {
namespace {

using Microsoft::WRL::ComPtr;

int64_t steady_ms() {
  return std::chrono::duration_cast<std::chrono::milliseconds>(
             std::chrono::steady_clock::now().time_since_epoch())
      .count();
}

std::string hr_error(const char* what, HRESULT hr) {
  char buf[128];
  std::snprintf(buf, sizeof buf, "%s failed (HRESULT 0x%08lx)", what,
                static_cast<unsigned long>(hr));
  return buf;
}

struct OutputDesc {
  DisplayInfo info;
  int32_t origin_x = 0, origin_y = 0;
  ComPtr<IDXGIOutput1> output;
};

std::vector<OutputDesc> enum_outputs(std::string* error) {
  std::vector<OutputDesc> out;
  ComPtr<IDXGIFactory1> factory;
  HRESULT hr = CreateDXGIFactory1(IID_PPV_ARGS(&factory));
  if (FAILED(hr)) {
    if (error) *error = hr_error("CreateDXGIFactory1", hr);
    return out;
  }
  ComPtr<IDXGIAdapter1> adapter;
  if (FAILED(factory->EnumAdapters1(0, &adapter))) {
    if (error) *error = "no DXGI adapter";
    return out;
  }
  for (UINT i = 0;; ++i) {
    ComPtr<IDXGIOutput> output;
    if (adapter->EnumOutputs(i, &output) == DXGI_ERROR_NOT_FOUND) break;
    DXGI_OUTPUT_DESC desc{};
    if (FAILED(output->GetDesc(&desc))) continue;
    OutputDesc od;
    od.info.id = static_cast<uint16_t>(i);
    od.info.width_px = static_cast<uint32_t>(desc.DesktopCoordinates.right -
                                             desc.DesktopCoordinates.left);
    od.info.height_px = static_cast<uint32_t>(desc.DesktopCoordinates.bottom -
                                              desc.DesktopCoordinates.top);
    od.info.scale_milli = 1000;  // TODO: GetDpiForMonitor 换算
    od.info.primary = desc.DesktopCoordinates.left == 0 &&
                      desc.DesktopCoordinates.top == 0;
    od.origin_x = desc.DesktopCoordinates.left;
    od.origin_y = desc.DesktopCoordinates.top;
    output.As(&od.output);
    out.push_back(std::move(od));
  }
  return out;
}

// ---------------- DXGI 帧源 ----------------

class DxgiFrameSource : public FrameSource {
 public:
  ~DxgiFrameSource() override { stop(); }

  std::vector<DisplayInfo> displays() const override {
    std::vector<DisplayInfo> infos;
    for (auto& od : enum_outputs(nullptr)) infos.push_back(od.info);
    return infos;
  }

  bool set_display(uint16_t display_id) override {
    display_id_ = display_id;
    return true;  // start() 时按 id 选 output;切换需重启管线(骨架)
  }

  bool start() override {
    if (duplication_) return true;
    auto outputs = enum_outputs(&error_);
    const OutputDesc* chosen = nullptr;
    for (auto& od : outputs)
      if (od.info.id == display_id_) chosen = &od;
    if (!chosen && !outputs.empty()) chosen = &outputs.front();
    if (!chosen) {
      if (error_.empty()) error_ = "no DXGI output";
      return false;
    }
    width_ = chosen->info.width_px;
    height_ = chosen->info.height_px;

    D3D_FEATURE_LEVEL levels[] = {D3D_FEATURE_LEVEL_11_0,
                                  D3D_FEATURE_LEVEL_10_1};
    HRESULT hr = D3D11CreateDevice(nullptr, D3D_DRIVER_TYPE_HARDWARE, nullptr,
                                   D3D11_CREATE_DEVICE_BGRA_SUPPORT, levels,
                                   ARRAYSIZE(levels), D3D11_SDK_VERSION,
                                   &device_, nullptr, &context_);
    if (FAILED(hr)) {
      error_ = hr_error("D3D11CreateDevice", hr);
      return false;
    }
    hr = chosen->output->DuplicateOutput(device_.Get(), &duplication_);
    if (FAILED(hr)) {
      error_ = hr_error("DuplicateOutput", hr) +
               " (UAC/lock screen or another duplication client?)";
      stop();
      return false;
    }
    // CPU 可读 staging 纹理:骨架走回读;生产应直接把 GPU 纹理
    // 喂硬编(MediaFoundation/NVENC),避免回读拷贝。
    D3D11_TEXTURE2D_DESC td{};
    td.Width = width_;
    td.Height = height_;
    td.MipLevels = 1;
    td.ArraySize = 1;
    td.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
    td.SampleDesc.Count = 1;
    td.Usage = D3D11_USAGE_STAGING;
    td.CPUAccessFlags = D3D11_CPU_ACCESS_READ;
    hr = device_->CreateTexture2D(&td, nullptr, &staging_);
    if (FAILED(hr)) {
      error_ = hr_error("CreateTexture2D(staging)", hr);
      stop();
      return false;
    }
    buffer_.assign(static_cast<size_t>(width_) * height_ * 4, 0);
    return true;
  }

  void stop() override {
    duplication_.Reset();
    staging_.Reset();
    context_.Reset();
    device_.Reset();
  }

  CaptureResult capture(Frame* out) override {
    if (!duplication_) {
      error_ = "frame source not started";
      return CaptureResult::Error;
    }
    DXGI_OUTDUPL_FRAME_INFO info{};
    ComPtr<IDXGIResource> resource;
    HRESULT hr = duplication_->AcquireNextFrame(100, &info, &resource);
    if (hr == DXGI_ERROR_WAIT_TIMEOUT) return CaptureResult::Timeout;
    if (FAILED(hr)) {
      error_ = hr_error("AcquireNextFrame", hr) +
               " (access lost: UAC/lock/resolution change; recreate)";
      return CaptureResult::Error;
    }
    ComPtr<ID3D11Texture2D> texture;
    resource.As(&texture);
    context_->CopyResource(staging_.Get(), texture.Get());
    D3D11_MAPPED_SUBRESOURCE mapped{};
    hr = context_->Map(staging_.Get(), 0, D3D11_MAP_READ, 0, &mapped);
    if (SUCCEEDED(hr)) {
      // 去除行填充,紧凑拷贝到 buffer_。
      for (uint32_t y = 0; y < height_; ++y)
        std::memcpy(buffer_.data() + static_cast<size_t>(y) * width_ * 4,
                    static_cast<const uint8_t*>(mapped.pData) +
                        static_cast<size_t>(y) * mapped.RowPitch,
                    static_cast<size_t>(width_) * 4);
      context_->Unmap(staging_.Get(), 0);
    }
    duplication_->ReleaseFrame();
    if (FAILED(hr)) {
      error_ = hr_error("Map(staging)", hr);
      return CaptureResult::Error;
    }
    out->display_id = display_id_;
    out->width = width_;
    out->height = height_;
    out->stride = width_ * 4;
    out->format = PixelFormat::Bgra8888;
    out->data = buffer_.data();
    out->data_size = buffer_.size();
    out->timestamp_ms = steady_ms();
    out->sequence = ++seq_;
    out->damage.clear();  // TODO: GetFrameDirtyRects 填脏区
    out->cursor_included = false;  // 光标形状/位置走 GetFramePointerShape
    return CaptureResult::Ok;
  }

  std::string last_error() const override { return error_; }
  const char* name() const override { return "windows-dxgi"; }

 private:
  ComPtr<ID3D11Device> device_;
  ComPtr<ID3D11DeviceContext> context_;
  ComPtr<IDXGIOutputDuplication> duplication_;
  ComPtr<ID3D11Texture2D> staging_;
  std::vector<uint8_t> buffer_;
  uint16_t display_id_ = 0;
  uint32_t width_ = 0, height_ = 0;
  uint64_t seq_ = 0;
  std::string error_;
};

// ---------------- SendInput 注入器 ----------------

/// HID usage(键盘页)→ Windows 扫描码(Set 1,扩展键带 0xE0 前缀标记)。
/// 只覆盖常用键;完整表接入时补齐并真机验证。0 = 不支持。
struct ScanCode { uint16_t code; bool extended; };
ScanCode hid_to_scancode(uint32_t code) {
  if ((code >> 16) != 0x07) return {0, false};
  uint32_t u = code & 0xffff;
  // 字母行扫描码非连续,查表:a..z
  static const uint16_t kLetters[26] = {
      0x1E, 0x30, 0x2E, 0x20, 0x12, 0x21, 0x22, 0x23, 0x17, 0x24,
      0x25, 0x26, 0x32, 0x31, 0x18, 0x19, 0x10, 0x13, 0x1F, 0x14,
      0x16, 0x2F, 0x11, 0x2D, 0x15, 0x2C};
  if (u >= 0x04 && u <= 0x1d) return {kLetters[u - 0x04], false};
  if (u >= 0x1e && u <= 0x26) return {static_cast<uint16_t>(0x02 + (u - 0x1e)), false};
  switch (u) {
    case 0x27: return {0x0B, false};  // 0
    case 0x28: return {0x1C, false};  // Enter
    case 0x29: return {0x01, false};  // Esc
    case 0x2a: return {0x0E, false};  // Backspace
    case 0x2b: return {0x0F, false};  // Tab
    case 0x2c: return {0x39, false};  // Space
    case 0x2d: return {0x0C, false};
    case 0x2e: return {0x0D, false};
    case 0x2f: return {0x1A, false};
    case 0x30: return {0x1B, false};
    case 0x31: return {0x2B, false};
    case 0x33: return {0x27, false};
    case 0x34: return {0x28, false};
    case 0x35: return {0x29, false};
    case 0x36: return {0x33, false};
    case 0x37: return {0x34, false};
    case 0x38: return {0x35, false};
    case 0x39: return {0x3A, false};  // CapsLock
    case 0x4c: return {0x53, true};   // Delete
    case 0x4f: return {0x4D, true};   // Right
    case 0x50: return {0x4B, true};   // Left
    case 0x51: return {0x50, true};   // Down
    case 0x52: return {0x48, true};   // Up
    case 0xe0: return {0x1D, false};  // LCtrl
    case 0xe1: return {0x2A, false};  // LShift
    case 0xe2: return {0x38, false};  // LAlt
    case 0xe3: return {0x5B, true};   // LWin
    case 0xe4: return {0x1D, true};   // RCtrl
    case 0xe5: return {0x36, false};  // RShift
    case 0xe6: return {0x38, true};   // RAlt
    case 0xe7: return {0x5C, true};   // RWin
    default:
      if (u >= 0x3a && u <= 0x45)  // F1..F12(扫描码不连续段简化:仅 F1-F10)
        return {static_cast<uint16_t>(0x3B + (u - 0x3a)), false};
      return {0, false};
  }
}

class SendInputInjector : public InputInjector {
 public:
  Capability capability() const override { return Capability::FullControl; }
  bool start() override {
    // 虚拟桌面范围供绝对坐标归一化(0..65535)。
    vx_ = GetSystemMetrics(SM_XVIRTUALSCREEN);
    vy_ = GetSystemMetrics(SM_YVIRTUALSCREEN);
    vw_ = GetSystemMetrics(SM_CXVIRTUALSCREEN);
    vh_ = GetSystemMetrics(SM_CYVIRTUALSCREEN);
    if (vw_ <= 0 || vh_ <= 0) {
      error_ = "GetSystemMetrics virtual screen failed";
      return false;
    }
    started_ = true;
    return true;
  }
  void stop() override { started_ = false; }

  bool inject(const InputEvent& event,
              const std::optional<ResolvedPoint>& point) override {
    if (!started_) {
      error_ = "injector not started";
      return false;
    }
    auto mouse_input = [&](DWORD flags, DWORD data) -> bool {
      if (!point) {
        error_ = "coordinate event without resolved point";
        return false;
      }
      INPUT in{};
      in.type = INPUT_MOUSE;
      in.mi.dx = static_cast<LONG>(
          (static_cast<double>(point->virtual_x - vx_) * 65535.0) / vw_);
      in.mi.dy = static_cast<LONG>(
          (static_cast<double>(point->virtual_y - vy_) * 65535.0) / vh_);
      in.mi.mouseData = data;
      in.mi.dwFlags = flags | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK;
      return send(in);
    };
    return std::visit(
        [&](const auto& v) -> bool {
          using T = std::decay_t<decltype(v)>;
          if constexpr (std::is_same_v<T, MouseMove>) {
            return mouse_input(MOUSEEVENTF_MOVE, 0);
          } else if constexpr (std::is_same_v<T, MouseButtonEvent>) {
            DWORD flag = 0, data = 0;
            switch (v.button) {
              case MouseButton::Left:
                flag = v.pressed ? MOUSEEVENTF_LEFTDOWN : MOUSEEVENTF_LEFTUP; break;
              case MouseButton::Right:
                flag = v.pressed ? MOUSEEVENTF_RIGHTDOWN : MOUSEEVENTF_RIGHTUP; break;
              case MouseButton::Middle:
                flag = v.pressed ? MOUSEEVENTF_MIDDLEDOWN : MOUSEEVENTF_MIDDLEUP; break;
              case MouseButton::Back:
                flag = v.pressed ? MOUSEEVENTF_XDOWN : MOUSEEVENTF_XUP;
                data = XBUTTON1; break;
              case MouseButton::Forward:
                flag = v.pressed ? MOUSEEVENTF_XDOWN : MOUSEEVENTF_XUP;
                data = XBUTTON2; break;
            }
            return mouse_input(MOUSEEVENTF_MOVE | flag, data);
          } else if constexpr (std::is_same_v<T, Wheel>) {
            // 千分之一行 → WHEEL_DELTA(120/行),余数累积。
            // 协议正=向下,Windows 正=向上,取反。
            wheel_accum_y_ += v.delta_y_milli;
            wheel_accum_x_ += v.delta_x_milli;
            bool ok = true;
            if (wheel_accum_y_ >= 1000 || wheel_accum_y_ <= -1000) {
              int lines = wheel_accum_y_ / 1000;
              wheel_accum_y_ -= lines * 1000;
              ok = mouse_input(MOUSEEVENTF_WHEEL,
                               static_cast<DWORD>(-lines * WHEEL_DELTA)) && ok;
            }
            if (wheel_accum_x_ >= 1000 || wheel_accum_x_ <= -1000) {
              int lines = wheel_accum_x_ / 1000;
              wheel_accum_x_ -= lines * 1000;
              ok = mouse_input(MOUSEEVENTF_HWHEEL,
                               static_cast<DWORD>(lines * WHEEL_DELTA)) && ok;
            }
            return ok;
          } else if constexpr (std::is_same_v<T, Key>) {
            ScanCode sc = hid_to_scancode(v.code);
            if (!sc.code) {
              error_ = "unsupported HID key code";
              return false;
            }
            INPUT in{};
            in.type = INPUT_KEYBOARD;
            in.ki.wScan = sc.code;
            in.ki.dwFlags = KEYEVENTF_SCANCODE |
                            (sc.extended ? KEYEVENTF_EXTENDEDKEY : 0) |
                            (v.pressed ? 0 : KEYEVENTF_KEYUP);
            return send(in);
          } else if constexpr (std::is_same_v<T, TextInput>) {
            // KEYEVENTF_UNICODE 逐 UTF-16 code unit 上屏(IME 文本)。
            // UTF-8→UTF-16 转换 TODO(骨架未实现,不假装成功)。
            error_ = "text input not implemented on Windows skeleton "
                     "(needs UTF-8->UTF-16 + KEYEVENTF_UNICODE)";
            return false;
          } else if constexpr (std::is_same_v<T, Clipboard>) {
            error_ = "clipboard sync not implemented on Windows skeleton "
                     "(needs OpenClipboard/SetClipboardData on UI thread)";
            return false;
          } else {
            error_ = "annotation/file-drag handled by UI layer, not injector";
            return false;
          }
        },
        event);
  }

  std::string last_error() const override { return error_; }
  const char* name() const override { return "windows-sendinput"; }

 private:
  bool send(INPUT& in) {
    if (SendInput(1, &in, sizeof(INPUT)) != 1) {
      error_ = "SendInput blocked (UIPI/elevated target or secure desktop?)";
      return false;
    }
    return true;
  }
  bool started_ = false;
  int vx_ = 0, vy_ = 0, vw_ = 0, vh_ = 0;
  int32_t wheel_accum_x_ = 0, wheel_accum_y_ = 0;
  std::string error_;
};

}  // namespace

DisplayLayout enumerate_displays(std::string* error) {
  std::vector<DisplayRect> rects;
  for (auto& od : enum_outputs(error))
    rects.push_back(DisplayRect{od.info, od.origin_x, od.origin_y});
  return DisplayLayout(std::move(rects));
}
std::unique_ptr<FrameSource> make_frame_source(std::string*) {
  return std::make_unique<DxgiFrameSource>();
}
std::unique_ptr<InputInjector> make_injector(std::string*) {
  return std::make_unique<SendInputInjector>();
}
Capability platform_capability() { return Capability::FullControl; }
std::string platform_description() {
  return "Windows: DXGI Desktop Duplication + SendInput (UNVERIFIED skeleton); "
         "UAC/lock screen needs SYSTEM service (not included)";
}

}  // namespace llremote

#else  // 非 Windows:stub

namespace llremote {
namespace {
std::string reason() { return "Windows pipeline only available on Windows"; }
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

#endif
