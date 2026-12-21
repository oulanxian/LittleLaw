// llremote/data_channel.h — DataChannel 抽象 + 媒体帧封装/分片/背压
// + 键鼠线格式编解码(与内核 llcore remote_pipeline.rs 同一线格式)。
//
// 诚实标注:本仓库没有 libwebrtc,这里没有真 WebRTC 实现。
// DataChannel 是接缝——生产实现由各端原生壳用平台 WebRTC 栈
// (libwebrtc / 浏览器 RTCDataChannel)实现本接口:
// send→RTCDataChannel.send,buffered_amount→bufferedAmount,
// try_recv←onmessage 队列。本目录只提供 LoopbackDataChannel
// 供联调与自测。键鼠走 DataChannel 是既定设计;视频走
// DataChannel 只是骨架/低帧率兜底,生产媒体应走 WebRTC
// 视频轨(RTP),届时信封/分片层被平台 track sender 替代,
// 授权门控/背压/QoS 逻辑保留。
//
// 线格式(与 Rust 侧逐字节一致,改一处必须同步另一处):
//   媒体信封: "LLRM" ver=1 kind session_id u64 LE + kind 载荷
//     kind=1 帧: seq u64, ts i64, display u16, w u32, h u32,
//       codec u8(见 codec_wire_byte), flags u8(bit0=关键帧),
//       payload_len u32, payload
//     kind=2 关键帧请求: last_frame_seq u64
//     kind=3 QoS 反馈: rtt/loss/encode/queued/changed 各 u32
//   分片(webrtc_bridge LLF1): "LLF1" msg_id u32 index u16
//     count u16 total u32 + 载荷,每帧 ≤64KiB;不超限且不以
//     LLF1 开头的消息原样一帧。
//   键鼠: remote.rs RemoteMessage kind=5(Input):
//     [ver=1][kind=5][payload_len u32 LE][session u64][seq u64]
//     [event_kind u8][事件字段…],字段布局见 remote.rs encode_input。
#pragma once

#include <cstdint>
#include <deque>
#include <functional>
#include <map>
#include <memory>
#include <optional>
#include <set>
#include <string>
#include <utility>
#include <vector>

#include "llremote/frame.h"
#include "llremote/types.h"

namespace llremote {

class SessionController;

inline constexpr const char* kMediaChannelLabel = "littlelaw-remote-media";
inline constexpr const char* kInputReliableChannelLabel = "littlelaw-remote-input";
inline constexpr const char* kInputPointerChannelLabel = "littlelaw-remote-pointer";
inline constexpr size_t kMaxDataChannelFrameBytes = 64 * 1024;
inline constexpr size_t kMaxMediaPayloadBytes = 8 * 1024 * 1024;

/// DataChannel 配置(对应 RTCDataChannelInit)。
/// max_retransmits / max_packet_life_time_ms 为 -1 表示未设置(可靠)。
struct DataChannelConfig {
  std::string label;
  bool ordered = true;
  int32_t max_retransmits = -1;
  int32_t max_packet_life_time_ms = -1;

  /// 媒体骨架通道:有序可靠(分片重组依赖不丢片),
  /// 背压靠发送侧丢帧而非通道积压。
  static DataChannelConfig media();
  /// 键鼠可靠类(按键/按钮/文本/剪贴板):有序可靠。
  static DataChannelConfig input_reliable();
  /// 指针类(移动/滚轮/标注):无序不重传,过期包可丢。
  static DataChannelConfig input_pointer();
};

/// DataChannel 发送/接收抽象——与真 WebRTC 的接缝(见文件头)。
/// send 入参是已分片的单帧(≤64KiB);buffered_amount 对应
/// RTCDataChannel.bufferedAmount,是背压判定输入。
class DataChannel {
 public:
  virtual ~DataChannel() = default;
  virtual const DataChannelConfig& config() const = 0;
  virtual bool is_open() const = 0;
  virtual size_t buffered_amount() const = 0;
  /// 发送一帧;关闭/超限/缓冲满返回 false,last_error() 给原因。
  virtual bool send(const std::vector<uint8_t>& frame) = 0;
  /// 取一条对端消息(onmessage 队列),无则 nullopt。
  virtual std::optional<std::vector<uint8_t>> try_recv() = 0;
  virtual std::string last_error() const = 0;
  virtual const char* name() const = 0;
};

/// Loopback DataChannel:一对互连内存队列,模拟 SCTP 缓冲
/// (buffered_amount = 对端未消费的排队字节)。仅联调/自测,
/// 不是生产传输。capacity_bytes=0 表示不限。
class LoopbackDataChannel : public DataChannel {
 public:
  struct Queue {
    std::deque<std::vector<uint8_t>> messages;
    size_t bytes = 0;
  };

