// llremote/frame.h — 帧源 / 编码器抽象(媒体管线,平台原生层直通)。
//
// 方案 §5.2:截屏帧不进内核、不进 UI 框架,原生编码(硬编优先)
// 直推 WebRTC 视频轨。本接口只定义管线形状:FrameSource 产原始帧,
// Encoder 产编码包,SessionController 把包交给 PacketSink(接入层
// 转发到 WebRTC track / DataChannel)。真实硬编(VideoToolbox /
// MediaFoundation / VAAPI / NVENC)不在本骨架内,见 README 未验证项。
#pragma once

#include <cstdint>
#include <memory>
#include <optional>
#include <string>
#include <vector>

#include "llremote/types.h"

namespace llremote {

enum class PixelFormat : uint8_t {
  Bgra8888,  // DXGI / ScreenCaptureKit / XShm 常见输出
  Rgba8888,
  Nv12,      // 硬编友好;data 为 Y 平面后接交织 UV,见 stride 约定
};

struct Rect { int32_t x = 0, y = 0, w = 0, h = 0; };

/// 一帧原始画面。data 由帧源持有/填充,调用方在下一次 capture 前消费完
/// (编码或拷贝),不得跨帧持有指针。stride 为每行字节数(>= width*bpp)。
struct Frame {
  uint16_t display_id = 0;
  uint32_t width = 0;
  uint32_t height = 0;
  uint32_t stride = 0;
  PixelFormat format = PixelFormat::Bgra8888;
  const uint8_t* data = nullptr;
  size_t data_size = 0;
  int64_t timestamp_ms = 0;   // 采集时刻(单调或 Unix,由帧源注明)
  uint64_t sequence = 0;      // 帧源内单调递增
  std::vector<Rect> damage;   // 脏区;空 = 全帧(未知)
  bool cursor_included = false;
};

enum class CaptureResult : uint8_t {
  Ok,
  Timeout,      // 本周期无新帧(画面未变),不是错误
  Unavailable,  // 平台/权限不可用,last_error() 给原因
  Error,        // 采集失败,会话层应结束或降级并记日志
};

/// 截屏帧源。一台被控机一个实例;多显示器经 displays() 声明,
/// capture() 产出当前选定显示器的帧(set_display 切换)。
class FrameSource {
 public:
  virtual ~FrameSource() = default;
  virtual std::vector<DisplayInfo> displays() const = 0;
  virtual bool set_display(uint16_t display_id) = 0;
  virtual bool start() = 0;   // 申请权限/建管线;失败看 last_error()
  virtual void stop() = 0;
  virtual CaptureResult capture(Frame* out) = 0;
  virtual std::string last_error() const = 0;
  virtual const char* name() const = 0;
};

enum class Codec : uint8_t {
  H264,
  H265,  // WebRTC 承载碎片化,默认不协商(见 llcore remote_media)
  Vp8,   // 低端兜底
  Vp9,
  Av1,
  RawBgra /* 仅自测/局域网调试 */
};

struct EncoderConfig {
  Codec codec = Codec::H264;
  uint32_t width = 0;
  uint32_t height = 0;
  uint32_t fps = 30;
  uint32_t bitrate_bps = 4'000'000;
  uint32_t keyframe_interval_frames = 60;
  bool low_latency = true;  // 远控优先低延迟:B 帧关、lookahead 关
};

struct EncodedPacket {
  Codec codec = Codec::H264;
  bool keyframe = false;
  int64_t timestamp_ms = 0;
  uint64_t sequence = 0;
  std::vector<uint8_t> data;  // Annex-B / IVF 帧等,由 codec 约定
};

/// 视频编码器。encode 返回 nullopt 表示编码器内部缓冲未产出(正常)。
class Encoder {
 public:
  virtual ~Encoder() = default;
  virtual bool open(const EncoderConfig& cfg) = 0;
  virtual void close() = 0;
  virtual std::optional<EncodedPacket> encode(const Frame& frame,
                                              bool force_keyframe) = 0;
  virtual void request_keyframe() = 0;
  // QoS 动态调整(llcore remote_media::VideoQos 输出):实现应尽量
  // 在线改码率/帧率不重建编码器;不支持在线改的返回 false,
  // 会话层据此决定是否重开编码器(重开必须强制关键帧)。
  // 默认实现返回 false,旧实现无需改动。
  virtual bool set_bitrate_bps(uint32_t /*bps*/) { return false; }
  virtual bool set_fps(uint32_t /*fps*/) { return false; }
  virtual std::string last_error() const = 0;
  virtual const char* name() const = 0;
};

/// 原始帧直通"编码器"(BGRA 原样打包),仅供自测与管线联调,
/// 不是生产编码路径。实现见 src/raw_encoder.cpp。
std::unique_ptr<Encoder> make_raw_encoder();

/// libvpx VP8/VP9 真软编码器(回退链软档,硬编失败时用):
/// 运行时 dlopen 系统/打包 libvpx(LL_VPX_LIBRARY 可指路径),
/// 零链接期依赖。EncoderConfig.codec 须为 Vp8/Vp9;库缺失
/// 时 open() 失败并在 last_error() 给原因。实现见
/// src/vpx_encoder.cpp,与 Rust 侧 llwebrtc::vpx 同口径。
std::unique_ptr<Encoder> make_vpx_encoder();
/// 运行时 libvpx 是否可用(能力声明 encode_sw 依据;
/// 性能门仍须实测,见 llcore remote_media)。
bool vpx_soft_codec_available();
/// libvpx 版本串(如 "v1.14.0");不可用返回空串。
std::string vpx_soft_codec_version();

}  // namespace llremote
