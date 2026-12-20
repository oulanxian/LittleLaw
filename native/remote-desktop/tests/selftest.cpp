// headless 自测:mock 帧源 + mock 编码器 + mock 注入器,
// 跑完整会话状态机:申请 → (授权前注入被挡) → 授权 → 指示常驻 →
// 注入事件(坐标解析/能力/权限/序号门控) → 媒体泵 → 日志 →
// 一键断开 → (断开后注入被挡)。另测多显示器映射与 ViewOnly 降级。
// 退出码 0 = 全过;任一断言失败打印 FAIL 并以 1 退出。
#include <cstdio>
#include <cstring>
#include <string>
#include <vector>

#include "llremote/data_channel.h"
#include "llremote/platform.h"
#include "llremote/session.h"

using namespace llremote;

static int g_failures = 0;
#define CHECK(cond, msg)                                        \
  do {                                                          \
    if (cond) {                                                 \
      std::printf("  ok: %s\n", msg);                           \
    } else {                                                    \
      std::printf("  FAIL: %s (line %d)\n", msg, __LINE__);     \
      ++g_failures;                                             \
    }                                                           \
  } while (0)

// ---------------- mocks ----------------

class MockFrameSource : public FrameSource {
 public:
  std::vector<DisplayInfo> displays() const override {
    return {DisplayInfo{0, 1920, 1080, 1000, true},
            DisplayInfo{1, 1280, 720, 1500, false}};
  }
  bool set_display(uint16_t) override { return true; }
  bool start() override { started = true; return true; }
  void stop() override { started = false; }
  CaptureResult capture(Frame* out) override {
    if (!started) { error_ = "not started"; return CaptureResult::Error; }
    if (timeout_next) { timeout_next = false; return CaptureResult::Timeout; }
    buffer_.assign(64 * 48 * 4, 0);
    for (size_t i = 0; i < buffer_.size(); ++i)
      buffer_[i] = static_cast<uint8_t>((i + seq_) & 0xff);
    out->display_id = 0;
    out->width = 64; out->height = 48; out->stride = 64 * 4;
    out->format = PixelFormat::Bgra8888;
    out->data = buffer_.data(); out->data_size = buffer_.size();
    out->timestamp_ms = 1000 + static_cast<int64_t>(seq_);
    out->sequence = ++seq_;
    return CaptureResult::Ok;
  }
  std::string last_error() const override { return error_; }
  const char* name() const override { return "mock-frame"; }
  bool started = false;
  bool timeout_next = false;

 private:
  std::vector<uint8_t> buffer_;
  uint64_t seq_ = 0;
  std::string error_;
};

class MockEncoder : public Encoder {
 public:
  bool open(const EncoderConfig& cfg) override {
    opened = true; cfg_ = cfg; return true;
  }
  void close() override { opened = false; }
  std::optional<EncodedPacket> encode(const Frame& f, bool force_kf) override {
    if (!opened) return std::nullopt;
    EncodedPacket p;
    p.codec = Codec::H264;
    p.keyframe = force_kf || seq_ == 0;
    p.timestamp_ms = f.timestamp_ms;
    p.sequence = ++seq_;
    // 假编码:校验和 + 尺寸,证明帧内容确实流过管线。
    uint32_t sum = 0;
    for (size_t i = 0; i < f.data_size; ++i) sum += f.data[i];
    p.data.resize(8);
    std::memcpy(p.data.data(), &sum, 4);
    uint32_t wh = (f.width << 16) | f.height;
    std::memcpy(p.data.data() + 4, &wh, 4);
    return p;
  }
  void request_keyframe() override {}
  std::string last_error() const override { return ""; }
  const char* name() const override { return "mock-encoder"; }
  bool opened = false;

 private:
  EncoderConfig cfg_;
  uint64_t seq_ = 0;
};

class MockInjector : public InputInjector {
 public:
  Capability capability() const override { return Capability::FullControl; }
  bool start() override { started = true; return true; }
  void stop() override { started = false; }
  bool inject(const InputEvent& e,
              const std::optional<ResolvedPoint>& point) override {
    if (!started) { error_ = "not started"; return false; }
    events.push_back(e);
    points.push_back(point);
    return true;
  }
  std::string last_error() const override { return error_; }
  const char* name() const override { return "mock-injector"; }
  bool started = false;
  std::vector<InputEvent> events;
  std::vector<std::optional<ResolvedPoint>> points;

