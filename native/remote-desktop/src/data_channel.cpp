// DataChannel 抽象的 loopback 实现 + 媒体信封/分片/背压出口 +
// 键鼠线格式编解码。线格式与 llcore remote_pipeline.rs /
// remote.rs / webrtc_bridge.rs 逐字节一致(见 data_channel.h)。
#include "llremote/data_channel.h"

#include <algorithm>
#include <cstring>

#include "llremote/session.h"

namespace llremote {
namespace {

void set_error(std::string* error, const std::string& msg) {
  if (error) *error = msg;
}

void put_u16(std::vector<uint8_t>& out, uint16_t v) {
  out.push_back(static_cast<uint8_t>(v & 0xff));
  out.push_back(static_cast<uint8_t>((v >> 8) & 0xff));
}
void put_u32(std::vector<uint8_t>& out, uint32_t v) {
  for (int i = 0; i < 4; ++i) out.push_back(static_cast<uint8_t>((v >> (8 * i)) & 0xff));
}
void put_u64(std::vector<uint8_t>& out, uint64_t v) {
  for (int i = 0; i < 8; ++i) out.push_back(static_cast<uint8_t>((v >> (8 * i)) & 0xff));
}
void put_i32(std::vector<uint8_t>& out, int32_t v) {
  put_u32(out, static_cast<uint32_t>(v));
}
void put_i64(std::vector<uint8_t>& out, int64_t v) {
  put_u64(out, static_cast<uint64_t>(v));
}

struct Reader {
  const uint8_t* p;
  size_t len;
  size_t pos = 0;
  bool take(size_t n, const uint8_t** out) {
    if (len - pos < n) return false;
    *out = p + pos;
    pos += n;
    return true;
  }
  bool u8(uint8_t* v) {
    const uint8_t* b;
    if (!take(1, &b)) return false;
    *v = b[0];
    return true;
  }
  bool boolean(bool* v) {
    uint8_t b;
    if (!u8(&b) || b > 1) return false;
    *v = b == 1;
    return true;
  }
  bool u16(uint16_t* v) {
    const uint8_t* b;
    if (!take(2, &b)) return false;
    *v = static_cast<uint16_t>(b[0] | (b[1] << 8));
    return true;
  }
  bool u32(uint32_t* v) {
    const uint8_t* b;
    if (!take(4, &b)) return false;
    *v = 0;
    for (int i = 0; i < 4; ++i) *v |= static_cast<uint32_t>(b[i]) << (8 * i);
    return true;
  }
  bool i32(int32_t* v) {
    uint32_t u;
    if (!u32(&u)) return false;
    *v = static_cast<int32_t>(u);
    return true;
  }
  bool u64(uint64_t* v) {
    const uint8_t* b;
    if (!take(8, &b)) return false;
    *v = 0;
    for (int i = 0; i < 8; ++i) *v |= static_cast<uint64_t>(b[i]) << (8 * i);
    return true;
  }
  bool i64(int64_t* v) {
    uint64_t u;
    if (!u64(&u)) return false;
    *v = static_cast<int64_t>(u);
    return true;
  }
  bool done() const { return pos == len; }
};

constexpr size_t kFragmentHeaderBytes = 16;
constexpr size_t kFragmentPayloadBytes =
    kMaxDataChannelFrameBytes - kFragmentHeaderBytes;
constexpr size_t kMaxEnvelopeBytes = 16 * 1024 * 1024;
constexpr size_t kMaxConcurrentAssemblies = 8;

bool starts_with(const std::vector<uint8_t>& v, const char* magic) {
  return v.size() >= 4 && std::memcmp(v.data(), magic, 4) == 0;
}

}  // namespace

DataChannelConfig DataChannelConfig::media() {
  DataChannelConfig c;
  c.label = kMediaChannelLabel;
  c.ordered = true;
  return c;
}
DataChannelConfig DataChannelConfig::input_reliable() {
  DataChannelConfig c;
  c.label = kInputReliableChannelLabel;
  c.ordered = true;
  return c;
}
DataChannelConfig DataChannelConfig::input_pointer() {
  DataChannelConfig c;
  c.label = kInputPointerChannelLabel;
  c.ordered = false;
  c.max_retransmits = 0;
  return c;
}

bool LoopbackDataChannel::send(const std::vector<uint8_t>& frame) {
  if (!open_) {
    error_ = "data channel closed";
    return false;
  }
  if (frame.size() > kMaxDataChannelFrameBytes) {
    error_ = "frame exceeds data channel limit";
    return false;
  }
  if (capacity_bytes_ > 0 &&
      outbox_->bytes + frame.size() > capacity_bytes_) {
    error_ = "data channel buffer full";
    return false;
  }
  outbox_->bytes += frame.size();
  outbox_->messages.push_back(frame);
  return true;
}

std::optional<std::vector<uint8_t>> LoopbackDataChannel::try_recv() {
  if (inbox_->messages.empty()) return std::nullopt;
  auto msg = std::move(inbox_->messages.front());
  inbox_->messages.pop_front();
  inbox_->bytes -= msg.size();
  return msg;
}

std::pair<std::unique_ptr<LoopbackDataChannel>,
          std::unique_ptr<LoopbackDataChannel>>
make_loopback_pair(DataChannelConfig config, size_t capacity_bytes) {
  auto a_to_b = std::make_shared<LoopbackDataChannel::Queue>();
  auto b_to_a = std::make_shared<LoopbackDataChannel::Queue>();
  auto a = std::make_unique<LoopbackDataChannel>(config, b_to_a, a_to_b,
                                                 capacity_bytes);
  auto b = std::make_unique<LoopbackDataChannel>(std::move(config), a_to_b,
                                                 b_to_a, capacity_bytes);
  return {std::move(a), std::move(b)};
}

uint8_t codec_wire_byte(Codec codec) {
  switch (codec) {
    case Codec::Vp8: return 0;
    case Codec::Vp9: return 1;
    case Codec::Av1: return 2;
    case Codec::H264: return 3;
    case Codec::H265: return 4;
    case Codec::RawBgra: return 255;
  }
  return 255;
}

std::optional<Codec> codec_from_wire_byte(uint8_t v) {
  switch (v) {
    case 0: return Codec::Vp8;
    case 1: return Codec::Vp9;
    case 2: return Codec::Av1;
    case 3: return Codec::H264;
    case 4: return Codec::H265;
    case 255: return Codec::RawBgra;
    default: return std::nullopt;
  }
}

std::optional<std::vector<uint8_t>> encode_media_frame(
    const MediaFramePacket& packet, std::string* error) {
  if (packet.session_id == 0) {
    set_error(error, "media session_id must be nonzero");
    return std::nullopt;
  }
  if (packet.width == 0 || packet.width > 65535 || packet.height == 0 ||
      packet.height > 65535) {
    set_error(error, "invalid frame dimensions");
    return std::nullopt;
  }
  if (packet.payload.size() > kMaxMediaPayloadBytes) {
    set_error(error, "media payload too large");
    return std::nullopt;
  }
  std::vector<uint8_t> out;
  out.reserve(46 + packet.payload.size());
  out.insert(out.end(), {'L', 'L', 'R', 'M'});
  out.push_back(1);  // version
  out.push_back(1);  // kind=frame
  put_u64(out, packet.session_id);
  put_u64(out, packet.sequence);
  put_i64(out, packet.timestamp_ms);
  put_u16(out, packet.display_id);
  put_u32(out, packet.width);
  put_u32(out, packet.height);
  out.push_back(codec_wire_byte(packet.codec));
  out.push_back(packet.keyframe ? 1 : 0);
  put_u32(out, static_cast<uint32_t>(packet.payload.size()));
  out.insert(out.end(), packet.payload.begin(), packet.payload.end());
  return out;
}

std::optional<MediaFramePacket> decode_media_frame(
    const std::vector<uint8_t>& bytes, std::string* error) {
  if (bytes.size() < 46 || !starts_with(bytes, "LLRM")) {
    set_error(error, "bad media envelope magic");
    return std::nullopt;
  }
  if (bytes[4] != 1) {
    set_error(error, "unsupported media wire version");
    return std::nullopt;
  }
  if (bytes[5] != 1) {
    set_error(error, "not a media frame message");
    return std::nullopt;
  }
  Reader rd{bytes.data() + 6, bytes.size() - 6};
  MediaFramePacket packet;
  uint8_t codec_byte = 0, flags = 0;
  uint32_t payload_len = 0;
  if (!rd.u64(&packet.session_id) || !rd.u64(&packet.sequence) ||
      !rd.i64(&packet.timestamp_ms) || !rd.u16(&packet.display_id) ||
      !rd.u32(&packet.width) || !rd.u32(&packet.height) ||
      !rd.u8(&codec_byte) || !rd.u8(&flags) || !rd.u32(&payload_len)) {
    set_error(error, "media frame header truncated");
    return std::nullopt;
  }
  if (packet.session_id == 0) {
    set_error(error, "media session_id zero");
    return std::nullopt;
  }
  auto codec = codec_from_wire_byte(codec_byte);
  if (!codec) {
    set_error(error, "unknown media codec byte");
    return std::nullopt;
  }
  packet.codec = *codec;
  if (flags & ~1) {
    set_error(error, "media frame reserved flags set");
    return std::nullopt;
  }
  packet.keyframe = (flags & 1) == 1;
  if (payload_len > kMaxMediaPayloadBytes ||
      bytes.size() != 46 + payload_len) {
    set_error(error, "media frame length mismatch");
    return std::nullopt;
  }
  if (packet.width == 0 || packet.width > 65535 || packet.height == 0 ||
      packet.height > 65535) {
    set_error(error, "invalid frame dimensions");
    return std::nullopt;
  }
  packet.payload.assign(bytes.begin() + 46, bytes.end());
  return packet;
}

std::optional<std::vector<uint8_t>> encode_qos_feedback(
    const QosFeedback& feedback, std::string* error) {
  if (feedback.session_id == 0 || feedback.loss_permille > 1000 ||
      feedback.changed_permille > 1000) {
    set_error(error, "invalid qos feedback");
    return std::nullopt;
  }
  std::vector<uint8_t> out;
  out.insert(out.end(), {'L', 'L', 'R', 'M'});
  out.push_back(1);
  out.push_back(3);  // kind=qos feedback
  put_u64(out, feedback.session_id);
  put_u32(out, feedback.rtt_ms);
  put_u32(out, feedback.loss_permille);
  put_u32(out, feedback.encode_ms);
  put_u32(out, feedback.queued_frames);
  put_u32(out, feedback.changed_permille);
  return out;
}

std::optional<std::vector<uint8_t>> encode_keyframe_request(
    uint64_t session_id, uint64_t last_frame_seq, std::string* error) {
  if (session_id == 0) {
    set_error(error, "media session_id must be nonzero");
    return std::nullopt;
  }
  std::vector<uint8_t> out;
  out.insert(out.end(), {'L', 'L', 'R', 'M'});
  out.push_back(1);
  out.push_back(2);  // kind=keyframe request
  put_u64(out, session_id);
  put_u64(out, last_frame_seq);
  return out;
}

std::optional<MediaControl> decode_media_control(
    const std::vector<uint8_t>& bytes, std::string* error) {
  if (bytes.size() < 14 || !starts_with(bytes, "LLRM") || bytes[4] != 1) {
    set_error(error, "bad media envelope");
    return std::nullopt;
  }
  Reader rd{bytes.data() + 6, bytes.size() - 6};
  MediaControl control;
  if (!rd.u64(&control.session_id) || control.session_id == 0) {
    set_error(error, "media session_id zero");
    return std::nullopt;
  }
  if (bytes[5] == 2) {
    if (bytes.size() != 22 || !rd.u64(&control.last_frame_seq)) {
      set_error(error, "keyframe request length mismatch");
      return std::nullopt;
    }
    control.is_keyframe_request = true;
    return control;
  }
  if (bytes[5] == 3) {
    QosFeedback& f = control.feedback;
    f.session_id = control.session_id;
    if (bytes.size() != 34 || !rd.u32(&f.rtt_ms) ||
        !rd.u32(&f.loss_permille) || !rd.u32(&f.encode_ms) ||
        !rd.u32(&f.queued_frames) || !rd.u32(&f.changed_permille) ||
        f.loss_permille > 1000 || f.changed_permille > 1000) {
      set_error(error, "qos feedback length/range mismatch");
      return std::nullopt;
    }
    return control;
  }
  set_error(error, "not a media control message");
  return std::nullopt;
}

std::optional<std::vector<std::vector<uint8_t>>> fragment_message(
    const std::vector<uint8_t>& bytes, uint32_t msg_id, std::string* error) {
  if (bytes.size() > kMaxEnvelopeBytes) {
    set_error(error, "envelope too large for data channel");
    return std::nullopt;
  }
  if (bytes.size() <= kMaxDataChannelFrameBytes &&
      !starts_with(bytes, "LLF1")) {
    return std::vector<std::vector<uint8_t>>{bytes};
  }
  size_t count = (bytes.size() + kFragmentPayloadBytes - 1) /
                 kFragmentPayloadBytes;
  if (count == 0) count = 1;
  if (count > 65535) {
    set_error(error, "envelope too large for data channel");
    return std::nullopt;
  }
  std::vector<std::vector<uint8_t>> frames;
  frames.reserve(count);
  for (size_t index = 0; index < count; ++index) {
    size_t start = index * kFragmentPayloadBytes;
    size_t end = std::min(start + kFragmentPayloadBytes, bytes.size());
    std::vector<uint8_t> frame;
    frame.reserve(kFragmentHeaderBytes + (end - start));
    frame.insert(frame.end(), {'L', 'L', 'F', '1'});
    put_u32(frame, msg_id);
    put_u16(frame, static_cast<uint16_t>(index));
    put_u16(frame, static_cast<uint16_t>(count));
    put_u32(frame, static_cast<uint32_t>(bytes.size()));
    frame.insert(frame.end(), bytes.begin() + start, bytes.begin() + end);
    frames.push_back(std::move(frame));
  }
  return frames;
}

std::optional<std::vector<uint8_t>> MessageReassembler::push(
    const std::vector<uint8_t>& frame, std::string* error) {
  if (!starts_with(frame, "LLF1")) return frame;
  if (frame.size() < kFragmentHeaderBytes) {
    set_error(error, "fragment frame too short");
    return std::nullopt;
  }
  Reader rd{frame.data() + 4, frame.size() - 4};
  uint32_t msg_id = 0, total = 0;
  uint16_t index = 0, count = 0;
  rd.u32(&msg_id);
  rd.u16(&index);
  rd.u16(&count);
  rd.u32(&total);
  const uint8_t* payload = frame.data() + kFragmentHeaderBytes;
  size_t payload_len = frame.size() - kFragmentHeaderBytes;
  if (count == 0 || index >= count) {
    set_error(error, "fragment index out of range");
    return std::nullopt;
  }
  if (total > kMaxEnvelopeBytes) {
    set_error(error, "fragment total too large");
    return std::nullopt;
  }
  size_t expected_count =
      std::max<size_t>((total + kFragmentPayloadBytes - 1) /
                           kFragmentPayloadBytes,
                       1);
  if (count != expected_count) {
    set_error(error, "fragment count mismatch");
    return std::nullopt;
  }
  size_t expected_len =
      (static_cast<size_t>(index) + 1 == count)
          ? total - static_cast<size_t>(index) * kFragmentPayloadBytes
          : kFragmentPayloadBytes;
  if (payload_len != expected_len) {
    set_error(error, "fragment length mismatch");
    return std::nullopt;
  }
  if (std::find(completed_.begin(), completed_.end(), msg_id) !=
      completed_.end()) {
    return std::nullopt;  // 迟到重复片,非畸形
  }
  auto it = assemblies_.find(msg_id);
  if (it == assemblies_.end()) {
    while (assemblies_.size() >= kMaxConcurrentAssemblies &&
           !order_.empty()) {
      assemblies_.erase(order_.front());
      order_.pop_front();
    }
    Assembly assembly;
    assembly.count = count;
    assembly.total = total;
    assembly.parts.resize(count);
    it = assemblies_.emplace(msg_id, std::move(assembly)).first;
    order_.push_back(msg_id);
  }
  Assembly& assembly = it->second;
  if (assembly.count != count || assembly.total != total) {
    set_error(error, "fragment header changed mid-message");
    return std::nullopt;
  }
  if (!assembly.parts[index]) {
    assembly.parts[index] =
        std::vector<uint8_t>(payload, payload + payload_len);
    ++assembly.received;
  }
  if (assembly.received < assembly.count) return std::nullopt;
  std::vector<uint8_t> out;
  out.reserve(assembly.total);
  for (const auto& part : assembly.parts)
    out.insert(out.end(), part->begin(), part->end());
  assemblies_.erase(it);
  order_.erase(std::remove(order_.begin(), order_.end(), msg_id),
               order_.end());
  completed_.push_back(msg_id);
  while (completed_.size() > 32) completed_.pop_front();
  return out;
}

PacketSendResult DataChannelPacketSink::send_packet(
    const EncodedPacket& packet) {
  if (session_id_ == 0) {
    ++stats_.dropped_unauthorized;
    error_ = "no authorized session";
    return PacketSendResult::DroppedUnauthorized;
  }
  if (!channel_ || !channel_->is_open()) {
    ++stats_.dropped_unauthorized;
    error_ = "data channel closed";
    return PacketSendResult::ChannelClosed;
  }
  if (packet.data.size() > kMaxMediaPayloadBytes) {
    error_ = "media payload too large";
    return PacketSendResult::TooLarge;
  }
  if (waiting_keyframe_ && !packet.keyframe) {
    ++stats_.dropped_waiting_keyframe;
    error_ = "waiting for keyframe";
    return PacketSendResult::DroppedWaitingKeyframe;
  }
  size_t buffered = channel_->buffered_amount();
  size_t frame_bytes = 46 + packet.data.size();
  if (buffered >= config_.hard_cap_bytes ||
      (!packet.keyframe &&
       (buffered >= config_.high_water_bytes ||
        buffered + frame_bytes > config_.hard_cap_bytes))) {
    ++stats_.dropped_backpressure;
    waiting_keyframe_ = true;
    error_ = "data channel backpressure";
    return PacketSendResult::DroppedBackpressure;
  }
  MediaFramePacket frame;
  frame.session_id = session_id_;
  frame.sequence = packet.sequence;
  frame.timestamp_ms = packet.timestamp_ms;
  frame.display_id = display_id_;
  frame.width = width_;
  frame.height = height_;
  frame.codec = packet.codec;
  frame.keyframe = packet.keyframe;
  frame.payload = packet.data;
  auto envelope = encode_media_frame(frame, &error_);
  if (!envelope) return PacketSendResult::TooLarge;
  auto fragments = fragment_message(*envelope, next_msg_id_, &error_);
  if (!fragments) return PacketSendResult::TooLarge;
  next_msg_id_ = next_msg_id_ == 0xffffffff ? 1 : next_msg_id_ + 1;
  size_t sent_bytes = 0;
  for (const auto& fragment : *fragments) {
    if (!channel_->send(fragment)) {
      // 已发分片由对端重组器丢弃,不拼半帧;等下一关键帧恢复。
      waiting_keyframe_ = true;
      error_ = channel_->last_error();
      return PacketSendResult::SendFailed;
    }
    sent_bytes += fragment.size();
  }
  ++stats_.frames_sent;
  stats_.bytes_sent += sent_bytes;
  stats_.fragments_sent += fragments->size();
  if (packet.keyframe) waiting_keyframe_ = false;
  return PacketSendResult::Sent;
}

std::optional<std::vector<uint8_t>> encode_input_message(
    uint64_t session_id, uint64_t seq, const InputEvent& event,
    std::string* error) {
  if (session_id == 0 || seq == 0) {
    set_error(error, "input ids must be nonzero");
    return std::nullopt;
  }
  if (std::string err = validate_event(event); !err.empty()) {
    set_error(error, err);
    return std::nullopt;
  }
  std::vector<uint8_t> payload;
  put_u64(payload, session_id);
  put_u64(payload, seq);
  std::visit(
      [&](const auto& v) {
        using T = std::decay_t<decltype(v)>;
        if constexpr (std::is_same_v<T, MouseMove>) {
          payload.push_back(0);
          put_u16(payload, v.display_id);
          put_u32(payload, v.x);
          put_u32(payload, v.y);
        } else if constexpr (std::is_same_v<T, MouseButtonEvent>) {
          payload.push_back(1);
          put_u16(payload, v.display_id);
          put_u32(payload, v.x);
          put_u32(payload, v.y);
          payload.push_back(static_cast<uint8_t>(v.button));
          payload.push_back(v.pressed ? 1 : 0);
          payload.push_back(v.click_count);
        } else if constexpr (std::is_same_v<T, Wheel>) {
          payload.push_back(2);
          put_u16(payload, v.display_id);
          put_u32(payload, v.x);
          put_u32(payload, v.y);
          put_i32(payload, v.delta_x_milli);
          put_i32(payload, v.delta_y_milli);
        } else if constexpr (std::is_same_v<T, Key>) {
          payload.push_back(3);
          put_u32(payload, v.code);
          payload.push_back(v.pressed ? 1 : 0);
          put_u16(payload, v.modifiers.bits);
        } else if constexpr (std::is_same_v<T, TextInput>) {
          payload.push_back(4);
          put_u16(payload, static_cast<uint16_t>(v.text.size()));
          payload.insert(payload.end(), v.text.begin(), v.text.end());
        } else if constexpr (std::is_same_v<T, Clipboard>) {
          payload.push_back(5);
          payload.push_back(static_cast<uint8_t>(v.format));
          put_u32(payload, static_cast<uint32_t>(v.data.size()));
          payload.insert(payload.end(), v.data.begin(), v.data.end());
        } else if constexpr (std::is_same_v<T, FileDrag>) {
          payload.push_back(6);
          payload.push_back(static_cast<uint8_t>(v.phase));
          put_u16(payload, v.display_id);
          put_u32(payload, v.x);
          put_u32(payload, v.y);
          put_u16(payload, v.file_count);
          put_u64(payload, v.total_bytes);
        } else if constexpr (std::is_same_v<T, Annotation>) {
          payload.push_back(7);
          payload.push_back(static_cast<uint8_t>(v.kind));
          put_u16(payload, v.display_id);
          put_u32(payload, v.x);
          put_u32(payload, v.y);
          put_u32(payload, v.color_rgba);
        }
      },
      event);
  if (payload.size() > (1u << 20)) {
    set_error(error, "payload too large");
    return std::nullopt;
  }
  std::vector<uint8_t> out;
  out.push_back(1);  // wire version
  out.push_back(5);  // kind=Input
  put_u32(out, static_cast<uint32_t>(payload.size()));
  out.insert(out.end(), payload.begin(), payload.end());
  return out;
}

std::optional<DecodedInput> decode_input_message(
    const std::vector<uint8_t>& bytes, std::string* error) {
  if (bytes.size() < 6 || bytes[0] != 1 || bytes[1] != 5) {
    set_error(error, "not a remote input message");
    return std::nullopt;
  }
  Reader head{bytes.data() + 2, 4};
  uint32_t payload_len = 0;
  head.u32(&payload_len);
  if (payload_len > (1u << 20) || bytes.size() != 6 + payload_len) {
    set_error(error, "input frame length mismatch");
    return std::nullopt;
  }
  Reader rd{bytes.data() + 6, payload_len};
  DecodedInput decoded;
  uint8_t kind = 0;
  if (!rd.u64(&decoded.session_id) || !rd.u64(&decoded.seq) ||
      !rd.u8(&kind) || decoded.session_id == 0 || decoded.seq == 0) {
    set_error(error, "input ids must be nonzero");
    return std::nullopt;
  }
  bool ok = false;
  switch (kind) {
    case 0: {
      MouseMove v{};
      ok = rd.u16(&v.display_id) && rd.u32(&v.x) && rd.u32(&v.y);
      decoded.event = v;
      break;
    }
    case 1: {
      MouseButtonEvent v{};
      uint8_t button = 0;
      ok = rd.u16(&v.display_id) && rd.u32(&v.x) && rd.u32(&v.y) &&
           rd.u8(&button) && button <= 4 && rd.boolean(&v.pressed) &&
           rd.u8(&v.click_count);
      v.button = static_cast<MouseButton>(button);
      decoded.event = v;
      break;
    }
    case 2: {
      Wheel v{};
      ok = rd.u16(&v.display_id) && rd.u32(&v.x) && rd.u32(&v.y) &&
           rd.i32(&v.delta_x_milli) && rd.i32(&v.delta_y_milli);
      decoded.event = v;
      break;
    }
    case 3: {
      Key v{};
      ok = rd.u32(&v.code) && rd.boolean(&v.pressed) &&
           rd.u16(&v.modifiers.bits);
      decoded.event = v;
      break;
    }
    case 4: {
      uint16_t len = 0;
      const uint8_t* text = nullptr;
      ok = rd.u16(&len) && len <= kMaxTextBytes && rd.take(len, &text);
      if (ok)
        decoded.event = TextInput{
            std::string(reinterpret_cast<const char*>(text), len)};
      break;
    }
    case 5: {
      Clipboard v{};
      uint8_t format = 0;
      uint32_t len = 0;
      const uint8_t* data = nullptr;
      ok = rd.u8(&format) && format <= 2 && rd.u32(&len) &&
           len <= kMaxClipboardBytes && rd.take(len, &data);
      if (ok) {
        v.format = static_cast<ClipboardFormat>(format);
        v.data.assign(data, data + len);
        decoded.event = v;
      }
      break;
    }
    case 6: {
      FileDrag v{};
      uint8_t phase = 0;
      ok = rd.u8(&phase) && phase <= 3 && rd.u16(&v.display_id) &&
           rd.u32(&v.x) && rd.u32(&v.y) && rd.u16(&v.file_count) &&
           rd.u64(&v.total_bytes);
      v.phase = static_cast<DragPhase>(phase);
      decoded.event = v;
      break;
    }
    case 7: {
      Annotation v{};
      uint8_t ann_kind = 0;
      ok = rd.u8(&ann_kind) && ann_kind <= 4 && rd.u16(&v.display_id) &&
           rd.u32(&v.x) && rd.u32(&v.y) && rd.u32(&v.color_rgba);
      v.kind = static_cast<AnnotationKind>(ann_kind);
      decoded.event = v;
      break;
    }
    default:
      set_error(error, "unknown input event kind");
      return std::nullopt;
  }
  if (!ok || !rd.done()) {
    set_error(error, "input payload truncated or trailing");
    return std::nullopt;
  }
  if (std::string err = validate_event(decoded.event); !err.empty()) {
    set_error(error, err);
    return std::nullopt;
  }
  return decoded;
}

bool pump_input_channel(DataChannel& channel, SessionController& controller,
                        int* injected, int* dropped, std::string* error) {
  int injected_count = 0;
  int dropped_count = 0;
  while (auto bytes = channel.try_recv()) {
    std::string decode_error;
    auto decoded = decode_input_message(*bytes, &decode_error);
    if (!decoded) {
      set_error(error, decode_error);
      if (injected) *injected = injected_count;
      if (dropped) *dropped = dropped_count;
      return false;
    }
    const AuthorizedSession* session = controller.active_session();
    if (!session || session->session_id != decoded->session_id) {
      // 未授权/会话不符:丢弃,不进注入器(授权门控)。
      ++dropped_count;
      continue;
    }
    if (controller.on_input(decoded->seq, decoded->event)) {
      ++injected_count;
    } else {
      ++dropped_count;
    }
  }
  if (injected) *injected = injected_count;
  if (dropped) *dropped = dropped_count;
  return true;
}

}  // namespace llremote
