// libvpx VP8/VP9 真软编码器(运行时 dlopen,零链接期依赖)。
//
// 与 Rust 侧 native/llwebrtc/src/vpx.rs 同一选型与口径:
// 纯 Rust/C++ 均无成熟 VP8/VP9 编码器;链接期依赖 libvpx
// 会让所有构建机必须装 libvpx-dev,而软编只是回退链的
// 可选档(硬编优先)。故运行时 dlopen 系统/打包 libvpx
// (LL_VPX_LIBRARY 可指路径),缺库时 open() 失败并给详细
// 原因,会话层据此降级,不假装可用。
//
// FFI 只用 libvpx 稳定 C ABI:超尺寸零初始化缓冲 + 经
// libvpx 1.14 头文件实测的早期字段偏移,其余由
// vpx_codec_enc_config_default 填充;init 传 ABI 版本号,
// 不符返回 ABI_MISMATCH 后逐个试已知版本。色彩转换
// BGRA/RGBA/NV12 -> I420 BT.601 limited,与 Rust 侧一致。
//
// 诚实边界:仅 Linux 本机实测(libvpx 1.14.0);Windows
// LoadLibrary 路径未实现(open 明确报错);macOS dlopen
// 候选名写了但未验证。硬编仍是平台层的事。
#include "llremote/frame.h"

#include <algorithm>
#include <array>
#include <cstdlib>
#include <cstring>
#include <thread>

#if defined(__unix__) || defined(__APPLE__)
#include <dlfcn.h>
#define LLREMOTE_HAVE_DLOPEN 1
#endif