 private:
  std::string error_;
};

static DisplayLayout two_display_layout() {
  // 主屏 1920x1080 在原点,副屏 1280x720 在右侧且上移 100(负原点 y)。
  return DisplayLayout({
      DisplayRect{DisplayInfo{0, 1920, 1080, 1000, true}, 0, 0},
      DisplayRect{DisplayInfo{1, 1280, 720, 1500, false}, 1920, -100},
  });
}

int main() {
  std::printf("== display mapping ==\n");
  {
    auto layout = two_display_layout();
    auto center = layout.resolve(0, 500000, 500000);
    CHECK(center && center->px == 960 && center->py == 540 &&
              center->virtual_x == 960,
          "primary center micro->pixel");
    auto edge = layout.resolve(0, kNormMax, kNormMax);
    CHECK(edge && edge->px == 1919 && edge->py == 1079,
          "micro=1.0 maps to last pixel, not out of range");
    auto second = layout.resolve(1, 0, 0);
    CHECK(second && second->virtual_x == 1920 && second->virtual_y == -100,
          "second display origin offset applied");
    CHECK(!layout.resolve(9, 0, 0), "unknown display_id rejected");
    CHECK(!layout.resolve(0, kNormMax + 1, 0), "coordinate >1.0 rejected");
    auto back = layout.unresolve(1920 + 640, -100 + 360);
    CHECK(back && back->first == 1 && back->second.first == 500000 &&
              back->second.second == 500000,
          "virtual pixel -> (display, micro) roundtrip");
    CHECK(!layout.unresolve(-5, 2000), "point in display gap rejected");
    Rect b = layout.virtual_bounds();
    CHECK(b.x == 0 && b.y == -100 && b.w == 3200 && b.h == 1180,
          "virtual desktop bounds");
  }

  std::printf("== session flow: request -> authorize -> inject -> disconnect ==\n");
  auto frame_src = std::make_unique<MockFrameSource>();
  auto encoder = std::make_unique<MockEncoder>();
  auto injector = std::make_unique<MockInjector>();
  MockFrameSource* fs = frame_src.get();
  MockInjector* inj = injector.get();

  bool indicator = false;
  int auth_callbacks = 0;
  std::vector<EncodedPacket> packets;
  std::vector<LogEntry> mirrored;
  SessionCallbacks cb;
  cb.on_authorization_request = [&](const AuthorizationRequest&) { ++auth_callbacks; };
  cb.on_indicator = [&](bool visible, const AuthorizedSession&) { indicator = visible; };
  cb.on_packet = [&](const EncodedPacket& p) { packets.push_back(p); };
  cb.on_log = [&](const LogEntry& e) { mirrored.push_back(e); };

  SessionController ctl(std::move(frame_src), std::move(encoder),
                        std::move(injector), two_display_layout(), cb);
  int64_t fake_now = 1700000000000LL;
  ctl.set_clock([&] { return fake_now; });

  // 授权前:注入被门控挡下,截屏未启动。
  CHECK(!ctl.on_input(1, MouseMove{0, 500000, 500000}),
        "input before any request dropped by authorization gate");
  CHECK(!fs->started && !inj->started, "capture/injector not started before auth");

  AuthorizationRequest req;
  req.request_id = 42;
  req.peer_fingerprint = std::string(64, 'a');
  req.peer_name = "test-controller";
  req.short_fingerprint = "aaaa aaaa aaaa aaaa";
  req.safety_code = "123456";
  req.requested_capability = Capability::FullControl;
  req.requested_permissions = Permissions{Permissions::kAnnotate |
                                          Permissions::kClipboardToHost};
  CHECK(ctl.on_request(req), "request accepted into pending");
  CHECK(auth_callbacks == 1, "authorization callback fired (UI would pop dialog)");
  CHECK(ctl.state() == SessionState::PendingAuthorization, "state=pending");
  CHECK(!ctl.on_request(req), "second concurrent request refused (busy)");
  CHECK(!ctl.on_input(1, Key{0x070004, true, Modifiers{}}),
        "input while pending authorization dropped");
  CHECK(!fs->started, "capture still not started while pending");
  CHECK(!indicator, "indicator off before authorization");

  AuthorizedSession sess;
  sess.session_id = 7;
  sess.peer_fingerprint = req.peer_fingerprint;
  sess.peer_name = req.peer_name;
  sess.safety_code = req.safety_code;
  sess.granted_capability = Capability::FullControl;
  sess.granted_permissions = req.requested_permissions;
  CHECK(ctl.authorize(sess), "authorize succeeds");
  CHECK(ctl.state() == SessionState::Active, "state=active");
  CHECK(fs->started && inj->started, "capture+injector started after auth");
  CHECK(indicator, "resident indicator ON during session");

  // 注入:坐标解析到副屏虚拟坐标。
  CHECK(ctl.on_input(1, MouseMove{1, 500000, 500000}), "mouse move injected");
  CHECK(inj->points.back() && inj->points.back()->virtual_x == 1920 + 640 &&
            inj->points.back()->virtual_y == -100 + 360,
        "move resolved through multi-display layout");
  CHECK(ctl.on_input(2, MouseButtonEvent{0, 250000, 250000, MouseButton::Left, true, 1}),
        "mouse button injected");
  CHECK(ctl.on_input(3, Key{0x070004, true, Modifiers{Modifiers::kShift}}),
        "key injected (HID usage a)");
  CHECK(ctl.on_input(4, Wheel{0, 500000, 500000, 0, 1500}), "wheel injected");
  CHECK(ctl.on_input(5, TextInput{"secret-text-content"}), "text input injected");
  CHECK(ctl.on_input(6, Clipboard{ClipboardFormat::Text,
                                  {'h', 'i'}}),
        "clipboard injected (permission granted)");
  CHECK(ctl.on_input(7, Annotation{AnnotationKind::Pointer, 0, 100000, 100000,
                                   0xff0000ff}),
        "annotation injected (permission granted)");

  // 门控:重放序号、未授权权限、未知显示器、非法坐标。
  CHECK(!ctl.on_input(3, Key{0x070005, true, Modifiers{}}),
        "replayed reliable seq dropped");
  CHECK(!ctl.on_input(8, FileDrag{DragPhase::Drop, 0, 0, 0, 1, 100}),
        "file drag without FILE_DROP permission dropped");
  CHECK(!ctl.on_input(9, MouseMove{9, 0, 0}), "unknown display dropped");
  CHECK(!ctl.on_input(10, MouseMove{0, kNormMax + 1, 0}),
        "out-of-range coordinate dropped");
  CHECK(inj->events.size() == 7, "only gated-through events reached injector");

  // 媒体泵。
  CHECK(ctl.pump_once(true), "pump emits packet");
  CHECK(packets.size() == 1 && packets[0].keyframe, "first packet is keyframe");
  fs->timeout_next = true;
  CHECK(!ctl.pump_once(), "capture timeout -> no packet, session stays");
  CHECK(ctl.state() == SessionState::Active, "session survives capture timeout");
  CHECK(ctl.pump_once(), "pump resumes after timeout");

  // 日志:全量、含注入摘要、不含文本内容、镜像回调一致。
  bool saw_started = false, saw_injected = false, leaked_text = false;
  for (auto& e : ctl.log()) {
    if (e.kind == LogKind::SessionStarted) saw_started = true;
    if (e.kind == LogKind::InputInjected) saw_injected = true;
    if (e.detail.find("secret-text-content") != std::string::npos)
      leaked_text = true;
  }
  CHECK(saw_started && saw_injected, "log has session_started + input_injected");
  CHECK(!leaked_text, "log does NOT contain text input content");
  CHECK(mirrored.size() == ctl.log().size(), "log mirror callback saw every entry");

  // 一键断开。
  ctl.disconnect("user pressed disconnect");
  CHECK(ctl.state() == SessionState::Idle, "state=idle after disconnect");
  CHECK(!indicator, "indicator OFF after disconnect");
  CHECK(!fs->started && !inj->started, "capture+injector stopped");
  CHECK(!ctl.on_input(11, MouseMove{0, 0, 0}), "input after disconnect dropped");
  CHECK(!ctl.pump_once(), "pump after disconnect is no-op");
  ctl.disconnect("again");  // 幂等,不崩
  CHECK(ctl.stats().inputs_injected == 7 && ctl.stats().inputs_dropped >= 6,
        "stats count injected/dropped");

  std::printf("== view-only downgrade ==\n");
  {
    auto inj2 = std::make_unique<MockInjector>();
    MockInjector* inj2p = inj2.get();
    SessionCallbacks cb2;
    int annotations = 0;
    cb2.on_annotation = [&](const Annotation&,
                            const std::optional<ResolvedPoint>&) { ++annotations; };
    SessionController ctl2(std::make_unique<MockFrameSource>(),
                           std::make_unique<MockEncoder>(), std::move(inj2),
                           two_display_layout(), cb2);
    AuthorizationRequest r2 = req;
    r2.requested_capability = Capability::FullControl;
    CHECK(ctl2.on_request(r2), "view-only: request pending");
    AuthorizedSession s2 = sess;
    s2.granted_capability = Capability::ViewOnly;  // 协商降级
    s2.granted_permissions = Permissions{Permissions::kAnnotate};
    CHECK(ctl2.authorize(s2), "view-only: authorize succeeds");
    CHECK(!inj2p->started, "view-only: injector not even started");
    CHECK(!ctl2.on_input(1, MouseMove{0, 0, 0}),
          "view-only: mouse injection dropped");
    CHECK(!ctl2.on_input(2, Key{0x070004, true, Modifiers{}}),
          "view-only: key injection dropped");
    CHECK(!ctl2.on_input(3, TextInput{"x"}), "view-only: text dropped");
    CHECK(ctl2.on_input(4, Annotation{AnnotationKind::Pointer, 0, 500000, 500000, 0}),
          "view-only: annotation allowed (guidance channel)");
    CHECK(annotations == 1, "view-only: annotation delivered to UI overlay callback");
    ctl2.disconnect("done");
  }

  std::printf("== reject path ==\n");
  {
    SessionController ctl3(std::make_unique<MockFrameSource>(),
                           std::make_unique<MockEncoder>(),
                           std::make_unique<MockInjector>(),
                           two_display_layout(), SessionCallbacks{});
    CHECK(ctl3.on_request(req), "reject: request pending");
    CHECK(ctl3.reject("user rejected"), "reject: back to idle");
    CHECK(ctl3.state() == SessionState::Idle, "reject: state idle");
    CHECK(!ctl3.authorize(sess), "authorize after reject refused");
  }


  std::printf("== data channel loopback: media + input + backpressure ==\n");
  {
    // 键鼠线格式往返与畸形拒绝(与 remote.rs 同格式)。
    std::string err;
    auto wire = encode_input_message(
        7, 3, Key{0x070004, true, Modifiers{Modifiers::kShift}}, &err);
    CHECK(wire.has_value(), "encode input message");
    auto decoded = decode_input_message(*wire, &err);
    CHECK(decoded && decoded->session_id == 7 && decoded->seq == 3 &&
              std::holds_alternative<Key>(decoded->event),
          "decode input message roundtrip");
    auto bad = *wire;
    bad[1] = 9;
    CHECK(!decode_input_message(bad, &err), "malformed input kind rejected");
    CHECK(!encode_input_message(0, 1, MouseMove{0, 0, 0}, &err),
          "encode with session 0 rejected");

    // QoS 反馈/关键帧请求信封往返。
    auto feedback = encode_qos_feedback(QosFeedback{7, 400, 100, 3, 5, 500}, &err);
    auto control = decode_media_control(*feedback, &err);
    CHECK(control && !control->is_keyframe_request &&
              control->feedback.rtt_ms == 400,
          "qos feedback envelope roundtrip");
    auto kf = encode_keyframe_request(7, 42, &err);
    control = decode_media_control(*kf, &err);
    CHECK(control && control->is_keyframe_request &&
              control->last_frame_seq == 42,
          "keyframe request envelope roundtrip");

    // 会话 + 媒体出口:未授权丢弃,授权后 pump→信封→分片→DC→
    // 重组→解码;键鼠经 DC 解码→门控→记录注入器。
    auto recording = std::make_unique<RecordingInjector>();
    RecordingInjector* rec = recording.get();
    auto media_pair = make_loopback_pair(DataChannelConfig::media());
    DataChannelPacketSink sink(media_pair.first.get(), BackpressureConfig{});
    sink.set_frame_geometry(0, 64, 48);
    EncodedPacket probe;
    probe.codec = Codec::RawBgra;
    probe.keyframe = true;
    probe.sequence = 1;
    probe.data.assign(100, 0xAB);
    CHECK(sink.send_packet(probe) == PacketSendResult::DroppedUnauthorized,
          "media packet before authorization dropped");
    CHECK(media_pair.second->queued_messages() == 0,
          "nothing on channel before authorization");

    SessionCallbacks cb4;
    cb4.on_packet = sink.callback();
    SessionController ctl4(std::make_unique<MockFrameSource>(),
                           make_raw_encoder(), std::move(recording),
                           two_display_layout(), cb4);

    auto input_pair = make_loopback_pair(DataChannelConfig::input_reliable());
    auto move_wire = encode_input_message(7, 1, MouseMove{0, 500000, 500000}, &err);
    input_pair.first->send(*move_wire);
    int injected = -1, dropped = -1;
    CHECK(pump_input_channel(*input_pair.second, ctl4, &injected, &dropped, &err),
          "pump input channel before auth runs");
    CHECK(injected == 0 && dropped == 1 && rec->events().empty(),
          "input before authorization dropped, injector untouched");

    CHECK(ctl4.on_request(req), "loopback: request pending");
    CHECK(ctl4.authorize(sess), "loopback: authorize succeeds");
    sink.authorize(sess.session_id);
    CHECK(ctl4.pump_once(true), "loopback: pump emits through sink");
    MessageReassembler reassembler;
    std::optional<std::vector<uint8_t>> envelope;
    while (auto frame = media_pair.second->try_recv()) {
      CHECK(frame->size() <= kMaxDataChannelFrameBytes,
            "channel frame within 64KiB");
      envelope = reassembler.push(*frame, &err);
    }
    CHECK(envelope.has_value(), "media envelope reassembled");
    auto packet = decode_media_frame(*envelope, &err);
    CHECK(packet && packet->session_id == 7 && packet->keyframe &&
              packet->codec == Codec::RawBgra && packet->width == 64 &&
              packet->payload.size() == 16 + 64 * 48 * 4,
          "media frame roundtrip through loopback channel");

    auto key_wire = encode_input_message(
        7, 2, Key{0x070004, true, Modifiers{}}, &err);
    input_pair.first->send(*move_wire);  // seq1 此前被门控丢弃,可重发
    input_pair.first->send(*key_wire);
    CHECK(pump_input_channel(*input_pair.second, ctl4, &injected, &dropped, &err),
          "pump input channel after auth runs");
    CHECK(injected == 2 && dropped == 0 && rec->events().size() == 2,
          "authorized input decoded and injected");
    CHECK(rec->points()[0] && rec->points()[0]->px == 960,
          "injected move resolved to pixels");

    // 伪造 session 输入被门控丢弃。
    auto forged = encode_input_message(999, 3, MouseMove{0, 0, 0}, &err);
    input_pair.first->send(*forged);
    CHECK(pump_input_channel(*input_pair.second, ctl4, &injected, &dropped, &err) &&
              injected == 0 && dropped == 1,
          "forged session input dropped");

    // 背压:高水位丢非关键帧,排空后等关键帧恢复。
    auto bp_pair = make_loopback_pair(DataChannelConfig::media());
    DataChannelPacketSink bp_sink(
        bp_pair.first.get(), BackpressureConfig{10000, 100000});
    bp_sink.set_frame_geometry(0, 320, 240);
    bp_sink.authorize(7);
    EncodedPacket big;
    big.codec = Codec::H264;
    big.keyframe = true;
    big.sequence = 1;
    big.data.assign(20000, 0x11);
    CHECK(bp_sink.send_packet(big) == PacketSendResult::Sent,
          "backpressure: keyframe sent");
    EncodedPacket delta = big;
    delta.keyframe = false;
    delta.sequence = 2;
    delta.data.assign(1000, 0x22);
    CHECK(bp_sink.send_packet(delta) ==
              PacketSendResult::DroppedBackpressure,
          "backpressure: non-keyframe dropped at high water");
    MessageReassembler bp_reassembler;
    std::optional<std::vector<uint8_t>> bp_envelope;
    while (auto frame = bp_pair.second->try_recv())
      bp_envelope = bp_reassembler.push(*frame, &err);
    CHECK(bp_envelope.has_value(), "backpressure: keyframe reassembled");
    delta.sequence = 3;
    CHECK(bp_sink.send_packet(delta) ==
              PacketSendResult::DroppedWaitingKeyframe,
          "backpressure: still waiting keyframe after drain");
    EncodedPacket key2 = delta;
    key2.keyframe = true;
    key2.sequence = 4;
    CHECK(bp_sink.send_packet(key2) == PacketSendResult::Sent,
          "backpressure: keyframe recovers stream");
    bp_sink.revoke();
    CHECK(bp_sink.send_packet(key2) ==
              PacketSendResult::DroppedUnauthorized,
          "revoked sink drops packets");

    // 日志注入器不记文本内容。
    LogInjector log_injector;
    log_injector.start();
    CHECK(log_injector.inject(TextInput{"secret-text-content"}, std::nullopt),
          "log injector accepts text");
    CHECK(log_injector.lines().size() == 1 &&
              log_injector.lines()[0].find("secret") == std::string::npos,
          "log injector does not record text content");
    ctl4.disconnect("done");
  }

  // libvpx 真软编码:有库时 VP8/VP9 各编 10 帧真码流
  // (首帧关键帧、载荷非空且远小于原始帧);无库时 open
  // 必须明确失败给原因,不假装可用。
  {
    std::printf("libvpx available=%d version=%s\n",
                vpx_soft_codec_available() ? 1 : 0,
                vpx_soft_codec_version().c_str());
    for (Codec codec : {Codec::Vp8, Codec::Vp9}) {
      auto enc = make_vpx_encoder();
      EncoderConfig cfg;
      cfg.codec = codec;
      cfg.width = 320;
      cfg.height = 240;
      cfg.fps = 30;
      cfg.bitrate_bps = 800'000;
      const bool opened = enc->open(cfg);
      if (!vpx_soft_codec_available()) {
        CHECK(!opened && !enc->last_error().empty(),
              "vpx encoder fails loudly without libvpx");
        continue;
      }
      CHECK(opened, codec == Codec::Vp8 ? "vpx vp8 open" : "vpx vp9 open");
      std::vector<uint8_t> pixels(320 * 240 * 4);
      size_t total = 0;
      int packets = 0;
      bool first_key = false;
      for (uint64_t seq = 1; seq <= 10; ++seq) {
        for (uint32_t y = 0; y < 240; ++y)
          for (uint32_t x = 0; x < 320; ++x) {
            uint8_t* px = &pixels[(y * 320 + x) * 4];
            px[0] = 128;
            px[1] = static_cast<uint8_t>(y * 255 / 240);
            px[2] = static_cast<uint8_t>(x * 255 / 320);
            px[3] = 255;
          }
        // 移动块制造帧间变化。
        for (uint32_t y = 0; y < 40; ++y)
          for (uint32_t x = 0; x < 40; ++x) {
            uint8_t* px =
                &pixels[((y + seq * 3) * 320 + x + seq * 7) * 4];
            px[0] = px[1] = px[2] = 240;
          }
        Frame f;
        f.width = 320;
        f.height = 240;
        f.stride = 320 * 4;
        f.format = PixelFormat::Bgra8888;
        f.data = pixels.data();
        f.data_size = pixels.size();
        f.timestamp_ms = static_cast<int64_t>(seq * 33);
        f.sequence = seq;
        auto pkt = enc->encode(f, seq == 1);
        CHECK(pkt.has_value() && !pkt->data.empty() &&
                  pkt->codec == codec,
              "vpx encode emits real bitstream packet");
        if (pkt) {
          if (seq == 1) first_key = pkt->keyframe;
          total += pkt->data.size();
          ++packets;
        }
      }
      CHECK(first_key, "vpx first frame is keyframe");
      CHECK(packets == 10 && total < pixels.size(),
            "vpx bitstream much smaller than raw frames");
      CHECK(enc->set_bitrate_bps(400'000), "vpx set_bitrate_bps");
      CHECK(enc->set_fps(15), "vpx set_fps");
      enc->request_keyframe();
      enc->close();
    }
    // 非 VPx codec 明确拒绝。
    auto enc = make_vpx_encoder();
    EncoderConfig cfg;
    cfg.codec = Codec::H264;
    CHECK(!enc->open(cfg) && !enc->last_error().empty(),
          "vpx encoder rejects h264 config");
  }

  std::printf("platform: %s\n", platform_description().c_str());
  if (g_failures == 0) {
    std::printf("SELFTEST PASS\n");
    return 0;
  }
  std::printf("SELFTEST FAIL (%d failures)\n", g_failures);
  return 1;
}
