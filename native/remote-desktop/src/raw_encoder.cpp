// 原始帧直通编码器:仅供自测/管线联调,不是生产编码路径。
// 包格式:[width u32 LE][height u32 LE][stride u32 LE][format u8][pad 3][像素]
#include "llremote/frame.h"

#include <cstring>

namespace llremote {
namespace {

class RawEncoder : public Encoder {
 public:
  bool open(const EncoderConfig& cfg) override {
    cfg_ = cfg;
    open_ = true;
    seq_ = 0;
    return true;
  }
  void close() override { open_ = false; }
  std::optional<EncodedPacket> encode(const Frame& frame, bool) override {
    if (!open_ || !frame.data) {
      error_ = "raw encoder not open or empty frame";
      return std::nullopt;
    }
    EncodedPacket p;
    p.codec = Codec::RawBgra;
    p.keyframe = true;  // 原始帧帧帧独立
    p.timestamp_ms = frame.timestamp_ms;
    p.sequence = ++seq_;
    p.data.resize(16 + frame.data_size);
    auto put32 = [&](size_t off, uint32_t v) {
      std::memcpy(p.data.data() + off, &v, 4);  // 小端主机约定,仅自测用
    };
    put32(0, frame.width);
    put32(4, frame.height);
    put32(8, frame.stride);
    p.data[12] = static_cast<uint8_t>(frame.format);
    std::memcpy(p.data.data() + 16, frame.data, frame.data_size);
    return p;
  }
  void request_keyframe() override {}
  std::string last_error() const override { return error_; }
  const char* name() const override { return "raw-passthrough"; }

 private:
  EncoderConfig cfg_;
  bool open_ = false;
  uint64_t seq_ = 0;
  std::string error_;
};

}  // namespace

std::unique_ptr<Encoder> make_raw_encoder() { return std::make_unique<RawEncoder>(); }

}  // namespace llremote