namespace llremote {
namespace {

// libvpx C ABI 常量(1.14 头文件核对,同 Rust 侧)。
constexpr int kVpxOk = 0;
constexpr int kVpxAbiMismatch = 3;
constexpr int kImgFmtI420 = 258;
constexpr unsigned long kDlRealtime = 1;
constexpr uint32_t kEflagForceKf = 1u << 0;
constexpr uint32_t kFrameIsKey = 0x1u;
constexpr int kCxFramePkt = 0;
constexpr int kCtrlCpuUsed = 13;        // VP8/VP9 共用
constexpr int kCtrlTokenPartitions = 18;
constexpr int kCtrlTileColumns = 33;    // VP9
constexpr int kCtrlRowMt = 55;          // VP9
constexpr int kEncAbiCandidates[] = {34, 33, 32, 31, 30, 29, 28,
                                     27, 26, 25, 24, 23, 22, 21, 20};
// vpx_codec_enc_cfg_t 字段偏移(字节)。
constexpr size_t kCfgThreads = 4;
constexpr size_t kCfgW = 12;
constexpr size_t kCfgH = 16;
constexpr size_t kCfgTimebaseNum = 28;
constexpr size_t kCfgTimebaseDen = 32;
constexpr size_t kCfgErrorResilient = 36;
constexpr size_t kCfgLag = 44;
constexpr size_t kCfgRcEndUsage = 72;   // VPX_CBR=1
constexpr size_t kCfgRcTargetKbps = 112;
constexpr size_t kCfgKfMode = 160;      // VPX_KF_AUTO=1
constexpr size_t kCfgKfMinDist = 164;
constexpr size_t kCfgKfMaxDist = 168;
// vpx_image_t / vpx_codec_cx_pkt_t 字段偏移(字节)。
constexpr size_t kImgCs = 4;
constexpr size_t kImgRange = 8;
constexpr size_t kImgPlanes = 48;
constexpr size_t kImgStride = 80;
constexpr size_t kPktKind = 0;
constexpr size_t kPktFrameBuf = 8;
constexpr size_t kPktFrameSz = 16;
constexpr size_t kPktFrameFlags = 40;

struct VpxLib {
  void* handle = nullptr;
  const char* (*version_str)() = nullptr;
  const char* (*err_to_string)(int) = nullptr;
  void* (*vp8_cx)() = nullptr;
  void* (*vp9_cx)() = nullptr;
  int (*enc_config_default)(void*, void*, unsigned int) = nullptr;
  int (*enc_init_ver)(void*, void*, const void*, int64_t, int) = nullptr;
  int (*enc_config_set)(void*, const void*) = nullptr;
  int (*encode)(void*, const void*, int64_t, unsigned long, uint32_t,
                unsigned long) = nullptr;
  const void* (*get_cx_data)(void*, const void**) = nullptr;
  int (*destroy)(void*) = nullptr;
  int (*control)(void*, int, ...) = nullptr;
  void* (*img_alloc)(void*, int, unsigned int, unsigned int,
                     unsigned int) = nullptr;
  void (*img_free)(void*) = nullptr;
};

const VpxLib* load_lib() {
  static const VpxLib* lib = []() -> const VpxLib* {
#ifdef LLREMOTE_HAVE_DLOPEN
    std::vector<std::string> names;
    if (const char* env = std::getenv("LL_VPX_LIBRARY"); env && *env)
      names.emplace_back(env);
    for (const char* n : {"libvpx.so.9", "libvpx.so.8", "libvpx.so.7",
                          "libvpx.so.6", "libvpx.so", "libvpx.dylib",
                          "libvpx.9.dylib"})
      names.emplace_back(n);
    for (const auto& name : names) {
      void* h = dlopen(name.c_str(), RTLD_NOW | RTLD_LOCAL);
      if (!h) continue;
      auto* l = new VpxLib();
      l->handle = h;
      bool ok = true;
      auto sym = [&](const char* s, auto** out) {
        *out = reinterpret_cast<std::decay_t<decltype(*out)>>(
            dlsym(h, s));
        if (!*out) ok = false;
      };
      sym("vpx_codec_version_str", &l->version_str);
      sym("vpx_codec_err_to_string", &l->err_to_string);
      sym("vpx_codec_vp8_cx", &l->vp8_cx);
      sym("vpx_codec_vp9_cx", &l->vp9_cx);
      sym("vpx_codec_enc_config_default", &l->enc_config_default);
      sym("vpx_codec_enc_init_ver", &l->enc_init_ver);
      sym("vpx_codec_enc_config_set", &l->enc_config_set);
      sym("vpx_codec_encode", &l->encode);
      sym("vpx_codec_get_cx_data", &l->get_cx_data);
      sym("vpx_codec_destroy", &l->destroy);
      sym("vpx_codec_control_", &l->control);
      sym("vpx_img_alloc", &l->img_alloc);
      sym("vpx_img_free", &l->img_free);
      if (ok) return l;
      delete l;
    }
#endif
    return nullptr;
  }();
  return lib;
}

void put_u32(uint8_t* buf, size_t off, uint32_t v) {
  std::memcpy(buf + off, &v, 4);
}
template <typename T>
T get_at(const void* p, size_t off) {
  T v;
  std::memcpy(&v, static_cast<const uint8_t*>(p) + off, sizeof(T));
  return v;
}

class VpxEncoder : public Encoder {
 public:
  ~VpxEncoder() override { close(); }

  bool open(const EncoderConfig& cfg) override {
    close();
    if (cfg.codec != Codec::Vp8 && cfg.codec != Codec::Vp9) {
      error_ = "libvpx soft encoder only supports vp8/vp9";
      return false;
    }
    lib_ = load_lib();
    if (!lib_) {
      error_ =
          "libvpx not available (not bundled and no system libvpx); "
          "soft vp8/vp9 tier unavailable";
      return false;
    }
    cfg_ = cfg;
    if (cfg_.fps == 0) cfg_.fps = 30;
    if (cfg_.bitrate_bps == 0) cfg_.bitrate_bps = 2'000'000;
    // 尺寸可在首帧确定(EncoderConfig 允许 0);此处只记配置,
    // 真正 init 延到首帧或尺寸已知时,避免用 0 尺寸建编码器。
    open_ = true;
    force_keyframe_ = true;
    seq_ = 0;
    if (cfg_.width > 0 && cfg_.height > 0)
      return init_ctx(even(cfg_.width), even(cfg_.height));
    return true;
  }