  LoopbackDataChannel(DataChannelConfig config,
                      std::shared_ptr<Queue> inbox,
                      std::shared_ptr<Queue> outbox, size_t capacity_bytes)
      : config_(std::move(config)),
        inbox_(std::move(inbox)),
        outbox_(std::move(outbox)),
        capacity_bytes_(capacity_bytes) {}

  const DataChannelConfig& config() const override { return config_; }
  bool is_open() const override { return open_; }
  size_t buffered_amount() const override { return outbox_->bytes; }
  bool send(const std::vector<uint8_t>& frame) override;
  std::optional<std::vector<uint8_t>> try_recv() override;
  std::string last_error() const override { return error_; }
  const char* name() const override { return "loopback"; }

  void set_open(bool open) { open_ = open; }
  void set_capacity_bytes(size_t capacity) { capacity_bytes_ = capacity; }
  size_t queued_messages() const { return inbox_->messages.size(); }

 private:
  DataChannelConfig config_;
  std::shared_ptr<Queue> inbox_;
  std::shared_ptr<Queue> outbox_;
  size_t capacity_bytes_ = 0;
  bool open_ = true;
  std::string error_;
};

/// 建一对互连 loopback 通道(同一条 DC 的两端)。
std::pair<std::unique_ptr<LoopbackDataChannel>,
          std::unique_ptr<LoopbackDataChannel>>
make_loopback_pair(DataChannelConfig config, size_t capacity_bytes = 0);

// ---- 媒体信封 ----

/// codec 线字节:与 llcore remote_media::VideoCodec 判别值一致
/// (Vp8=0 Vp9=1 Av1=2 H264=3 H265=4),RawBgra=255。
/// 注意与本目录 Codec 枚举的数值顺序不同,勿直接强转。
uint8_t codec_wire_byte(Codec codec);
std::optional<Codec> codec_from_wire_byte(uint8_t v);

struct MediaFramePacket {
  uint64_t session_id = 0;
  uint64_t sequence = 0;
  int64_t timestamp_ms = 0;
  uint16_t display_id = 0;
  uint32_t width = 0;
  uint32_t height = 0;
  Codec codec = Codec::RawBgra;
  bool keyframe = false;
  std::vector<uint8_t> payload;
};

/// 编码媒体帧信封;非法字段返回 nullopt 并经 error 说明。
std::optional<std::vector<uint8_t>> encode_media_frame(
    const MediaFramePacket& packet, std::string* error);
/// 解码媒体帧信封(严格校验);控制类消息(kind 2/3)在此拒绝,
/// 用 decode_media_control 处理。
std::optional<MediaFramePacket> decode_media_frame(
    const std::vector<uint8_t>& bytes, std::string* error);

struct QosFeedback {
  uint64_t session_id = 0;
  uint32_t rtt_ms = 0;
  uint32_t loss_permille = 0;
  uint32_t encode_ms = 0;
  uint32_t queued_frames = 0;
  uint32_t changed_permille = 0;
};

std::optional<std::vector<uint8_t>> encode_qos_feedback(
    const QosFeedback& feedback, std::string* error);
std::optional<std::vector<uint8_t>> encode_keyframe_request(
    uint64_t session_id, uint64_t last_frame_seq, std::string* error);

/// 控制类媒体消息(kind=2/3)解码结果;帧消息返回 nullopt。
struct MediaControl {
  bool is_keyframe_request = false;
  uint64_t session_id = 0;
  uint64_t last_frame_seq = 0;  // 关键帧请求时有效
  QosFeedback feedback;         // QoS 反馈时有效
};
std::optional<MediaControl> decode_media_control(
    const std::vector<uint8_t>& bytes, std::string* error);

// ---- 分片 / 重组(webrtc_bridge LLF1 同格式) ----

/// 把消息切成 ≤64KiB 的通道帧:不超限且不以 LLF1 开头时原样
/// 一帧;超限分片。msg_id 每消息递增,供接收侧区分交错消息。
std::optional<std::vector<std::vector<uint8_t>>> fragment_message(
    const std::vector<uint8_t>& bytes, uint32_t msg_id, std::string* error);

/// 分片重组器:原样帧透传,分片帧按 msg_id/index 重组,
/// 支持乱序/重复/交错。畸形分片返回 nullopt 并经 error 说明
/// (与"分片未齐"区分:error 非空即畸形)。
class MessageReassembler {
 public:
  std::optional<std::vector<uint8_t>> push(
      const std::vector<uint8_t>& frame, std::string* error);
  size_t pending() const { return assemblies_.size(); }

 private:
  struct Assembly {
    uint16_t count = 0;
    size_t total = 0;
    std::vector<std::optional<std::vector<uint8_t>>> parts;
    size_t received = 0;
  };
  std::map<uint32_t, Assembly> assemblies_;
  std::deque<uint32_t> order_;
  std::deque<uint32_t> completed_;
};

// ---- 媒体发送出口:授权门控 + 背压丢帧 ----

struct BackpressureConfig {
  size_t high_water_bytes = 512 * 1024;
  size_t hard_cap_bytes = 2 * 1024 * 1024;
  bool valid() const {
    return high_water_bytes > 0 && hard_cap_bytes > high_water_bytes;
  }
};

enum class PacketSendResult : uint8_t {
  Sent,
  DroppedUnauthorized,
  DroppedBackpressure,
  DroppedWaitingKeyframe,
  ChannelClosed,
  TooLarge,
  SendFailed,
};

struct PacketSinkStats {
  uint64_t frames_sent = 0;
  uint64_t bytes_sent = 0;
  uint64_t fragments_sent = 0;
  uint64_t dropped_unauthorized = 0;
  uint64_t dropped_backpressure = 0;
  uint64_t dropped_waiting_keyframe = 0;
};

/// EncodedPacket → 媒体信封 → 分片 → DataChannel 的发送出口,
/// 带授权门控与背压丢帧(高水位丢非关键帧并等待关键帧,
/// 硬上限连关键帧也丢;与 llcore remote_pipeline::MediaSender
/// 同口径)。典型接法:SessionCallbacks.on_packet 绑定
/// callback(),authorize/revoke 与 SessionController 会话起止同步。
/// 非线程安全,由媒体线程单线程持有(与 SessionController 同约定)。
class DataChannelPacketSink {
 public:
  DataChannelPacketSink(DataChannel* channel, BackpressureConfig config)
      : channel_(channel), config_(config) {}

  /// 绑定已授权会话;新会话首帧必须是关键帧。
  void authorize(uint64_t session_id) {
    session_id_ = session_id;
    waiting_keyframe_ = true;
  }
  /// 会话结束/一键断开:立即停发。
  void revoke() {
    session_id_ = 0;
    waiting_keyframe_ = true;
  }
  bool authorized() const { return session_id_ != 0; }
  bool waiting_keyframe() const { return waiting_keyframe_; }
  const PacketSinkStats& stats() const { return stats_; }
  std::string last_error() const { return error_; }

  /// EncodedPacket 不带显示器/尺寸,发送前经此设置
  /// (显示器切换/分辨率变化时更新)。
  void set_frame_geometry(uint16_t display_id, uint32_t width, uint32_t height) {
    display_id_ = display_id;
    width_ = width;
    height_ = height;
  }

  PacketSendResult send_packet(const EncodedPacket& packet);

  /// 适配 SessionCallbacks.on_packet 的回调(捕获 this,
  /// 生命周期须覆盖 SessionController)。
  std::function<void(const EncodedPacket&)> callback() {
    return [this](const EncodedPacket& p) { send_packet(p); };
  }

 private:
  DataChannel* channel_;
  BackpressureConfig config_;
  uint64_t session_id_ = 0;
  uint16_t display_id_ = 0;
  uint32_t width_ = 0;
  uint32_t height_ = 0;
  uint32_t next_msg_id_ = 1;
  bool waiting_keyframe_ = true;
  PacketSinkStats stats_;
  std::string error_;
};

// ---- 键鼠线格式(remote.rs RemoteMessage kind=5) ----

/// 编码一条输入消息;事件非法(validate_event 不过)或
/// session/seq 为 0 返回 nullopt。
std::optional<std::vector<uint8_t>> encode_input_message(
    uint64_t session_id, uint64_t seq, const InputEvent& event,
    std::string* error);

struct DecodedInput {
  uint64_t session_id = 0;
  uint64_t seq = 0;
  InputEvent event = MouseMove{0, 0, 0};
};

/// 解码一条输入消息(严格校验:版本/种类/长度/枚举/保留位)。
std::optional<DecodedInput> decode_input_message(
    const std::vector<uint8_t>& bytes, std::string* error);

/// 排空输入通道:逐条解码 → session 与 SessionController
/// 已授权会话核对 → SessionController::on_input(授权/能力/
/// 权限/序号门控)→ 注入器(X11 真注入即经此路径)。
/// 返回 false 表示出现畸形字节(error 说明,已处理的不回滚);
/// injected/dropped 为本次计数(可为 nullptr)。
bool pump_input_channel(DataChannel& channel, SessionController& controller,
                        int* injected, int* dropped, std::string* error);

}  // namespace llremote