  void close() override {
    if (ctx_ready_) {
      lib_->destroy(ctx_.data());
      ctx_ready_ = false;
    }
    if (img_) {
      lib_->img_free(img_);
      img_ = nullptr;
    }
    open_ = false;
    coded_w_ = coded_h_ = 0;
  }

  std::optional<EncodedPacket> encode(const Frame& frame,
                                      bool force_keyframe) override {
    if (!open_ || !frame.data || frame.width == 0 || frame.height == 0) {
      error_ = "vpx encoder not open or empty frame";
      return std::nullopt;
    }
    const uint32_t cw = even(frame.width);
    const uint32_t ch = even(frame.height);
    if (!ctx_ready_ || cw != coded_w_ || ch != coded_h_) {
      if (!init_ctx(cw, ch)) return std::nullopt;
    }
    if (!convert_to_i420(frame)) return std::nullopt;
    const bool force = force_keyframe || force_keyframe_;
    const int err = lib_->encode(ctx_.data(), img_, pts_++, 1,
                                 force ? kEflagForceKf : 0, kDlRealtime);
    if (err != kVpxOk) {
      error_ = std::string("libvpx encode: ") + lib_->err_to_string(err);
      return std::nullopt;
    }
    EncodedPacket p;
    p.codec = cfg_.codec;
    p.timestamp_ms = frame.timestamp_ms;
    p.sequence = ++seq_;
    const void* iter = nullptr;
    while (const void* pkt = lib_->get_cx_data(ctx_.data(), &iter)) {
      if (get_at<int>(pkt, kPktKind) != kCxFramePkt) continue;
      const auto* buf = get_at<const uint8_t*>(pkt, kPktFrameBuf);
      const size_t sz = get_at<size_t>(pkt, kPktFrameSz);
      if (get_at<uint32_t>(pkt, kPktFrameFlags) & kFrameIsKey)
        p.keyframe = true;
      if (buf && sz > 0) p.data.insert(p.data.end(), buf, buf + sz);
    }
    if (p.data.empty()) {
      // 编码器缓冲/丢帧:非失败,保持关键帧要求。
      force_keyframe_ = force;
      return std::nullopt;
    }
    force_keyframe_ = false;
    return p;
  }

  void request_keyframe() override { force_keyframe_ = true; }

  bool set_bitrate_bps(uint32_t bps) override {
    if (bps == 0) return false;
    cfg_.bitrate_bps = std::max(bps, 50'000u);
    return apply_rate();
  }
  bool set_fps(uint32_t fps) override {
    if (fps == 0 || fps > 120) return false;
    cfg_.fps = fps;
    return apply_rate();
  }

  std::string last_error() const override { return error_; }
  const char* name() const override {
    return cfg_.codec == Codec::Vp9 ? "libvpx-vp9-sw" : "libvpx-vp8-sw";
  }

 private:
  static uint32_t even(uint32_t v) { return v + (v & 1u); }

  bool fill_cfg(uint32_t cw, uint32_t ch) {
    void* iface = cfg_.codec == Codec::Vp9 ? lib_->vp9_cx() : lib_->vp8_cx();
    const int err = lib_->enc_config_default(iface, cfg_buf_.data(), 0);
    if (err != kVpxOk) {
      error_ = std::string("libvpx enc_config_default: ") +
               lib_->err_to_string(err);
      return false;
    }
    const unsigned threads = std::clamp(
        std::thread::hardware_concurrency(), 1u, 4u);
    uint8_t* c = cfg_buf_.data();
    put_u32(c, kCfgThreads, threads);
    put_u32(c, kCfgW, cw);
    put_u32(c, kCfgH, ch);
    put_u32(c, kCfgTimebaseNum, 1);
    put_u32(c, kCfgTimebaseDen, cfg_.fps);
    put_u32(c, kCfgErrorResilient, 1);
    put_u32(c, kCfgLag, 0);
    put_u32(c, kCfgRcEndUsage, 1);  // CBR
    put_u32(c, kCfgRcTargetKbps, std::max(cfg_.bitrate_bps / 1000, 50u));
    put_u32(c, kCfgKfMode, 1);  // KF_AUTO
    put_u32(c, kCfgKfMinDist, 0);
    const uint32_t kf_max = cfg_.keyframe_interval_frames > 0
                                ? cfg_.keyframe_interval_frames
                                : std::max(cfg_.fps * 4, 30u);
    put_u32(c, kCfgKfMaxDist, kf_max);
    return true;
  }

  bool init_ctx(uint32_t cw, uint32_t ch) {
    if (ctx_ready_) {
      lib_->destroy(ctx_.data());
      ctx_ready_ = false;
    }
    if (img_) {
      lib_->img_free(img_);
      img_ = nullptr;
    }
    if (!fill_cfg(cw, ch)) return false;
    void* iface = cfg_.codec == Codec::Vp9 ? lib_->vp9_cx() : lib_->vp8_cx();
    int last_err = kVpxAbiMismatch;
    for (int abi : kEncAbiCandidates) {
      ctx_.fill(0);
      const int err =
          lib_->enc_init_ver(ctx_.data(), iface, cfg_buf_.data(), 0, abi);
      if (err == kVpxOk) {
        ctx_ready_ = true;
        break;
      }
      last_err = err;
      if (err != kVpxAbiMismatch) break;
    }
    if (!ctx_ready_) {
      error_ = std::string("libvpx enc_init: ") +
               lib_->err_to_string(last_err);
      return false;
    }
    coded_w_ = cw;
    coded_h_ = ch;
    pts_ = 0;
    force_keyframe_ = true;
    // cpuused:VP8 取 6,VP9 实时档取 5(同 Rust 侧)。
    int err = lib_->control(ctx_.data(), kCtrlCpuUsed,
                            cfg_.codec == Codec::Vp9 ? 5 : 6);
    if (err == kVpxOk && cfg_.codec == Codec::Vp8)
      err = lib_->control(ctx_.data(), kCtrlTokenPartitions, 2);
    if (err == kVpxOk && cfg_.codec == Codec::Vp9) {
      const int tile_cols = cw >= 1280 ? 2 : (cw >= 640 ? 1 : 0);
      err = lib_->control(ctx_.data(), kCtrlTileColumns, tile_cols);
      if (err == kVpxOk)
        err = lib_->control(ctx_.data(), kCtrlRowMt, 1u);
    }
    if (err != kVpxOk) {
      error_ = std::string("libvpx control: ") + lib_->err_to_string(err);
      return false;
    }
    img_ = lib_->img_alloc(nullptr, kImgFmtI420, cw, ch, 1);
    if (!img_) {
      error_ = "libvpx img_alloc failed";
      return false;
    }
    put_u32(static_cast<uint8_t*>(img_), kImgCs, 1);     // BT.601
    put_u32(static_cast<uint8_t*>(img_), kImgRange, 0);  // studio/limited
    return true;
  }

  bool apply_rate() {
    if (!ctx_ready_) return true;  // 首帧 init 时按新值建
    uint8_t* c = cfg_buf_.data();
    put_u32(c, kCfgTimebaseDen, cfg_.fps);
    put_u32(c, kCfgRcTargetKbps, std::max(cfg_.bitrate_bps / 1000, 50u));
    const int err = lib_->enc_config_set(ctx_.data(), cfg_buf_.data());
    if (err != kVpxOk) {
      // 不被接受:销毁,下一帧按新参数重建并强制关键帧。
      lib_->destroy(ctx_.data());
      ctx_ready_ = false;
      coded_w_ = coded_h_ = 0;
    }
    return true;
  }

  bool convert_to_i420(const Frame& frame) {
    uint8_t* planes[3];
    int strides[3];
    for (int i = 0; i < 3; ++i) {
      planes[i] = get_at<uint8_t*>(img_, kImgPlanes + i * 8);
      strides[i] = get_at<int>(img_, kImgStride + i * 4);
      if (!planes[i]) {
        error_ = "libvpx image plane null";
        return false;
      }
    }
    auto src_rgb = [&](uint32_t x, uint32_t y, int* r, int* g, int* b) {
      const uint32_t sx = std::min(x, frame.width - 1);
      const uint32_t sy = std::min(y, frame.height - 1);
      const uint8_t* px = frame.data + sy * frame.stride + sx * 4;
      if (frame.format == PixelFormat::Bgra8888) {
        *b = px[0]; *g = px[1]; *r = px[2];
      } else {
        *r = px[0]; *g = px[1]; *b = px[2];
      }
    };
    if (frame.format == PixelFormat::Nv12) {
      for (uint32_t y = 0; y < coded_h_; ++y) {
        const uint32_t sy = std::min(y, frame.height - 1);
        const uint8_t* src = frame.data + sy * frame.stride;
        uint8_t* dst = planes[0] + y * strides[0];
        std::memcpy(dst, src, frame.width);
        if (coded_w_ > frame.width) dst[frame.width] = src[frame.width - 1];
      }
      const uint8_t* uv = frame.data + frame.stride * frame.height;
      for (uint32_t y = 0; y < coded_h_ / 2; ++y) {
        const uint32_t sy = std::min(y * 2, frame.height - 1) / 2;
        const uint8_t* src = uv + sy * frame.stride;
        for (uint32_t x = 0; x < coded_w_ / 2; ++x) {
          const uint32_t sx = std::min(x * 2, frame.width - 1);
          planes[1][y * strides[1] + x] = src[sx];
          planes[2][y * strides[2] + x] = src[sx + 1];
        }
      }
      return true;
    }
    for (uint32_t y = 0; y < coded_h_; ++y) {
      uint8_t* dst_y = planes[0] + y * strides[0];
      for (uint32_t x = 0; x < coded_w_; ++x) {
        int r, g, b;
        src_rgb(x, y, &r, &g, &b);
        const int yy = ((66 * r + 129 * g + 25 * b + 128) >> 8) + 16;
        dst_y[x] = static_cast<uint8_t>(std::clamp(yy, 0, 255));
      }
      if (y % 2 == 0) {
        uint8_t* dst_u = planes[1] + (y / 2) * strides[1];
        uint8_t* dst_v = planes[2] + (y / 2) * strides[2];
        for (uint32_t x = 0; x < coded_w_; x += 2) {
          int r = 0, g = 0, b = 0;
          for (uint32_t dy = 0; dy < 2; ++dy)
            for (uint32_t dx = 0; dx < 2; ++dx) {
              int pr, pg, pb;
              src_rgb(x + dx, y + dy, &pr, &pg, &pb);
              r += pr; g += pg; b += pb;
            }
          r /= 4; g /= 4; b /= 4;
          const int u = ((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128;
          const int v = ((112 * r - 94 * g - 18 * b + 128) >> 8) + 128;
          dst_u[x / 2] = static_cast<uint8_t>(std::clamp(u, 0, 255));
          dst_v[x / 2] = static_cast<uint8_t>(std::clamp(v, 0, 255));
        }
      }
    }
    return true;
  }

  const VpxLib* lib_ = nullptr;
  EncoderConfig cfg_{};
  bool open_ = false;
  bool ctx_ready_ = false;
  bool force_keyframe_ = true;
  // 超尺寸零初始化缓冲:ctx 实测 56B、enc_cfg 504B(1.14)。
  std::array<uint8_t, 128> ctx_{};
  std::array<uint8_t, 1024> cfg_buf_{};
  void* img_ = nullptr;
  uint32_t coded_w_ = 0;
  uint32_t coded_h_ = 0;
  int64_t pts_ = 0;
  uint64_t seq_ = 0;
  std::string error_;
};

}  // namespace

bool vpx_soft_codec_available() { return load_lib() != nullptr; }

std::string vpx_soft_codec_version() {
  const VpxLib* lib = load_lib();
  return lib ? lib->version_str() : "";
}

std::unique_ptr<Encoder> make_vpx_encoder() {
  return std::make_unique<VpxEncoder>();
}

}  // namespace llremote
